//! Optional second sink for the same decoded WebRTC track. Keep the native
//! element playing underneath until the canvas has drawn a real frame.
use super::*;
use js_sys::{Array, Function, Object, Promise, Reflect};
use web_sys::{
    CanvasRenderingContext2d, HtmlCanvasElement, MediaStreamTrack, ReadableStream,
    ReadableStreamDefaultReader, VideoFrame,
};

fn toggle() -> HtmlInputElement {
    element("rtc-fast").unchecked_into()
}
fn canvas() -> HtmlCanvasElement {
    element("rtc-canvas").unchecked_into()
}

// Manual, local-only probe. Read a single tiny sample from the original
// video track, independent of the canvas overlay. Neither the result nor
// any pixel data goes on the companion socket or into a log.
pub(super) fn near_black() -> JsResult<bool> {
    let v = video();
    if v.ready_state() < 2 || v.video_width() == 0 {
        return Err(JsValue::NULL);
    }
    let sample = doc()
        .create_element("canvas")?
        .dyn_into::<HtmlCanvasElement>()?;
    sample.set_width(32);
    sample.set_height(18);
    let ctx = sample
        .get_context("2d")?
        .ok_or(JsValue::NULL)?
        .dyn_into::<CanvasRenderingContext2d>()?;
    ctx.draw_image_with_html_video_element_and_dw_and_dh(&v, 0., 0., 32., 18.)?;
    let rgba = ctx.get_image_data(0., 0., 32., 18.)?.data();
    // Tolerate compression noise and a few bright cursor pixels. A very
    // dark scene can also match, so never act on this hint automatically.
    Ok(rgba
        .chunks_exact(4)
        .filter(|p| p[..3].iter().any(|&v| v > 16))
        .count()
        <= 5)
}

struct Track(MediaStreamTrack);
impl Drop for Track {
    fn drop(&mut self) {
        self.0.stop();
    }
}

#[derive(Default)]
struct Progress {
    stopped: Cell<bool>,
    failed: Cell<bool>,
    last: Cell<f64>,
    frames: Cell<u32>,
}

pub(super) struct Surface {
    progress: Rc<Progress>,
    reader: ReadableStreamDefaultReader,
    _track: Track,
}

impl Drop for Surface {
    fn drop(&mut self) {
        self.progress.stopped.set(true);
        let closing = self.reader.cancel();
        spawn_local(async move {
            let _ = JsFuture::from(closing).await;
        });
        show("rtc-canvas", false);
        canvas().set_width(0);
    }
}

impl Surface {
    fn open(meter: Rc<performance::Monitor>) -> JsResult<Self> {
        let ctor =
            Reflect::get(&window(), &"MediaStreamTrackProcessor".into())?.dyn_into::<Function>()?;
        let source = video()
            .src_object()
            .ok_or("no video")?
            .get_video_tracks()
            .get(0)
            .dyn_into::<MediaStreamTrack>()?;
        let track = Track(source.clone());
        let init = Object::new();
        Reflect::set(&init, &"track".into(), &track.0)?;
        Reflect::set(&init, &"maxBufferSize".into(), &1.into())?;
        let processor = Reflect::construct(&ctor, &Array::of1(&init))?;
        let stream = Reflect::get(&processor, &"readable".into())?.dyn_into::<ReadableStream>()?;
        let node = canvas();
        node.set_width(video().video_width());
        node.set_height(video().video_height());
        let options = Object::new();
        Reflect::set(&options, &"alpha".into(), &JsValue::FALSE)?;
        Reflect::set(&options, &"desynchronized".into(), &JsValue::TRUE)?;
        let context = node
            .get_context_with_context_options("2d", &options)?
            .ok_or("no canvas")?
            .dyn_into::<CanvasRenderingContext2d>()?;
        let reader = ReadableStreamDefaultReader::new(&stream)?;
        let progress = Rc::new(Progress::default());
        progress.last.set(now());
        let handle = Self {
            progress: progress.clone(),
            reader: reader.clone(),
            _track: track,
        };
        spawn_local(async move {
            let _ = pump(&progress, &reader, &node, &context, &meter).await;
            if !progress.stopped.get() {
                progress.failed.set(true);
            }
        });
        Ok(handle)
    }
}

async fn pump(
    state: &Progress,
    reader: &ReadableStreamDefaultReader,
    node: &HtmlCanvasElement,
    ctx: &CanvasRenderingContext2d,
    meter: &performance::Monitor,
) -> JsResult<()> {
    let mut task_start = now();
    let mut previous = task_start;
    let mut sample_start = task_start;
    let mut busy = 0.;
    while !state.stopped.get() {
        let result = JsFuture::from(reader.read()).await?;
        if Reflect::get(&result, &"done".into())?.is_truthy() {
            break;
        }
        let frame = Reflect::get(&result, &"value".into())?.dyn_into::<VideoFrame>()?;
        if state.stopped.get() {
            frame.close();
            break;
        }
        let start = now();
        if start - previous > 1. {
            task_start = start;
        }
        if node.width() != frame.display_width() || node.height() != frame.display_height() {
            node.set_width(frame.display_width());
            node.set_height(frame.display_height());
        }
        let result = ctx.draw_image_with_video_frame(&frame, 0., 0.);
        let end = now();
        if result.is_ok() && meter.active() {
            meter.drawn(&frame, start, end);
        }
        frame.close();
        result?;
        if state.frames.get() == 0 {
            show("rtc-canvas", true);
        }
        state.frames.set(state.frames.get().saturating_add(1));
        state.last.set(end);
        previous = end;
        // An overloaded software canvas must never starve Esc, disconnect or
        // the watchdog. Yield a browser task even if read() is always ready.
        // A display can deliver far below the requested rate. Judge sustained
        // main-thread load against wall time, not an assumed frame interval.
        busy += end - start;
        if end - start > 120. {
            break;
        }
        if end - sample_start >= 750. {
            if busy > (end - sample_start) * 0.75 {
                break;
            }
            sample_start = end;
            busy = 0.;
        }
        if end - task_start >= 7. {
            let turn = Promise::new(&mut |ok, err| {
                if let Err(e) =
                    window().set_timeout_with_callback_and_timeout_and_arguments_0(&ok, 0)
                {
                    let _ = err.call1(&JsValue::UNDEFINED, &e);
                }
            });
            JsFuture::from(turn).await?;
            task_start = now();
        }
    }
    Ok(())
}

impl App {
    pub(super) fn clear_surface(&self) {
        self.surface.take();
        show("rtc-choice", false);
        show("refresh-frame", false);
    }

    pub(super) fn select_surface(&self) {
        self.clear_surface();
        if !game_mode() {
            return;
        }
        show("rtc-choice", true);
        if toggle().checked() {
            match Surface::open(self.remote.monitor.clone()) {
                Ok(surface) => {
                    self.surface.replace(Some(surface));
                }
                Err(_) => self.native_only(),
            }
        }
    }

    fn native_only(&self) {
        self.surface.take();
        toggle().set_checked(false);
        self.remote.notify("自绘不可用或过慢，已切回原生视频。");
    }

    pub(super) fn canvas_sample(&self, t: f64) -> Option<(u32, u32, u32, &'static str)> {
        let progress = self.surface.borrow().as_ref()?.progress.clone();
        if progress.failed.get() || t - progress.last.get() > 1800. {
            self.native_only();
            return None;
        }
        if progress.frames.get() == 0 {
            return None;
        }
        let node = canvas();
        Some((
            progress.frames.get(),
            node.width(),
            node.height(),
            "WebRTC · Canvas",
        ))
    }
}

pub(super) fn profile_changed() {
    // Preserve native playback for the 60 fps comparison. The user can
    // switch sinks on either game profile without changing the encoder.
    toggle().set_checked(
        quality().value() == "game120" && element("app").has_attribute("data-trial-ms"),
    );
}

pub(super) fn install(app: &Rc<App>) -> JsResult<()> {
    let a = app.clone();
    event(&toggle(), "change", move || {
        if a.link
            .borrow()
            .as_ref()
            .is_some_and(|l| l.live && l.http.is_none())
        {
            a.select_surface();
        }
    })?;
    if let Some(ms) = element("app")
        .get_attribute("data-trial-ms")
        .and_then(|s| s.parse::<u32>().ok())
    {
        quality().set_value("game120");
        profile_changed();
        show("trial", true);
        let deadline = now() + ms as f64;
        let a = app.clone();
        let expired = Cell::new(false);
        let update = move || {
            let s = ((deadline - now()).max(0.) / 1000.).ceil() as u32;
            if s > 0 {
                text("trial", &format!("试玩 {:02}:{:02}", s / 60, s % 60));
            } else if !expired.replace(true) {
                a.close("本次试玩已结束，链接已过期。");
                a.key.borrow_mut().clear();
                text("trial", "试玩结束");
                show("connect", false);
            }
        };
        update();
        let timer = Closure::wrap(Box::new(update) as Box<dyn FnMut()>);
        window().set_interval_with_callback_and_timeout_and_arguments_0(
            timer.as_ref().unchecked_ref(),
            1000,
        )?;
        timer.forget();
    }
    Ok(())
}
