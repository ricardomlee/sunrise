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
pub(super) fn canvas() -> HtmlCanvasElement {
    element("rtc-canvas").unchecked_into()
}

// A presentation choice only. Keep one decoded surface at source size and
// constrain its CSS box in physical pixels without cropping small screens.
pub(super) fn fit_picture() {
    let v = video();
    let (w, h) = (v.video_width(), v.video_height());
    let stage = element("stage");
    let native = element("pixel-fit")
        .unchecked_into::<HtmlInputElement>()
        .checked();
    let dpr = window().device_pixel_ratio();
    if w == 0 || h == 0 || !dpr.is_finite() || dpr <= 0. {
        let _ = stage.remove_attribute("data-native-pixels");
        show("scale-row", false);
        return;
    }
    if native {
        let style = stage.unchecked_ref::<web_sys::HtmlElement>().style();
        let _ = style.set_property("--picture-w", &format!("{}px", w as f64 / dpr));
        let _ = style.set_property("--picture-h", &format!("{}px", h as f64 / dpr));
        let _ = stage.set_attribute("data-native-pixels", "");
    } else {
        let _ = stage.remove_attribute("data-native-pixels");
    }
    if !element("panel").has_attribute("hidden") {
        let r = stage.get_bounding_client_rect();
        let fit = (r.width() / w as f64).min(r.height() / h as f64) * dpr;
        let ratio = if native { fit.min(1.) } else { fit };
        let label = if (ratio - 1.).abs() < 0.001 {
            "原始像素"
        } else if ratio < 1. {
            "缩小"
        } else {
            "放大"
        };
        text("scale", &format!("{:.1}% · {label}", ratio * 100.));
        show("scale-row", true);
    }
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
    let rgba = ctx.get_image_data(0, 0, 32, 18)?.data();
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
    lag: Cell<stall::RtpLag>,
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
        // Do not wait for a second picture. Allow one extra frame only
        // for short bursts while the main thread is busy. The pump
        // consumes it immediately without a timer or animation callback.
        let depth =
            if element("app").has_attribute("data-vdd") && selected_quality().ends_with("120") {
                2
            } else {
                1
            };
        Reflect::set(&init, &"maxBufferSize".into(), &depth.into())?;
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
    let clock = window().performance().unwrap();
    let done = JsValue::from_str("done");
    let value = JsValue::from_str("value");
    let mut task_start = clock.now();
    let mut previous = task_start;
    let mut sample_start = task_start;
    let vdd = element("app").has_attribute("data-vdd");
    let mut busy = 0.;
    while !state.stopped.get() {
        let result = JsFuture::from(reader.read()).await?;
        if Reflect::get(&result, &done)?.is_truthy() {
            break;
        }
        let frame = Reflect::get(&result, &value)?.dyn_into::<VideoFrame>()?;
        if state.stopped.get() {
            frame.close();
            break;
        }
        let start = clock.now();
        if start - previous > 1. {
            task_start = start;
        }
        if node.width() != frame.display_width() || node.height() != frame.display_height() {
            node.set_width(frame.display_width());
            node.set_height(frame.display_height());
        }
        let result = ctx.draw_image_with_video_frame(&frame, 0., 0.);
        let end = clock.now();
        if result.is_ok() && meter.active() {
            meter.drawn(&frame, start, end);
        }
        // No extra metadata calls at normal playback rates. Discard the
        // entire slow run on a fresh burst or when timestamps are absent.
        if vdd {
            if end - state.last.get() >= 50. && !doc().hidden() {
                let mut lag = state.lag.get();
                lag.draw(end, performance::frame_rtp(&frame));
                state.lag.set(lag);
            } else {
                state.lag.set(stall::RtpLag::default());
            }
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
            task_start = clock.now();
        }
    }
    Ok(())
}

impl App {
    pub(super) fn clear_canvas_lag(&self) {
        if let Some(s) = self.surface.borrow().as_ref() {
            s.progress.lag.set(stall::RtpLag::default());
        }
    }

    pub(super) fn canvas_lag_since(&self, now: f64) -> Option<f64> {
        self.surface
            .borrow()
            .as_ref()
            .and_then(|s| s.progress.lag.get().behind_since(now))
    }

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

    pub(super) fn canvas_sample(
        &self,
        t: f64,
        native_advanced: bool,
    ) -> Option<(u32, u32, u32, &'static str)> {
        let progress = self.surface.borrow().as_ref()?.progress.clone();
        // When both sinks stop, let the VDD watchdog recover the source.
        // Only switch renderers if native playback is still advancing.
        if (progress.failed.get() || t - progress.last.get() > 1800.)
            && (native_advanced || !element("app").has_attribute("data-vdd"))
        {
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
    // Keep native playback on the lightweight 60 fps direct path.
    // Detail and high refresh can draw immediately if supported.
    toggle().set_checked(
        matches!(
            quality().value().as_str(),
            "detail60" | "detail120" | "game120"
        ) && (element("app").has_attribute("data-trial-ms")
            || element("app").has_attribute("data-vdd")),
    );
}

pub(super) fn install(app: &Rc<App>) -> JsResult<()> {
    event(&element("pixel-fit"), "change", fit_picture)?;
    event(&window(), "resize", fit_picture)?;
    event(&element("video"), "resize", fit_picture)?;
    if element("app").has_attribute("data-vdd") {
        let select = quality();
        while let Some(option) = select.query_selector("option:not([value^=game])")? {
            option.remove();
        }
        // Local measurement hosts keep their explicit 120 Hz baseline.
        if element("app").has_attribute("data-desktop") {
            display::install(app)?;
        } else if element("app").has_attribute("data-local-display") {
            select.set_value("game60");
        } else {
            select.set_value("game120");
        }
        profile_changed();
    }
    let a = app.clone();
    event(&toggle(), "change", move || {
        if a.link.borrow().as_ref().is_some_and(|l| l.live) {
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
