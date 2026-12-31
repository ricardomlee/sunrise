//! H.264 over a streaming same-origin fetch when UDP is unavailable.
//! WebCodecs owns the actual decoder. Never hold a VideoFrame after drawing it.
use super::*;
use js_sys::{Reflect, Uint8Array};
use web_sys::{
    CanvasRenderingContext2d, EncodedVideoChunk, EncodedVideoChunkInit, EncodedVideoChunkType,
    HtmlCanvasElement, ReadableStreamDefaultReader, VideoDecoder, VideoDecoderConfig,
    VideoDecoderInit, VideoFrame,
};

pub(super) fn canvas() -> HtmlCanvasElement {
    element("canvas").unchecked_into()
}

// Mirrors the authenticated, zero-payload status record in sunrise-web/frames.rs.
fn terminal_message(code: u8) -> &'static str {
    match code {
        1 => "主机仍在释放上一次采集资源，请稍后重新连接。",
        2 if game_mode() => {
            "游戏模式未能生成首帧。请检查主机的显卡与桌面状态，或切回「流畅」重连。"
        }
        2 => "主机未能生成首帧，请检查桌面是否可用及编码器是否正常。",
        3 => "主机停止输出画面，请检查桌面采集和编码器。",
        4 => "主机发送的 H.264 数据格式不完整，请重新连接。",
        5 => "等待主机输出视频帧超时，请重新连接。",
        6 => "网页接收视频过慢，请检查连接并重试。",
        7 => SESSION_OFFLINE,
        8 => PARSEC_UNAVAILABLE,
        9 => "无法创建或维持虚拟屏。请检查主机本地桌面、Parsec VDD 版本和其他显示管理程序。",
        _ => "主机已结束本次视频传输，请重新连接。",
    }
}

struct Decoder {
    inner: VideoDecoder,
    monitor: Rc<performance::Monitor>,
    submitted: Rc<Cell<f64>>,
    _on_frame: Closure<dyn FnMut(VideoFrame)>,
    _on_error: Closure<dyn FnMut()>,
    failed: Rc<Cell<bool>>,
    initialized: bool,
}

impl Drop for Decoder {
    fn drop(&mut self) {
        let _ = self.inner.close();
    }
}

impl Decoder {
    fn new(rendered: Rc<Cell<u32>>, monitor: Rc<performance::Monitor>) -> JsResult<Self> {
        let output = canvas();
        let ctx = output
            .get_context("2d")?
            .ok_or("无法创建画布。")?
            .dyn_into::<CanvasRenderingContext2d>()?;
        let submitted = Rc::new(Cell::new(0.));
        let newest = submitted.clone();
        let interval_ms = match selected_quality().as_str() {
            "game60" => 1000. / 60.,
            "game120" => 1000. / 120.,
            _ => f64::INFINITY,
        };
        let mut last_draw = f64::NEG_INFINITY;
        let meter = monitor.clone();
        let on_frame = Closure::wrap(Box::new(move |frame: VideoFrame| {
            let stamp = frame.timestamp();
            let measured = meter.active().then(now);
            // A decoder can deliver every frame on time while running a few
            // frames behind submission. Only coalesce a burst immediately
            // after painting, never throttle that steady output to a fixed rate.
            if stamp.is_some_and(|t| newest.get() - t > 1.5 * interval_ms * 1000.)
                && measured.unwrap_or_else(now) - last_draw < interval_ms / 4.
            {
                frame.close();
                if let Some(start) = measured {
                    meter.decoded(stamp, start, None);
                }
                return;
            }
            if output.width() != frame.display_width() || output.height() != frame.display_height()
            {
                output.set_width(frame.display_width());
                output.set_height(frame.display_height());
            }
            let painted = ctx.draw_image_with_video_frame(&frame, 0., 0.).is_ok();
            if painted {
                rendered.set(rendered.get().wrapping_add(1));
                last_draw = now();
            }
            frame.close();
            if let Some(start) = measured {
                meter.decoded(stamp, start, painted.then_some(last_draw));
            }
        }) as Box<dyn FnMut(VideoFrame)>);
        let failed = Rc::new(Cell::new(false));
        let flag = failed.clone();
        let on_error = Closure::wrap(Box::new(move || flag.set(true)) as Box<dyn FnMut()>);
        let init = VideoDecoderInit::new(
            on_error.as_ref().unchecked_ref(),
            on_frame.as_ref().unchecked_ref(),
        );
        let inner = VideoDecoder::new(&init)
            .map_err(|_| "此浏览器不支持 WebCodecs，请用新版 Chrome 或 Edge。")?;
        Ok(Self {
            inner,
            monitor,
            submitted,
            _on_frame: on_frame,
            _on_error: on_error,
            failed,
            initialized: false,
        })
    }

    fn decode(&mut self, packet: &[u8]) -> JsResult<()> {
        let received = self.monitor.active().then(now);
        if self.failed.get() {
            return Err("浏览器未能解码 H.264，请检查主机输出。".into());
        }
        if !self.initialized {
            let codec = format!("avc1.{:02X}{:02X}{:02X}", packet[5], packet[6], packet[7]);
            let config = VideoDecoderConfig::new(&codec);
            config.set_optimize_for_latency(true);
            self.inner.configure(&config)?;
            self.initialized = true;
        }
        let queue = self.inner.decode_queue_size();
        if queue > 60 {
            return Err("解码队列已满，请关闭其他耗用显卡的应用后重连。".into());
        }
        let kind = if packet[4] == 1 {
            EncodedVideoChunkType::Key
        } else {
            EncodedVideoChunkType::Delta
        };
        let timestamp = u64::from_le_bytes(packet[8..16].try_into().unwrap()) as f64;
        let data = Uint8Array::from(&packet[16..]);
        let chunk = EncodedVideoChunk::new(&EncodedVideoChunkInit::new(&data, timestamp, kind))?;
        self.monitor.submitted(timestamp, queue + 1, received);
        self.inner.decode(&chunk)?;
        self.submitted.set(timestamp);
        Ok(())
    }
}

// Keep authorization, session policy and codec errors terminal. Only a
// transport interruption after an actual picture may consume a retry.
enum Failure {
    Permanent(JsValue),
    Interrupted(&'static str),
}

impl From<JsValue> for Failure {
    fn from(value: JsValue) -> Self {
        Self::Permanent(value)
    }
}

impl App {
    pub(super) fn fallback(self: &Rc<Self>) {
        let Ok(abort) = web_sys::AbortController::new() else {
            self.close("无法启动备用通道。");
            return;
        };
        let mut current = self.link.borrow_mut();
        let Some(link) = current.as_mut() else {
            return;
        };
        if link.http.is_some() {
            return;
        }
        self.clear_surface();
        link.drawing = false;
        self.remote.detach(false);
        link.peer.set_ontrack(None);
        link.peer.close();
        video().set_src_object(None);
        show("video", false);
        show("canvas", true);
        link.live = false;
        link.sampled = now();
        link.last_frame = now();
        link.frames = 0;
        let rendered = Rc::new(Cell::new(0));
        link.http = Some((abort.clone(), rendered.clone()));
        let previous = std::mem::take(&mut link.id);
        let app = self.clone();
        let epoch = self.generation.get();
        let key = self.key.borrow().clone();
        if link.played {
            display("starting", "正在恢复", "正在通过网页通道恢复画面…");
        } else {
            display("starting", "正在连接", "正在通过网页接收视频…");
        }
        spawn_local(async move {
            let result = app.receive(epoch, &previous, &key, abort, rendered).await;
            if epoch != app.generation.get() {
                return;
            }
            match result {
                Ok(()) => {}
                Err(Failure::Permanent(err)) => {
                    app.close(
                        &err.as_string()
                            .unwrap_or_else(|| "网页播放器出错，请重新连接。".into()),
                    );
                }
                Err(Failure::Interrupted(msg)) => {
                    let mut current = app.link.borrow_mut();
                    let Some(link) = current.as_mut() else {
                        return;
                    };
                    app.remote.detach(false);
                    if link.played && recover() && link.retries < 2 {
                        app.note_recovery();
                        let delay = if link.retries == 0 { 1000. } else { 2500. };
                        link.live = false;
                        link.retries += 1;
                        link.retry_at = Some(now() + delay);
                        display(
                            "starting",
                            "正在恢复",
                            &format!("网页视频中断，正在重试（{}/2）…", link.retries),
                        );
                    } else {
                        drop(current);
                        app.close(msg);
                    }
                }
            }
        });
    }

    async fn receive(
        self: &Rc<Self>,
        epoch: u32,
        old: &str,
        key: &str,
        abort: web_sys::AbortController,
        rendered: Rc<Cell<u32>>,
    ) -> Result<(), Failure> {
        if !old.is_empty() {
            let stopped = JsFuture::from(self.stop_session(key, old, true, None)?).await;
            if stopped.is_err() && self.generation.get() == epoch {
                // A failed stop must be retried with the same id. Never ask the
                // server to stop an unknown viewer.
                if let Some(link) = self.link.borrow_mut().as_mut() {
                    link.id = old.to_owned();
                }
                return Err(Failure::Interrupted("联系不到主机，请检查网络后重新连接。"));
            }
        }
        if self.generation.get() != epoch {
            return Ok(());
        }
        let mut decoder = Decoder::new(rendered, self.remote.monitor.clone())?;
        let game = game_mode();
        let options = RequestInit::new();
        options.set_method("POST");
        options.set_signal(Some(&abort.signal()));
        let request = Request::new_with_str_and_init("/frames", &options)?;
        if let Some(reason) = self.link.borrow().as_ref().and_then(|l| l.reason) {
            reason.attach(&request)?;
        }
        request
            .headers()
            .set("Authorization", &format!("Bearer {key}"))?;
        request
            .headers()
            .set("x-sunrise-quality", &selected_quality())?;
        let response = self
            .open_session(epoch, key, window().fetch_with_request(&request))
            .await
            .map_err(|_| Failure::Interrupted("网页视频通道无法连接，请检查网络后重试。"))?;
        if self.generation.get() != epoch {
            return Ok(());
        }
        self.record_response(&response)?;
        let reader = ReadableStreamDefaultReader::new(
            &response
                .body()
                .ok_or(Failure::Interrupted("主机没有返回视频。"))?,
        )?;
        let mut bytes = Vec::<u8>::new();
        loop {
            let chunk = JsFuture::from(reader.read())
                .await
                .map_err(|_| Failure::Interrupted("网页视频流已中断，请检查网络后重新连接。"))?;
            if self.generation.get() != epoch {
                return Ok(());
            }
            if Reflect::get(&chunk, &"done".into())?.is_truthy() {
                return Err(Failure::Interrupted(if decoder.initialized {
                    "视频通道意外结束，请检查连接并重试。"
                } else {
                    "视频通道在收到第一帧前已关闭，请确认主机桌面仍处于活动状态。"
                }));
            }
            let value = Reflect::get(&chunk, &"value".into())?.dyn_into::<Uint8Array>()?;
            let len = bytes.len();
            bytes.resize(len + value.length() as usize, 0);
            value.copy_to(&mut bytes[len..]);
            let mut pos = 0;
            while bytes.len() - pos >= 16 {
                let n = u32::from_le_bytes(bytes[pos..pos + 4].try_into().unwrap()) as usize;
                if n == 0 {
                    let code = bytes[pos + 4];
                    let msg = terminal_message(code);
                    return Err(match code {
                        3 | 5 | 6 => Failure::Interrupted(msg),
                        _ => Failure::Permanent(msg.into()),
                    });
                }
                if n > 16 * 1024 * 1024 {
                    return Err(Failure::Permanent("视频帧长度无效。".into()));
                }
                if bytes.len() - pos < n + 16 {
                    break;
                }
                // A single fetch read can carry seconds of video after the
                // browser has stalled. Yield a task (not just a microtask)
                // so WebCodecs can deliver output before admitting more.
                if game && decoder.inner.decode_queue_size() >= 8 {
                    let until = now() + 1000.;
                    while decoder.inner.decode_queue_size() >= 8 {
                        let turn = js_sys::Promise::new(&mut |resolve, reject| {
                            if let Err(e) = window()
                                .set_timeout_with_callback_and_timeout_and_arguments_0(&resolve, 1)
                            {
                                let _ = reject.call1(&JsValue::UNDEFINED, &e);
                            }
                        });
                        JsFuture::from(turn).await?;
                        if self.generation.get() != epoch {
                            return Ok(());
                        }
                        if abort.signal().aborted()
                            || now() >= until && decoder.inner.decode_queue_size() >= 8
                        {
                            return Err(Failure::Interrupted(
                                "解码器长时间没有响应，请尝试降低帧率。",
                            ));
                        }
                    }
                }
                decoder.decode(&bytes[pos..pos + 16 + n]).map_err(|e| {
                    if e.is_string() {
                        e
                    } else {
                        "浏览器未能解码 H.264 视频。".into()
                    }
                })?;
                pos += 16 + n;
            }
            bytes.drain(..pos);
        }
    }
}
