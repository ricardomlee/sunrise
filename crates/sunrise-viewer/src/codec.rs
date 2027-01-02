//! Select only codecs offered by the current WebRTC transceiver. Never
//! infer WebRTC decoding support from a file decoder or a browser brand.
use super::*;
use js_sys::{Function, Object, Promise, Reflect};

fn offered(sdp: &str, mime: &str) -> bool {
    sdp.lines().any(|line| {
        let Some((pt, format)) = line
            .strip_prefix("a=rtpmap:")
            .and_then(|s| s.split_once(' '))
        else {
            return false;
        };
        if !format.eq_ignore_ascii_case(&format!("{mime}/90000")) {
            return false;
        }
        let key = format!("a=fmtp:{pt} ");
        let params = sdp
            .lines()
            .find_map(|l| l.strip_prefix(&key))
            .unwrap_or_default();
        let value = |name: &str| {
            params
                .split(';')
                .find_map(|item| item.trim().strip_prefix(name))
        };
        match mime {
            "AV1" => value("profile=").is_none_or(|p| p == "0"),
            "H265" => {
                value("profile-id=").is_none_or(|p| p == "1")
                    && value("tx-mode=").is_none_or(|m| m.eq_ignore_ascii_case("SRST"))
            }
            _ => false,
        }
    })
}

async fn efficient(mime: &str, width: u32, height: u32, fps: u32) -> JsResult<bool> {
    let cap = Reflect::get(&window().navigator(), &"mediaCapabilities".into())?;
    let method: Function = Reflect::get(&cap, &"decodingInfo".into())?.dyn_into()?;
    let config = Object::new();
    let video = Object::new();
    Reflect::set(&config, &"type".into(), &"webrtc".into())?;
    Reflect::set(&config, &"video".into(), &video)?;
    Reflect::set(
        &video,
        &"contentType".into(),
        &format!("video/{mime}").into(),
    )?;
    for (key, val) in [
        ("width", width),
        ("height", height),
        ("framerate", fps),
        ("bitrate", 12_000_000),
    ] {
        Reflect::set(&video, &key.into(), &val.into())?;
    }
    let check: Promise = method.call1(&cap, &config)?.dyn_into()?;
    let timeout = Promise::new(&mut |resolve, _| {
        let _ = window().set_timeout_with_callback_and_timeout_and_arguments_0(&resolve, 100);
    });
    let info = JsFuture::from(Promise::race(&js_sys::Array::of2(&check, &timeout))).await?;
    Ok(["supported", "smooth", "powerEfficient"].iter().all(|key| {
        Reflect::get(&info, &(*key).into())
            .ok()
            .and_then(|v| v.as_bool())
            == Some(true)
    }))
}

pub(super) async fn choose(sdp: &str) -> &'static str {
    let choice = display::codec_choice();
    let fps = if selected_quality().ends_with("120") {
        120
    } else {
        60
    };
    let size = display::current();
    let Some((w, h)) = size
        .split_once('x')
        .and_then(|(w, h)| Some((w.parse().ok()?, h.parse().ok()?)))
    else {
        return "h264";
    };
    for (codec, mime) in [("av1", "AV1"), ("hevc", "H265")] {
        if !offered(sdp, mime) {
            continue;
        }
        if choice == codec
            || (choice == "auto" && fps == 60 && efficient(mime, w, h, fps).await.unwrap_or(false))
        {
            return codec;
        }
    }
    "h264"
}
