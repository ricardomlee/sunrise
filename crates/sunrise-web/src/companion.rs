//! One optional socket per authenticated video lease. The browser cookie
//! alone grants nothing. Losing this socket never stops video.
use crate::{Host, controls, sound, video::Stats};
mod clock;
use axum::{
    extract::{
        State, WebSocketUpgrade,
        ws::{Message, WebSocket},
    },
    http::{HeaderMap, StatusCode, header},
    response::Response,
};
use std::{
    sync::{Arc, atomic::Ordering},
    time::Duration,
};
use tokio::{
    sync::oneshot,
    time::{Instant, timeout},
};

pub async fn upgrade(
    State(host): State<Arc<Host>>,
    headers: HeaderMap,
    ws: WebSocketUpgrade,
) -> Result<Response, StatusCode> {
    if headers.get(header::ORIGIN).map(|h| h.as_bytes()) != Some(host.origin.as_bytes()) {
        return Err(StatusCode::FORBIDDEN);
    }
    let browser = host
        .admin_password
        .then(|| crate::auth::Browser::read(&headers))
        .flatten();
    Ok(ws
        .max_frame_size(256)
        .max_message_size(256)
        .on_upgrade(move |socket| run(host, socket, browser)))
}

fn attach(host: &Host, hello: &str) -> Option<(Arc<Stats>, oneshot::Receiver<()>)> {
    let (id, bearer) = hello.split_once(' ')?;
    if !host.permits(bearer) {
        return None;
    }
    let mut active = host.active.lock().ok()?;
    let session = active.as_mut()?;
    if id != session.id
        || session.owner != bearer
        || session.companion.as_ref().is_some_and(|c| !c.is_closed())
    {
        return None;
    }
    let (tx, rx) = oneshot::channel();
    session.companion = Some(tx);
    Some((session.stats.clone(), rx))
}

async fn send(socket: &mut WebSocket, msg: Message) -> bool {
    matches!(
        timeout(Duration::from_millis(500), socket.send(msg)).await,
        Ok(Ok(()))
    )
}

fn proof<'a>(message: &'a str, binding: Option<[u8; 32]>) -> Option<controls::Proof<'a>> {
    if let Some(code) = message.strip_prefix("input admin ") {
        return Some(controls::Proof::Manual(code));
    }
    let key = binding?;
    if message == "input trusted" {
        return Some(controls::Proof::Trusted(key));
    }
    message
        .strip_prefix("input remember ")
        .map(|code| controls::Proof::Remember(key, code))
}

async fn run(host: Arc<Host>, mut ws: WebSocket, browser: Option<crate::auth::Browser>) {
    let Ok(Some(Ok(Message::Text(hello)))) = timeout(Duration::from_secs(3), ws.recv()).await
    else {
        return;
    };
    let Some((stats, mut stop)) = attach(&host, &hello) else {
        return;
    };
    let Some((session_id, owner)) = hello.split_once(' ') else {
        return;
    };
    let desktop = host.options.mode.desktop();
    let fast_release = desktop;
    let caps = format!(
        "ready {} {}",
        if desktop && host.options.input {
            match (host.options.admin_input, host.options.gamepad) {
                (true, true) if host.admin_password => "desktop-password-xbox",
                (true, false) if host.admin_password => "desktop-password",
                (true, true) => "desktop-admin-xbox",
                (true, false) => "desktop-admin",
                (false, true) => "desktop-xbox",
                (false, false) => "desktop",
            }
        } else if host.options.input {
            "1"
        } else {
            "0"
        },
        if host.options.audio { "1" } else { "0" }
    );
    if !send(&mut ws, Message::Text(caps.into())).await {
        return;
    }
    let mut held = None;
    let mut admin: Option<controls::broker::Lease> = None;
    let mut paused_until: Option<Instant> = None;
    let resume_auth = host.auth.as_ref().filter(|_| desktop && host.options.input);
    let binding = resume_auth
        .filter(|_| host.admin_password && host.options.admin_input)
        .and_then(|auth| auth.input_binding(owner, browser.as_ref()?));
    if let Some(previous) = resume_auth.and_then(|auth| auth.take_input(owner))
        && previous
            .admin
            .as_ref()
            .and_then(controls::broker::Lease::binding)
            .is_none_or(|saved| Some(saved) == binding)
    {
        paused_until = Some(Instant::from_std(previous.until));
        admin = previous.admin;
        let mode = if admin.is_some() {
            "input paused admin"
        } else {
            "input paused on"
        };
        if !send(&mut ws, Message::Text(mode.into())).await {
            return;
        }
    }
    if let Some(id) = &binding {
        let known = admin.as_ref().map_or_else(
            || controls::broker::Lease::known(id),
            |lease| lease.binding().is_some(),
        );
        let status = if known {
            "input memory trusted"
        } else {
            "input memory ready"
        };
        if !send(&mut ws, Message::Text(status.into())).await {
            return;
        }
    }
    let mut next_grant = Instant::now();
    let mut budget_sent = 0;
    #[cfg(all(windows, feature = "native-nvenc"))]
    let mut mode_sent = None;
    let mut fallback_sent = false;
    let mut sent_status = None;
    let mut foreground: controls::Foreground = Default::default();
    let mut audio: Option<tokio::sync::mpsc::Receiver<axum::body::Bytes>> = None;
    let mut deadline = paused_until.unwrap_or_else(Instant::now) + Duration::from_secs(5);
    let mut pad_until = None;
    let mut budget = 1024u32;
    let mut refill = Instant::now();
    let mut probe: Option<oneshot::Receiver<crate::performance::Probe>> = None;
    let mut probe_id = 0;
    let mut next_probe = Instant::now();
    let local_vdd =
        stats.game && stats.vdd_refresh.is_some() && stats.local_viewer.load(Ordering::Relaxed);
    let mut watch = clock::Watch::new(&stats);
    let mut ticks = tokio::time::interval(clock::PERIOD);
    ticks.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
    // Only the isolated, traced offscreen fixture can shift this sample.
    // Never change the process clock, the system clock or any deadline.
    #[cfg(feature = "bench")]
    let mut simulate = local_vdd
        && host.options.mode == crate::Mode::Bench(crate::benchmark::Workload::Vdd)
        && crate::benchmark::config().trace.is_some()
        && crate::benchmark::config().clock_step;
    #[cfg(feature = "bench")]
    let mut offset = Duration::ZERO;
    loop {
        let outgoing = tokio::select! {
                            biased;
                            _=&mut stop=>break, // session removed, including transport changes
                            _=tokio::time::sleep_until(paused_until.unwrap_or(deadline)), if paused_until.is_some()=>{
                                paused_until=None;
                                admin=None;
                                foreground=Default::default();
                                deadline=Instant::now()+Duration::from_secs(5);
                                Message::Text("input expired".into())
                            }
                            _=tokio::time::sleep_until(deadline)=>break,
                            _=ticks.tick(), if local_vdd=>{
        let wall=std::time::SystemTime::now();
        #[cfg(feature="bench")] let wall=wall+offset;
                                let Some(check) = watch.tick(Instant::now(), wall) else { continue };
                                Message::Text(check.into())
                            }
                            _=tokio::time::sleep_until(pad_until.unwrap_or(deadline)), if pad_until.is_some()=>{
                                pad_until=None;
                                if let Some(input) = &mut held
                                    && controls::Held::apply(input, controls::Action::Pad(Default::default())).is_err() {
                                    break;
                                }
                                continue;
                            }
                            stamp=async {probe.as_mut().unwrap().await},if probe.is_some()=>{
                                probe=None;
                                let Ok(stamp)=stamp else {continue};
                                Message::Text(stamp.message(probe_id).into())
                            }
                            packet=ws.recv()=>{
                                let msg=match packet {
                                    Some(Ok(Message::Text(text)))=>text,
                                    Some(Ok(Message::Ping(_)|Message::Pong(_)))=>continue,
                                    _=>break,
                                };
                                if refill.elapsed()>=Duration::from_secs(1) {
                                    budget=1024;
                                    refill=Instant::now();
                                }
                                if budget==0 {break;}
                                budget-=1;
                                let grant_error;
                                let reply=match msg.as_str() {
        #[cfg(feature="bench")]
                                    "bench-clock" if simulate=>{
                                        simulate=false;
                                        offset=Duration::from_millis(2964);
                                        continue;
                                    }
                                    _ if msg.starts_with("clock ")=>{
                                        if local_vdd && let Ok(id)=msg[6..].parse::<u32>() {
                                            watch.echo(id, Instant::now());
                                        }
                                        continue;
                                    }
                                    "input off"=>{
                                        if paused_until.take().is_some() {
                                            deadline=Instant::now()+Duration::from_secs(5);
                                            foreground=Default::default();
                                        }
                                        admin=None;
                                        if held.is_some() { foreground=Default::default(); }
                                        if fast_release && held.is_some(){deadline=Instant::now()+Duration::from_secs(5);}
                                        pad_until=None;
                                        held=None;
                                        continue;
                                    }
                                    "input pause" if desktop && held.is_some()=>{
                                        held=None;
                                        pad_until=None;
                                        if admin.as_mut().is_some_and(|lease| !lease.pause()) {
                                            admin=None;
                                            "input error"
                                        } else {
                                            // No input device, no active heartbeat grant. Background
                                            // tabs may throttle their timers. Never move this deadline.
                                            let until=Instant::now()+controls::PAUSE_LIMIT;
                                            paused_until=Some(until);
                                            deadline=until+Duration::from_secs(5);
                                            continue;
                                        }
                                    }
                                    "input resume" if desktop && paused_until.is_some()=>{
                                        let valid=paused_until.take().is_some_and(|end| Instant::now()<end);
                                        deadline=Instant::now()+Duration::from_secs(5);
                                        let blocked=if admin.is_none(){foreground.blocked(true)}else{None};
                                        if valid && blocked.is_none() && stats.bytes.load(Ordering::Relaxed)>0
                                            && let Ok(input)=controls::controller(&stats,&host)
                                            && admin.as_mut().is_none_or(|lease|lease.resume()) {
                                            held=Some(input);
                                            deadline=Instant::now()+Duration::from_secs(2);
                                            if admin.is_some() {"input admin"} else {"input on"}
                                        } else {
                                            if admin.take().is_some() && valid {
                                                controls::Foreground::after_refusal("input expired")
                                            } else {
                                                blocked.unwrap_or("input expired")
                                            }
                                        }
                                    }
                                    "input pause"|"input resume"=>continue,
                                    "audio off"=>{audio=None;continue;}
                                    "audio on" if host.options.audio && stats.bytes.load(Ordering::Relaxed)>0=>{
                if audio.is_none(){audio=sound::start().ok();}
                                        if audio.is_some(){"audio on"}else{"audio error"}
                                    }
                                    "input forget" if held.is_none() && paused_until.is_none() && admin.is_none()=>{
                                        if host.permits(owner) && binding.as_ref().is_some_and(controls::broker::Lease::forget) {
                                            "input memory forgotten"
                                        } else {
                                            "input memory failed"
                                        }
                                    }
                                    _ if msg.starts_with("input admin ") || msg.starts_with("input remember ") || msg=="input trusted"=>{
                                        // A separate opt-in after live media. Switching modes always
                                        // releases the previous keys, even on a refused request.
                                        paused_until=None;
                                        admin=None;
                                        held=None;
                                        pad_until=None;
                                        foreground=Default::default();
                                        deadline=Instant::now()+Duration::from_secs(5);
                                        let result=if !desktop || !host.options.input || !host.options.admin_input
                                            || stats.bytes.load(Ordering::Relaxed)==0 || !host.permits(owner) {
                                            Err(controls::GrantError::Unavailable)
                                        } else if Instant::now()<next_grant {
                                            Err(controls::GrantError::Retry(1))
                                        } else {
                                            proof(&msg,binding).ok_or(controls::GrantError::NotTrusted)
                                                .and_then(|proof|controls::broker::Lease::open(&stats,proof))
                                                .and_then(|grant| controls::controller(&stats,&host)
                                                    .map(|device|(grant,device))
                                                    .map_err(|_|controls::GrantError::Device))
                                        };
                                        match result {
                                            Ok((grant,input))=>{
                                                if grant.binding().is_some() &&
                                                    !send(&mut ws,Message::Text("input memory trusted".into())).await {break;}
                                                admin=Some(grant);
                                                held=Some(input);
                                                deadline=Instant::now()+Duration::from_secs(2);
                                                "input admin"
                                            }
                                            Err(reason)=>{
                                                // Repeated clicks during a delay must not extend it.
                                                // The worker owns the cross-connection password limit.
                                                if !matches!(reason,controls::GrantError::Retry(_)){
                                                    next_grant=Instant::now()+Duration::from_secs(1);
                                                }
                                                if reason == controls::GrantError::Foreground {
                                                    controls::Foreground::after_refusal("input protected")
                                                } else {
                                                    grant_error=reason.message();
                                                    &grant_error
                                                }
                                            }
                                        }
                                    }
                                    "input on" if admin.is_some() || paused_until.is_some()=>break,
                                    "input on" if host.options.input && stats.bytes.load(Ordering::Relaxed)>0=>{
                                        if held.is_none() {
                                            foreground=Default::default();
                                            if desktop && let Some(status)=foreground.blocked(true) {
                                                if !send(&mut ws,Message::Text(status.into())).await{break;}
                                                continue;
                                            }
                                            held=controls::controller(&stats,&host).ok();
                                            if fast_release && held.is_some(){deadline=Instant::now()+Duration::from_secs(2);}
                                        }
                                        if held.is_some(){"input on"}else{"input error"}
                                    }
                                    "input return" if desktop && host.options.input && held.is_none() && paused_until.is_none()=>{
                                        // A one-shot foreground request. It never grants input.
                                        if foreground.return_to_app(&stats) {"return ok"} else {"return unavailable"}
                                    }
                                    "input on"|"audio on"=>"denied",
                                    "refresh"=>{
                                        if stats.companion_refresh() {
                                            stats.request_idr.store(true, Ordering::Relaxed);
                                        }
                                        continue;
                                    }
                                    _ if msg.starts_with("limit ") && desktop=>{
                                        if let Some(net)=&stats.network && let Some(cap)=crate::network::parse_limit(&msg[6..]) {
                                            net.set_limit(cap);
                                        }
                                        continue;
                                    }
                                    _ if msg.starts_with("preference ") && desktop=>{
                                        if let Some(net)=&stats.network && let Some(pref)=crate::network::Preference::parse(&msg[11..]){
                                            net.set_preference(pref);
                                        }
                                        continue;
                                    }
                                    _ if msg.starts_with("delivery ") && desktop=>{
                                        if let Some(net)=&stats.network {net.received(&msg[9..]);}
                                        continue;
                                    }
                                    "meter"=>{
                                        let route=host.route(&stats);
                                        let Some(report)=stats.meter.report(route) else {continue};
                                        if !send(&mut ws,Message::Text(report.into())).await{break;}
                                        continue;
                                    }
                                    _ if msg.starts_with("probe ")=>{
                                        let Ok(id)=msg[6..].parse::<u32>() else {continue};
                                        if Instant::now() >= next_probe {
                                            next_probe=Instant::now()+Duration::from_millis(300);
                                            let Some((rx,early))=stats.meter.arm(id) else {continue};
                                            probe_id=id;
                                            probe=Some(rx);
                                            if host.options.mode.paired_probe() {
                                                let ack=format!("probe-ack {id} {}", u8::from(early));
                                                if !send(&mut ws,Message::Text(ack.into())).await{break;}
                                            }
                                        }
                                        continue;
                                    }
                                    _ if msg.starts_with("ping ")=>{
                                        let Ok(stamp)=msg[5..].parse::<u64>() else {break};
                                        if paused_until.is_none(){
                                            deadline=Instant::now()+Duration::from_secs(if fast_release && held.is_some(){2}else{5});
                                        }
                                        let count=stats.bytes.load(Ordering::Relaxed);
                                        if !send(&mut ws,Message::Text(format!("stats {stamp} {count}").into())).await{break;}
                                        let target=stats.bitrate.load(Ordering::Relaxed);
                                        #[cfg(all(windows,feature="native-nvenc"))]
                                        if desktop && let Some(controls::Target::Vdd(output))=stats.display() && mode_sent != Some(output.mode()){
                                            let m=output.mode();
                                            if !send(&mut ws,Message::Text(format!("display {}x{} {}",m.size.0,m.size.1,m.hz).into())).await{break;}
                                            mode_sent=Some(m);
                                        }
                                        if desktop && target!=budget_sent {
                                            budget_sent=target;
                                            if !send(&mut ws,Message::Text(format!("budget {target}").into())).await{break;}
                                        }
                                        if let Some(net)=&stats.network {
                                            if !fallback_sent && stats.desktop_fallback.load(Ordering::Relaxed) {
                                                fallback_sent=true;
                                                if !send(&mut ws,Message::Text("capture wgc".into())).await{break;}
                                            }
                                            let (max,phase)=net.status();
                                            if sent_status!=Some((max,phase)){
                                                sent_status=Some((max,phase));
                                                if !send(&mut ws,Message::Text(format!("adapt {max} {phase}").into())).await{break;}
                                            }
                                        }
                                        let blocked=if paused_until.is_some(){None} else if let Some(lease)=admin.as_mut() {
                                            (!lease.heartbeat()).then(||controls::Foreground::after_refusal("input error"))
                                        } else if desktop && held.is_some() {
                                            foreground.blocked(false)
                                        } else {None};
                                        if let Some(status)=blocked {
                                            admin=None;
                                            held=None;
                                            pad_until=None;
                                            if !send(&mut ws,Message::Text(status.into())).await{break;}
                                        }
                                        continue;
                                    }
                                    _=>{
                                        let Some(action)=controls::parse(&msg) else {continue};
                                        if matches!(action,controls::Action::Relative(..)) && !stats.game {continue;}
                                        let Some(input)=held.as_mut() else {continue;};
                                        if let controls::Action::Pad(report)=action {
                                            if !host.options.gamepad { continue; }
                                            pad_until=(report!=Default::default()).then(||Instant::now()+Duration::from_millis(350));
                                        }
                                        // The virtual Xbox device always stays with the ordinary host.
                                        let ok=match admin.as_mut() {
                                            Some(lease) if !matches!(action,controls::Action::Pad(_))=>lease.apply(&msg),
                                            _=>input.apply(action).is_ok(),
                                        };
                                        if ok {continue;}
                                        let was_admin=admin.take().is_some();
                                        held=None;
                                        pad_until=None;
                                        if was_admin {controls::Foreground::after_refusal("input error")}
                                        else if desktop {foreground.blocked(true).unwrap_or("input error")} else {"input error"}
                                    }
                                };
                                Message::Text(reply.into())
                            }
                            pcm=async {audio.as_mut().unwrap().recv().await},if audio.is_some()=>{
                                match pcm {
                                    Some(bytes)=>Message::Binary(bytes),
                                    None=>{audio=None;Message::Text("audio error".into())}
                                }
                            }
                        };
        if !send(&mut ws, outgoing).await {
            break;
        }
    }
    // An explicit "input off" already cleared these. On a page reload
    // drop keys and the pad immediately, retaining only the paused lease.
    if let Some(auth) = resume_auth
        && (held.is_some() || paused_until.is_some())
        && (admin.is_none() || host.admin_password)
    {
        drop(held);
        let until = match paused_until {
            Some(until) => until,
            None => {
                let until = Instant::now() + controls::PAUSE_LIMIT;
                if admin.as_mut().is_some_and(|lease| !lease.pause()) {
                    return;
                }
                until
            }
        };
        auth.pause_input(owner, session_id, until.into_std(), admin);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{Options, app::Session, video::Source};
    #[test]
    fn remembered_authorization_never_accepts_a_viewer_supplied_binding() {
        use controls::Proof;
        let id = [71; 32];
        assert!(proof("input trusted", None).is_none());
        assert!(proof("input remember abcdef", None).is_none());
        assert!(proof("input trusted injected", Some(id)).is_none());
        assert!(matches!(proof("input trusted",Some(id)), Some(Proof::Trusted(k)) if k==id));
        assert!(
            matches!(proof("input remember abcdef",Some(id)), Some(Proof::Remember(k,"abcdef")) if k==id)
        );
        assert!(matches!(
            proof("input admin abcdef", Some(id)),
            Some(Proof::Manual("abcdef"))
        ));
    }
    use std::{net::Ipv4Addr, sync::Mutex};
    #[test]
    fn correct_secret_and_live_session_required_and_revocable() {
        let (stop, _) = oneshot::channel();
        let host = Host {
            auth: None,
            admin_password: false,
            #[cfg(all(windows, feature = "native-nvenc"))]
            pad: None,
            options: Options::default(),
            origin: String::new(),
            bearer: "Bearer test".into(),
            media_ip: Ipv4Addr::LOCALHOST.into(),
            slot: Arc::new(tokio::sync::Semaphore::new(1)),
            source: Source::File,
            active: Mutex::new(Some(Session {
                owner: "Bearer test".into(),
                id: "current".into(),
                stop,
                companion: None,
                stats: Arc::default(),
            })),
        };
        assert!(attach(&host, "current Bearer bad").is_none());
        assert!(attach(&host, "old Bearer test").is_none());
        let (_, mut channel) = attach(&host, "current Bearer test").unwrap();
        assert!(attach(&host, "current Bearer test").is_none());
        host.active.lock().unwrap().take();
        assert!(matches!(
            channel.try_recv(),
            Err(oneshot::error::TryRecvError::Closed)
        ));
        assert!(attach(&host, "current Bearer test").is_none());
    }
}
