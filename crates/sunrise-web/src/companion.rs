//! One optional socket per authenticated video lease. No secrets in URLs,
//! cookies or WebSocket subprotocols. Losing this socket never stops video.
use crate::{Host, controls, sound, video::Stats};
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
    Ok(ws
        .max_frame_size(256)
        .max_message_size(256)
        .on_upgrade(move |socket| run(host, socket)))
}

fn attach(host: &Host, hello: &str) -> Option<(Arc<Stats>, oneshot::Receiver<()>)> {
    let (id, bearer) = hello.split_once(' ')?;
    if bearer != host.bearer {
        return None;
    }
    let mut active = host.active.lock().ok()?;
    let session = active.as_mut()?;
    if id != session.id || session.companion.as_ref().is_some_and(|c| !c.is_closed()) {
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

async fn run(host: Arc<Host>, mut ws: WebSocket) {
    let Ok(Some(Ok(Message::Text(hello)))) = timeout(Duration::from_secs(3), ws.recv()).await
    else {
        return;
    };
    let Some((stats, mut stop)) = attach(&host, &hello) else {
        return;
    };
    let caps = format!(
        "ready {} {}",
        u8::from(host.options.input),
        u8::from(host.options.audio)
    );
    if !send(&mut ws, Message::Text(caps.into())).await {
        return;
    }
    let mut held = None;
    let mut audio: Option<tokio::sync::mpsc::Receiver<axum::body::Bytes>> = None;
    let mut deadline = Instant::now() + Duration::from_secs(5);
    let mut budget = 1024u32;
    let mut refill = Instant::now();
    let mut probe: Option<oneshot::Receiver<crate::performance::Probe>> = None;
    let mut probe_id = 0;
    let mut next_probe = Instant::now();
    loop {
        let outgoing = tokio::select! {
            biased;
            _=&mut stop=>break, // session removed, including transport changes
            _=tokio::time::sleep_until(deadline)=>break,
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
                let reply=match msg.as_str() {
                    "input off"=>{held=None;continue;}
                    "audio off"=>{audio=None;continue;}
                    "audio on" if host.options.audio && stats.bytes.load(Ordering::Relaxed)>0=>{
                        if audio.is_none(){audio=sound::start().ok();}
                        if audio.is_some(){"audio on"}else{"audio error"}
                    }
                    "input on" if host.options.input && stats.bytes.load(Ordering::Relaxed)>0=>{
                        if held.is_none() {
                            held=controls::device(&stats).ok().map(controls::Held::new);
                        }
                        if held.is_some(){"input on"}else{"input error"}
                    }
                    "input on"|"audio on"=>"denied",
                    "refresh"=>{
                        if stats.game && stats.trial.as_ref().is_some_and(|log| log.refresh()) {
                            stats.request_idr.store(true, Ordering::Relaxed);
                        }
                        continue;
                    }
                    _ if msg.starts_with("rx ")=>{
                        if let Some(log)=&stats.trial { log.received(&msg[3..]); }
                        continue;
                    }
                    _ if msg.starts_with("paint ")=>{
                        if let Some(log)=&stats.trial { log.painted(&msg[6..]); }
                        continue;
                    }
                    "meter"=>{
                        let route=stats.route.label(host.options.remote);
                        let Some(report)=stats.meter.report(route) else {continue};
                        if !send(&mut ws,Message::Text(report.into())).await{break;}
                        continue;
                    }
                    _ if msg.starts_with("probe ")=>{
                        let Ok(id)=msg[6..].parse::<u32>() else {continue};
                        if Instant::now() >= next_probe {
                            probe_id=id;
                            probe=stats.meter.arm();
                            next_probe=Instant::now()+Duration::from_millis(300);
                        }
                        continue;
                    }
                    _ if msg.starts_with("ping ")=>{
                        let Ok(stamp)=msg[5..].parse::<u64>() else {break};
                        deadline=Instant::now()+Duration::from_secs(5);
                        let count=stats.bytes.load(Ordering::Relaxed);
                        if !send(&mut ws,Message::Text(format!("stats {stamp} {count}").into())).await{break;}
                        continue;
                    }
                    _=>{
                        let Some(action)=controls::parse(&msg) else {continue};
                        if matches!(action,controls::Action::Relative(..)) && !stats.game {continue;}
                        let Some(input)=held.as_mut() else {continue;};
                        if input.apply(action).is_ok(){continue;}
                        held=None;
                        "input error"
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
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{Options, Session, video::Source};
    use std::{net::Ipv4Addr, sync::Mutex};
    #[test]
    fn correct_secret_and_live_session_required_and_revocable() {
        let (stop, _) = oneshot::channel();
        let host = Host {
            journal: None,
            options: Options::default(),
            origin: String::new(),
            bearer: "Bearer test".into(),
            media_ip: Ipv4Addr::LOCALHOST,
            slot: Arc::new(tokio::sync::Semaphore::new(1)),
            source: Source::File,
            #[cfg(all(windows, feature = "capture-windows"))]
            displays: None,
            active: Mutex::new(Some(Session {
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
