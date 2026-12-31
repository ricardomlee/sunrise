"""Time frame-matched loopback playback on isolated Web fixtures. No desktop input."""
import argparse
import json
import math
import os
import queue
import re
import statistics
import subprocess
import tempfile
import threading
from pathlib import Path

from playwright.sync_api import TimeoutError as PlaywrightTimeout, sync_playwright

FIELDS = ["total", "wait", "capture", "encode", "queue", "residual", "client", "decode", "render"]


def aggregate(traces):
    columns = {key: [] for key in FIELDS}
    for row in traces:
        if len(row) != len(FIELDS):
            raise ValueError("trace field count")
        values = [None if x == "-" else float(x) for x in row]
        if any(v is not None and not 0 <= v <= 2200 for v in values):
            raise ValueError("out-of-range trace")
        if all(v is not None for v in values[:7]):
            if abs(values[0] - sum(values[1:7])) > .002:
                raise ValueError("inconsistent host or client interval")
        for key, value in zip(FIELDS, values):
            if value is not None:
                columns[key].append(value)
    result = {}
    for key, a in columns.items():
        if a:
            a.sort()
            result[key] = [len(a), round(statistics.median(a), 3),
                           round(a[math.ceil(.95*len(a))-1], 3)]
    return result


WGC_FIELDS = ["presents", "busy", "occluded", "callbacks", "taken",
              "after_callback", "invalid_at_poll", "missing_stamp"]


def wgc_counts(line):
    if not re.fullmatch(r"bench-wgc(?: [0-9]{1,20}){8}", line):
        return None
    return dict(zip(WGC_FIELDS, map(int, line.split()[1:]), strict=True))


def host_link(process, counts):
    q = queue.Queue()

    def consume():
        for line in process.stdout:
            match = re.fullmatch(r"(http://127\.0\.0\.1:[0-9]+)/#([0-9a-f]{48})", line.strip())
            if match:
                q.put(match.groups())
            elif report := wgc_counts(line.strip()):
                counts.put(report)
        q.put(None)

    threading.Thread(target=consume, daemon=True).start()
    item = q.get(timeout=20)
    if item is None:
        raise RuntimeError("host startup")
    return item


def trial(browser, link, source, fps, route, seconds, playout, render=None, ffmpeg=None):
    # The normal signed-in browser is never used. Record only numeric probe
    # ids and counters, never credentials, video payloads or input events.
    page = browser.new_page(viewport={"width": 1920, "height": 1080})
    page.set_default_timeout(12000)
    origin, token = link
    probes, intervals, sessions, faults = set(), [], [], []
    recording = False

    def sent(data):
        if recording and isinstance(data, str) and re.fullmatch(r"probe \d+", data):
            probes.add(int(data.split()[1]))

    def received(data):
        if recording and isinstance(data, str) and data.startswith("meter "):
            parts = data.split()
            if len(parts) == 10 and parts[3] != "-":
                intervals.append(parts[2:])

    def socket(ws):
        ws.on("framesent", sent)
        ws.on("framereceived", received)

    def response(r):
        if r.status == 200 and r.url in (origin + "/frames", origin + "/offer"):
            sessions.append((r.url.split("/")[-1], r.headers.get("x-sunrise-source"),
                             r.request.headers.get("x-sunrise-quality")))

    page.on("response", response)
    page.on("websocket", socket)
    page.on("pageerror", lambda _: faults.append(True))
    stage = "open viewer"
    try:
        if playout:
            page.add_init_script(path=Path(__file__).with_name("rtc-playout.js"))
        if render:
            page.add_init_script(path=Path(__file__).with_name("rtc-render.js"))
        page.goto(origin)
        page.locator("#settings").click()
        page.locator("#quality").select_option(f"game{fps}")
        page.locator("#recover").uncheck()
        page.locator("#dismiss").click()
        if route == "WebCodecs":
            page.locator("#web-only").check()
        page.locator("#key").fill(token)
        page.locator("#connect").click()
        stage = "first picture"
        page.locator("body[data-state=live]").wait_for(timeout=20000)
        stage = "companion telemetry"
        page.locator("#performance").click()
        page.locator("#perf-path", has_text="本机").wait_for()
        expected = ("frames" if route == "WebCodecs" else "offer",
                    source, f"game{fps}")
        if sessions != [expected]:
            raise RuntimeError("unexpected source or transport fallback")
        if page.locator("#control").is_visible() or page.locator("#sound").is_visible():
            raise RuntimeError("read-only fixture required")
        page.evaluate("""() => {
          window.samples = new Map();
          const el = document.querySelector("#perf-probe");
          new MutationObserver(() => {
            if (!el.dataset.trace) return;
            const [id,...row] = el.dataset.trace.split(" ");
            samples.set(Number(id), row);
          }).observe(el, {attributes:true, attributeFilter:["data-trace"]});
        }""")
        page.wait_for_timeout(3000)
        stage = "validate playback"
        if source != "replay" and not page.locator("#metrics").inner_text().startswith("1920 × 1080"):
            raise RuntimeError("unexpected dimensions")
        if page.locator("#perf-transport").inner_text() != route:
            raise RuntimeError("unexpected playback route")
        # A moving decoded picture must be present. Pixels stay inside the tab.
        check = """() => {
          const c = document.createElement("canvas");
          c.width = 64; c.height = 36;
          const ctx = c.getContext("2d");
          const src = document.querySelector("#canvas:not([hidden]),#video:not([hidden])");
          ctx.drawImage(src, 0,0,64,36);
          const pixels = ctx.getImageData(0,0,64,36).data;
          const changed = window.last && pixels.some((v,i)=>Math.abs(v-window.last[i])>16);
          window.last = pixels;
          return changed && new Set(pixels).size > 20;
        }"""
        page.evaluate(check)
        page.wait_for_timeout(377)
        if not page.evaluate(check):
            raise RuntimeError("static output")
        page.wait_for_timeout(900)
        composite = None
        if render:
            if source != "replay" or route != "WebRTC" or playout != "immediate":
                raise RuntimeError("expected isolated WebRTC replay")
            stage = "prepare synthetic comparison"
            page.set_viewport_size({"width": 1280, "height": 360})
            page.evaluate("mode => prepareRender(mode)", render)
            page.wait_for_timeout(1200)
            if render != "video":
                from rtc_render import Composite
                composite = Composite(page)
        page.evaluate("""() => {
          window.plays = [];
          const el = document.querySelector("#perf-play");
          new MutationObserver(() => {
            const n = Number(el.textContent);
            if (Number.isFinite(n)) plays.push(n);
          }).observe(el, {childList:true});
        }""")
        if playout:
            page.evaluate("startRtcSample()")
        recording = True
        stage = "measure"
        page.wait_for_timeout(seconds * 1000)
        recording = False
        if composite:
            composite.stop()
        rtc = page.evaluate("endRtcSample()") if playout else None
        if render:
            page.set_viewport_size({"width": 1920, "height": 1080})
        plays = page.evaluate("plays.slice()")
        page.wait_for_timeout(1800)
        rows = [row for key, row in page.evaluate("Array.from(samples)") if key in probes]
        if faults or sessions != [expected] or not intervals:
            raise RuntimeError(f"session or telemetry error (sessions={len(sessions)}, "
                               f"errors={len(faults)}, intervals={len(intervals)})")
        backend = {"bench-window": "wgc", "bench-gpu": "gpu", "replay": "file"}[source]
        if any(row[0] != backend for row in intervals):
            raise RuntimeError("unexpected backend")
        summary = aggregate(rows)
        if source != "replay" and summary.get("encode", [0])[0] != len(rows):
            raise RuntimeError("incomplete host trace")
        avg = lambda i: round(statistics.mean(float(x[i]) for x in intervals), 2)
        result = dict(source=source, fps=fps, route=route, seconds=seconds,
                      probes=len(probes), matched=len(rows), output_fps=avg(1),
                      fresh_fps=avg(2) if source != "replay" else None,
                      play_fps=round(statistics.mean(plays), 2),
                      skipped=sum(int(x[-1]) for x in intervals),
                      latency_ms=summary)
        if rtc:
            result.update(playout=playout, rtc=rtc)
            if rtc["negotiated"] != (playout == "immediate"):
                result["failure"] = "playout extension negotiation mismatch"
            elif not rtc["ms"]["total"]:
                result["failure"] = "no valid presentation samples"
        if not rows and not rtc:
            result["failure"] = "no matching samples"
        stage = "stop host session"
        with page.expect_response(lambda r: r.url == origin+"/stop" and r.status == 204):
            page.locator("#stop").click()
        page.wait_for_timeout(500)
        if render:
            stats = rtc["render"]
            elapsed = stats["elapsed_ms"] / 1000
            if (elapsed <= 0 or not stats["raf_ms"] or
                    not rtc["inbound"]["framesDecoded"]):
                raise RuntimeError("incomplete render counters")
            stats.update(decoded_fps=round(rtc["inbound"]["framesDecoded"] / elapsed, 2),
                         raf_fps=round(stats["raf_count"] / elapsed, 2))
            if composite:
                comparison = composite.results(ffmpeg, render == "swap")
                stats["composite"] = comparison
                stats["draw_fps"] = round(stats["draws"] / elapsed, 2)
                if comparison["valid"] < max(60, comparison["samples"] * .9):
                    result["failure"] = "insufficient valid marker pairs"
                if stats["fault"] or not stats["draws"]:
                    result["failure"] = "canvas processor failed"
        return result
    except PlaywrightTimeout:
        # Never print request URLs, credentials, page text or desktop data.
        raise RuntimeError(f"timeout at {stage} (sessions={len(sessions)}, "
                           f"errors={len(faults)}, probes={len(probes)})") from None
    finally:
        page.close()


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("host", type=Path)
    parser.add_argument("--chrome", required=True, type=Path)
    parser.add_argument("--seconds", type=int, default=30)
    parser.add_argument("--fps", type=int, choices=(60, 120), help="isolate a single game rate")
    parser.add_argument("--route", choices=("WebCodecs", "WebRTC"), help="isolate one playback path")
    parser.add_argument("--rtc-playout", choices=("baseline", "immediate"),
                        help="WebRTC only: measure all callbacks, with or without the RTP hint")
    mode = parser.add_mutually_exclusive_group(required=True)
    mode.add_argument("--gpu", type=Path, help="60 frames of 1080p raw I420, offscreen")
    mode.add_argument("--window", type=Path, help="same input, show and capture our own popup")
    mode.add_argument("--replay", type=Path, help="Annex B transport sanity check only")
    mode.add_argument("--rtc-render", choices=("video", "pair", "swap"),
                      help="synthetic WebRTC replay only, with optional side-by-side canvas")
    parser.add_argument("--render-height", type=int, choices=(360, 1080),
                        help="numbered synthetic replay height, default 1080")
    parser.add_argument("--ffmpeg", type=Path)
    args = parser.parse_args()
    if not 6 <= args.seconds <= 60:
        parser.error("expected 6..60 seconds")
    if args.replay and args.fps == 120:
        parser.error("replay sanity test uses the 60 fps profile")
    if args.render_height and not args.rtc_render:
        parser.error("--render-height requires --rtc-render")
    if args.rtc_render:
        if not args.ffmpeg or not args.fps or args.seconds > 30 or args.rtc_playout == "baseline":
            parser.error("--rtc-render requires --ffmpeg, --fps, 6..30 seconds and immediate playout")
        args.rtc_playout = "immediate"
    if args.rtc_playout:
        if args.route == "WebCodecs":
            parser.error("--rtc-playout requires WebRTC")
        args.route = "WebRTC"
    env = {k: v for k, v in os.environ.items() if not k.upper().startswith("SUNRISE_")}
    command = [str(args.host.resolve(strict=True))]
    if args.rtc_playout == "immediate":
        command.append("--rtc-immediate")
    browser_path = str(args.chrome.resolve(strict=True))
    with tempfile.TemporaryDirectory(dir="target") as tmp:
        if args.rtc_render:
            from rtc_render import generate
            fixture = (Path(tmp) / "numbered.h264").resolve()
            args.ffmpeg = args.ffmpeg.resolve(strict=True)
            generate(args.ffmpeg, fixture, args.fps, args.render_height or 1080)
            env["SUNRISE_H264_PATH"] = str(fixture)
            command.append("--bench-replay")
            source = "replay"
        elif args.replay:
            env.update(SUNRISE_VIDEO_SOURCE="file", SUNRISE_H264_PATH=str(args.replay.resolve(strict=True)))
            source = "replay"
        else:
            clip = (args.gpu or args.window).resolve(strict=True)
            if not args.ffmpeg or not clip.is_file() or clip.stat().st_size != 3110400 * 60:
                parser.error("expected --ffmpeg and 60 I420 frames")
            dst = (Path(tmp) / "loop.bgra").resolve()
            subprocess.run([str(args.ffmpeg.resolve(strict=True)), "-nostdin", "-loglevel", "error",
                            "-f", "rawvideo", "-pixel_format", "yuv420p", "-video_size", "1920x1080",
                            "-framerate", "60", "-i", str(clip), "-vf",
                            "scale=in_range=tv:in_color_matrix=bt601:out_range=pc,format=bgra",
                            "-f", "rawvideo", str(dst)], check=True, timeout=40)
            env["SUNRISE_TEST_BGRA"] = str(dst)
            source = "bench-gpu" if args.gpu else "bench-window"
            command.append("--" + source)
        host = subprocess.Popen(command, env=env, stdout=subprocess.PIPE,
                                encoding="utf-8", errors="replace")
        try:
            counts = queue.Queue()
            link = host_link(host, counts)
            with sync_playwright() as pw:
                browser = pw.chromium.launch(executable_path=browser_path,
                    args=["--allow-loopback-in-peer-connection",
                          "--disable-features=WebRtcHideLocalIpsWithMdns"])
                try:
                    for fps in ([60] if args.replay else [60, 120]):
                        if args.fps and fps != args.fps:
                            continue
                        routes = ["WebCodecs", "WebRTC"]
                        if fps == 120:
                            routes.reverse()
                        for route in routes:
                            if args.route and route != args.route:
                                continue
                            try:
                                report = trial(browser, link, source, fps, route, args.seconds,
                                               args.rtc_playout, args.rtc_render, args.ffmpeg)
                                if args.rtc_render:
                                    sampled = report["rtc"]["render"]
                                    if sampled["height"] != (args.render_height or 1080):
                                        report["failure"] = "unexpected synthetic replay dimensions"
                            except Exception as exc:
                                # No Playwright stack traces containing private URLs or key values.
                                reason = str(exc) if type(exc) in (RuntimeError, ValueError) else type(exc).__name__
                                report = dict(source=source, fps=fps, route=route, failure=reason)
                            if args.window:
                                try:
                                    report["wgc"] = counts.get(timeout=3)
                                except queue.Empty:
                                    report.setdefault("failure", "no WGC session summary")
                            print(json.dumps(report, allow_nan=False), flush=True)
                            if "failure" in report:
                                raise RuntimeError("incomplete trial")
                finally:
                    browser.close()
        finally:
            if host.poll() is None:
                host.terminate()
            host.wait(timeout=8)


if __name__ == "__main__":
    try:
        main()
    except Exception as error:
        raise SystemExit("Web benchmark stopped: " + type(error).__name__) from None
