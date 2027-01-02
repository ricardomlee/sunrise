"""Time frame-matched loopback playback on isolated Web fixtures. No desktop input."""
import argparse
import csv
import json
import math
import os
import queue
import re
import statistics
import subprocess
import tempfile
import threading
import time
from pathlib import Path

from playwright.sync_api import TimeoutError as PlaywrightTimeout, sync_playwright

FIELDS = ["total", "wait", "capture", "encode", "queue", "residual", "client", "decode", "render"]


def aggregate(traces):
    columns = {key: [] for key in FIELDS}
    columns["total_minus_host_wait"] = []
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
        if values[0] is not None and values[1] is not None and values[0] >= values[1]:
            columns["total_minus_host_wait"].append(values[0] - values[1])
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


def host_link(process, counts, timeout=20):
    q = queue.Queue()

    def consume():
        for line in process.stdout:
            match = re.fullmatch(r"(http://(?:127\.0\.0\.1|\[::1\]):[0-9]+)/#([0-9a-f]{48})", line.strip())
            if match:
                q.put(match.groups())
            elif report := wgc_counts(line.strip()):
                counts.put(report)
        q.put(None)

    threading.Thread(target=consume, daemon=True).start()
    item = q.get(timeout=timeout)
    if item is None:
        raise RuntimeError("host startup")
    return item


class Backlog:
    """One lossless delay on the synthetic loopback peer, never on the retry."""

    def __init__(self, page, origin, command):
        self.process = None
        self.command = command
        page.route(origin + "/offer", self.offer)

    def offer(self, route):
        if self.process is not None:
            route.continue_()
            return
        response = route.fetch(max_redirects=0)
        answer = response.text()
        ports = re.findall(r"(?im)^a=candidate:[^\r\n]+? 127\.0\.0\.1 (\d+) typ host", answer)
        if response.status != 200 or len(ports) != 1 or int(ports[0]) < 1024:
            route.abort()
            return
        self.process = subprocess.Popen(self.command, stdin=subprocess.PIPE,
                                        stdout=subprocess.PIPE, text=True)
        self.process.stdin.write(ports[0] + "\n")
        self.process.stdin.flush()
        port, self.hold_ms, self.batch = map(int, self.process.stdout.readline().split())
        route.fulfill(response=response,
                      body=answer.replace(" 127.0.0.1 " + ports[0] + " typ host",
                                          f" 127.0.0.1 {port} typ host"))

    def hold(self, page, recover):
        if not self.process:
            raise RuntimeError("missing loopback fixture")
        if recover:
            page.evaluate("interruptRtc(false)")
        self.process.stdin.write("hold\n")
        self.process.stdin.flush()
        # Observe the last 200 ms of the delay and the following catch-up.
        page.wait_for_timeout(self.hold_ms - 200)
        if recover:
            page.wait_for_function("() => window.recoveryMs > 0", timeout=4000)
            return round(page.evaluate("window.recoveryMs"), 1)

    def finish(self):
        output, _ = self.process.communicate(timeout=2)
        if self.process.returncode or not re.fullmatch(r"\d+ \d+ \d+\s*", output):
            raise RuntimeError("missing delay counters")
        markers, start, end = map(int, output.split())
        if not markers:
            raise RuntimeError("no queued pictures")
        return dict(queued_markers=markers, release_ms=start, drained_ms=end,
                    hold_ms=self.hold_ms, packets_per_arrival=self.batch)

    def close(self):
        if self.process and self.process.poll() is None:
            self.process.terminate()
            self.process.wait(timeout=2)


def trial(browser, link, source, fps, seconds, playout, render=None, ffmpeg=None, interrupt=None,
          trace_dir=None, page_index=0, backlog=None, fixture=None, clock_step=None):
    # The normal signed-in browser is never used. Record only numeric probe
    # ids and counters, never credentials, video payloads or input events.
    page = browser.new_page(viewport={"width": 1920, "height": 1080})
    page.set_default_timeout(12000)
    origin, token = link
    delay = Backlog(page, origin, fixture) if backlog else None
    probes, intervals, sessions, faults = set(), [], [], []
    stamps = {}
    echoes = {}
    active_id = None
    recording = False

    def sent(data):
        if recording and isinstance(data, str) and re.fullmatch(r"probe \d+", data):
            probes.add(int(data.split()[1]))
        if isinstance(data, str) and re.fullmatch(r"timing \d+ [01](?: (?:\d{1,7}|-)){10}", data):
            _, serial, first, *values = data.split()
            if int(serial) in probes:
                echoes[int(serial)] = [int(first)] + [None if x == "-" else int(x) for x in values]

    def received(data):
        if trace_dir and isinstance(data, str) and data.startswith("probe "):
            parts = data.split()
            if (len(parts) in (3, 7) and parts[1].isdecimal() and parts[2].isdecimal()
                    and int(parts[1]) in probes):
                stamps[int(parts[1])] = int(parts[2])
        if recording and isinstance(data, str) and data.startswith("meter "):
            parts = data.split()
            if len(parts) == 10 and parts[3] != "-":
                intervals.append(parts[2:])

    def socket(ws):
        ws.on("framesent", sent)
        ws.on("framereceived", received)

    def response(r):
        nonlocal active_id
        if r.status == 200 and r.url == origin + "/offer":
            if interrupt == "silent":
                active_id = r.headers.get("x-sunrise-session")
            sessions.append((r.url.split("/")[-1], r.headers.get("x-sunrise-source"),
                             r.request.headers.get("x-sunrise-quality")))

    page.on("response", response)
    page.on("websocket", socket)
    page.on("pageerror", lambda _: faults.append(True))
    stage = "open viewer"
    try:
        if playout:
            script = Path(__file__).with_name("rtc-playout.js").read_text(encoding="utf-8")
            if clock_step:
                script += "\nwindow.sunriseClockTest = " + json.dumps(clock_step) + ";\n"
                script += Path(__file__).with_name("rtc-clock.js").read_text(encoding="utf-8")
            page.add_init_script(script=("window.sunriseTrace=true;\n" if trace_dir else "") + script)
        if render:
            page.add_init_script(path=Path(__file__).with_name("rtc-render.js"))
        page.goto(origin)
        page.locator("#settings").click()
        page.locator("#quality").select_option(f"game{fps}")
        page.locator("#recover").set_checked(bool(interrupt or clock_step) or backlog == "recover")
        page.locator("#dismiss").click()
        page.locator("#key").fill(token)
        # Observe the viewer's first advancing picture with nonzero dimensions.
        # The interval includes the viewer's own polling delay.
        page.evaluate("""() => {
          document.querySelector("#connect").addEventListener("click", () => {
            const start = performance.now();
            new MutationObserver((_, watcher) => {
              if (document.body.dataset.state !== "live") return;
              window.connectToLive = performance.now() - start;
              watcher.disconnect();
            }).observe(document.body, {attributes:true, attributeFilter:["data-state"]});
          }, {once:true, capture:true});
        }""")
        page.locator("#connect").click()
        stage = "first picture"
        page.locator("body[data-state=live]").wait_for(timeout=20000)
        live_ms = round(page.evaluate("window.connectToLive"), 1)
        stage = "companion telemetry"
        page.locator("#performance").click()
        page.locator("#perf-path", has_text="本机").wait_for()
        expected = ("offer", source, f"game{fps}")
        if sessions != [expected]:
            raise RuntimeError("unexpected source or session count")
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
        sink = page.locator("#perf-transport").inner_text()
        vdd = source in ("bench-vdd", "bench-iddcx", "bench-iddcx-game")
        canvas = vdd and sink == "WebRTC · Canvas"
        if not canvas and sink != "WebRTC":
            raise RuntimeError("unexpected playback route")
        # A moving decoded picture must be present. Pixels stay inside the tab.
        check = """() => {
          const c = document.createElement("canvas");
          c.width = 64; c.height = 36;
          const ctx = c.getContext("2d");
          const src = document.querySelector("#rtc-canvas:not([hidden])") ??
            document.querySelector("#video:not([hidden])");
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
        expected_sessions = [expected]
        if delay:
            recovered_ms = delay.hold(page, backlog == "recover")
            if backlog == "recover":
                expected_sessions.append(expected)
                page.evaluate(check)
                page.wait_for_timeout(377)
                if (not page.evaluate(check) or page.locator("#attempts").inner_text() != "1"
                        or page.locator("#perf-transport").inner_text() != sink):
                    raise RuntimeError("backlog recovery failed")
        else:
            page.wait_for_timeout(900)
        composite = None
        if render:
            if source != "replay" or playout != "immediate":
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
          window.progress = [];
          const epoch = performance.now();
          const rx = document.querySelector("#perf-rx");
          new MutationObserver(() => {
            const v = rx.textContent.split(" / ").map(Number);
            if (v.length === 3 && v.every(Number.isFinite)) progress.push([...v,performance.now()-epoch]);
          }).observe(rx, {childList:true});
          const el = document.querySelector("#perf-play");
          new MutationObserver(() => {
            const n = Number(el.textContent);
            if (Number.isFinite(n)) plays.push(n);
          }).observe(el, {childList:true});
        }""")
        if playout:
            page.evaluate("startRtcSample()")
        if clock_step:
            page.evaluate("startClockTest()")
        recording = True
        stage = "measure"
        if trace_dir and seconds > 420:
            # Send small, numeric progress snapshots back to the terminal.
            # Keep the same peer and avoid including logging time in the wait.
            for edge in range(60, seconds, 60):
                page.wait_for_timeout(max(0, edge * 1000 - page.evaluate(
                    "performance.now() - readTrace().timeline[0].start")))
                counts = page.evaluate("""() => {
                    const {start, draws, counters} = readTrace().timeline[0];
                    const row = counters.at(-1);
                    return [Math.round(performance.now() - start), draws.length,
                            row?.[3], row?.[4], row?.[5], row?.[2], readTrace().timeline.length];
                }""")
                if all(isinstance(n, int) for n in counts):
                    print("rtc_progress", *counts, flush=True)
            elapsed = page.evaluate("performance.now() - readTrace().timeline[0].start")
            page.wait_for_timeout(max(0, seconds * 1000 - elapsed))
        else:
            page.wait_for_timeout(seconds * 1000)
        recording = False
        if composite:
            composite.stop()
        rtc = page.evaluate("defer => endRtcSample(defer)", bool(trace_dir)) if playout else None
        if render:
            page.set_viewport_size({"width": 1920, "height": 1080})
        plays = page.evaluate("plays.slice()")
        progress = page.evaluate("progress.slice()")
        if vdd and page.locator("#perf-transport").inner_text() != sink:
            raise RuntimeError("renderer changed during VDD test")
        page.wait_for_timeout(1800)
        matched = [(key, row) for key, row in page.evaluate("Array.from(samples)") if key in probes]
        rows = [row for _, row in matched]
        if faults or sessions != expected_sessions or not intervals:
            raise RuntimeError(f"session or telemetry error (sessions={len(sessions)}, "
                               f"errors={len(faults)}, intervals={len(intervals)})")
        backend = {"bench-window": "wgc", "bench-gpu": "gpu", "replay": "file",
                   "bench-vdd": "vdd-control", "bench-iddcx": "iddcx", "bench-iddcx-game": "iddcx"}[source]
        if any(row[0] != backend for row in intervals):
            raise RuntimeError("unexpected backend")
        summary = aggregate(rows)
        if source != "replay" and summary.get("encode", [0])[0] != len(rows):
            raise RuntimeError("incomplete host trace")
        avg = lambda i: round(statistics.mean(float(x[i]) for x in intervals), 2)
        result = dict(source=source, fps=fps, route="WebRTC", seconds=seconds, connect_to_live_ms=live_ms,
                      probes=len(probes), matched=len(rows), output_fps=avg(1),
                      fresh_fps=avg(2) if source != "replay" else None,
                      play_fps=round(statistics.mean(plays), 2),
                      skipped=sum(int(x[-1]) for x in intervals),
                      latency_ms=summary)
        if rtc:
            result.update(playout=playout, rtc=rtc)
            if echoes:
                stats = dict(n=len(echoes), rtc_first=sum(row[0] for row in echoes.values()))
                for i, name in enumerate(("ws", "rtc", "ice", "heartbeat", "probe"), start=1):
                    times = sorted(row[i] / 1000 for row in echoes.values() if row[i] is not None)
                    if times:
                        stats[name] = [len(times), round(statistics.median(times), 3),
                                       times[math.ceil(.95 * len(times))-1]]
                result["echo_ms"] = stats
            if vdd:
                # Report each real receiver interval, independently of host counts.
                if len(progress) < seconds // 2 or any(float(x[2]) <= 0 for x in intervals):
                    raise RuntimeError("missing VDD progress")
                deltas = [min(b[i] - a[i] for a, b in zip(progress, progress[1:])) for i in (1, 2)]
                result.update(sink=sink, receiver_intervals=len(progress)-1,
                              min_fresh_fps=min(float(x[2]) for x in intervals),
                              max_report_gap_ms=round(max(b[3]-a[3] for a,b in zip(progress,progress[1:])),1),
                              min_received_delta=deltas[0], min_decoded_delta=deltas[1])
                inbound = rtc["inbound"]
                if inbound["framesDecoded"] is not None and inbound["elapsed_ms"] > 0:
                    result["decoded_fps"] = round(inbound["framesDecoded"] * 1000 / inbound["elapsed_ms"], 2)
                if inbound.get("framesDropped", 0) and inbound["framesDropped"] > .01 * (inbound["framesReceived"] or 0):
                    result["warning"] = "receiver dropped more than 1% of received pictures"
                if min(deltas) <= 0 and clock_step not in ("paint", "decode"):
                    result["failure"] = "stalled VDD receiver"
            if rtc["negotiated"] != (playout == "immediate"):
                result["failure"] = "playout extension negotiation mismatch"
            elif not (rtc["valid_samples"] if trace_dir else rtc["ms"]["total"]):
                result["failure"] = "no valid presentation samples"
        if not rows and not rtc:
            result["failure"] = "no matching samples"
        if interrupt and "failure" not in result:
            stage = "recover WebRTC on the same page"
            page.evaluate("closePeer => interruptRtc(closePeer)", interrupt == "close")
            if interrupt == "silent":
                # End only our loopback producer, without closing the browser
                # peer or simulating a click. Never persist the lease ID.
                headers = {"Origin": origin, "Authorization": f"Bearer {token}",
                           "Content-Type": "text/plain"}
                if not active_id or page.request.post(origin + "/stop", data=active_id,
                                                      headers=headers, max_redirects=0).status != 204:
                    raise RuntimeError("could not interrupt source")
            page.wait_for_function("() => window.recoveryMs > 0", timeout=12000)
            page.wait_for_timeout(1400)
            page.evaluate(check)
            page.wait_for_timeout(377)
            if not page.evaluate(check):
                raise RuntimeError("static output after RTC recovery")
            page.evaluate("startRtcSample()")
            page.wait_for_timeout(6000)
            recovered = page.evaluate("endRtcSample()")
            checks = dict(sessions=sessions == [expected, expected], scripts=not faults,
                          attempts=page.locator("#attempts").text_content() == "1",
                          transport=page.locator("#perf-transport").text_content() == sink,
                          dimensions=page.locator("#metrics").inner_text().startswith("1920 × 1080"),
                          extension=recovered["negotiated"] == (playout == "immediate"),
                          decoded=recovered["inbound"]["framesDecoded"],
                          draws=not canvas or recovered["canvas"])
            invalid = [k for k, ok in checks.items() if not ok]
            if invalid:
                raise RuntimeError("unexpected playback after RTC recovery " + ", ".join(invalid))
            result["interrupt"] = dict(mode=interrupt, elapsed_ms=round(page.evaluate("window.recoveryMs"), 1),
                                       sink=sink, attempts=1, moving=True, rtc=recovered)
        stage = "stop host session"
        with page.expect_response(lambda r: r.url == origin+"/stop" and r.status == 204):
            page.locator("#stop").click()
        page.wait_for_timeout(500)
        if delay:
            queue_stats = delay.finish()
            if backlog == "observe" and not queue_stats["drained_ms"]:
                raise RuntimeError("queue did not drain")
            if backlog == "recover" and (queue_stats["release_ms"] or
                                         recovered_ms >= queue_stats["hold_ms"]):
                raise RuntimeError("recovery did not precede backlog release")
            result["backlog"] = dict(mode=backlog, recovered_ms=recovered_ms, **queue_stats)
        if trace_dir:
            # Compute percentiles only after the old and replacement peers
            # have stopped. The browser saved the original counter bounds.
            result["rtc"] = page.evaluate("deferredRtcReport()")
            if clock_step:
                sample = page.evaluate("clockResult()")
                result["clock_step"] = sample
                if sample["fresh_draw_ms"] is None or len(sample["blocks"]) != (0 if clock_step == "step" else 2):
                    result["failure"] = "missing post-step picture or incomplete clock fixture"
            # A half-hour 120 Hz trace has over 200k draw records. Transfer
            # as JSON to avoid expanding each number into a Playwright handle.
            # Retain the exact RTP association, including markers whose
            # replies arrived after recording stopped. No absolute clocks.
            timings = [[key, stamps.get(key), float(row[0]), float(row[1])]
                       for key, row in matched if "-" not in row[:2]]
            trace = page.evaluate("""([timings,echoes]) => {
                const trace = readTrace();
                trace.timeline[0].probes = timings;
                trace.timeline[0].echoes_us = echoes;
                return JSON.stringify(trace);
            }""", [timings, [[k, *v] for k, v in echoes.items()]])
            with (trace_dir / f"receiver-{page_index}.json").open("x", encoding="utf-8") as out:
                out.write(trace)
        if canvas and (paint := result.get("rtc", {}).get("canvas")):
            # A short catch-up tick after a blocked page can report hundreds
            # of fps. Weight by actual elapsed time, including every pause.
            result["panel_play_fps"] = result["play_fps"]
            result["play_fps"] = round(paint["draws"] * 1000 / paint["elapsed_ms"], 2)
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
        if delay:
            delay.close()
        page.close()


def rate_step_summary(folder):
    # The sender trace closes on /stop. Examine only the first peer, even
    # when a recovery test subsequently opens another lease.
    with (folder / "sender-0.csv").open(encoding="ascii", newline="") as src:
        rows = [(int(r["submit_us"]), int(r["target_bps"])) for r in csv.DictReader(src)]
    if not rows or rows[0][1] != 45_000_000:
        raise RuntimeError("missing Game120 baseline")
    reduced = [(t, bps) for t, bps in rows if bps < rows[0][1]]
    if len(reduced) < 2 or reduced[0][1] != 22_500_000 or reduced[0][0] < 6_000_000:
        raise RuntimeError("expected one severe feedback step at 6 s")
    first, last = reduced[0][0], reduced[-1][0]
    if last - first < 1_000_000:
        raise RuntimeError("insufficient time at reduced bitrate")
    return dict(first_us=first, first_bps=reduced[0][1], submitted=len(reduced),
                submitted_fps=round((len(reduced)-1)*1e6/(last-first), 3))


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("host", type=Path)
    parser.add_argument("--chrome", required=True, type=Path)
    parser.add_argument("--seconds", type=int, default=30)
    parser.add_argument("--fps", type=int, choices=(60, 120), help="isolate a single game rate")
    parser.add_argument("--route", choices=("WebRTC",), help=argparse.SUPPRESS)
    parser.add_argument("--rtc-playout", choices=("baseline", "immediate"),
                        help="WebRTC only: measure all callbacks, with or without the RTP hint")
    mode = parser.add_mutually_exclusive_group(required=True)
    mode.add_argument("--gpu", type=Path, help="60 frames of 1080p raw I420, offscreen")
    mode.add_argument("--vdd", action="store_true", help="offscreen composition chain through VDD encoder and packet queue")
    mode.add_argument("--iddcx", action="store_true", help="live Sunrise display only, covers it with a local pattern")
    mode.add_argument("--window", type=Path, help="same input, show and capture our own popup")
    mode.add_argument("--replay", type=Path, help="Annex B transport sanity check only")
    mode.add_argument("--rtc-render", choices=("video", "pair", "swap"),
                      help="synthetic WebRTC replay only, with optional side-by-side canvas")
    parser.add_argument("--render-height", type=int, choices=(360, 1080),
                        help="numbered synthetic replay height, default 1080")
    parser.add_argument("--ffmpeg", type=Path)
    parser.add_argument("--reconnect", type=int, nargs="?", const=1, choices=range(1, 6),
                        help="repeat a short VDD test 1..5 times on the same host")
    parser.add_argument("--split", action="store_true", help="--iddcx only. Wait for a separate local device worker")
    parser.add_argument("--trace-dir", type=Path, help="new local folder for sender and receiver timings (VDD WebRTC only)")
    parser.add_argument("--software-decode", action="store_true",
                        help="disable accelerated video decode only in the isolated VDD test browser")
    parser.add_argument("--collect-dawn-info-eagerly", action="store_true",
                        help="request Dawn capability collection at startup in the isolated Chromium browser")
    parser.add_argument("--no-delay-for-dx12-vulkan-info-collection", action="store_true",
                        help="request the separate Windows graphics capability query at browser startup")
    parser.add_argument("--browser-lead-ms", type=int, default=0,
                        help="diagnostic pause after browser launch, before the first VDD stream (0..10000)")
    parser.add_argument("--game", action="store_true", help="--iddcx --split only. Require the game worker and a dedicated display")
    parser.add_argument("--interrupt-rtc", nargs="?", const="close", choices=("close", "silent"),
                        help="interrupt the VDD peer or its producer and require automatic WebRTC recovery")
    parser.add_argument("--backlog", choices=("observe", "recover"),
                        help="hold local synthetic video for 3260 ms before a six-second observation")
    impairment = parser.add_mutually_exclusive_group()
    impairment.add_argument("--backlog-burst", action="store_true",
                        help="use a 3700 ms hold and release up to 25 packets per arrival")
    impairment.add_argument("--backlog-trickle", action="store_true",
                        help="during a 3700 ms backlog, deliver one old picture every 160 ms")
    parser.add_argument("--loopback-v6", action="store_true",
                        help="bind signaling and WebRTC to IPv6 loopback only")
    parser.add_argument("--rate-step", action="store_true",
                        help="inject one severe loss report at 6 s in a traced local VDD stream")
    parser.add_argument("--clock-step", choices=("step", "paint", "decode"),
                        help="simulate a time step in the offscreen fixture, optionally delaying the page or decoder input")
    parser.add_argument("--routed-mtu", action="store_true",
                        help="use normal routed RTP packet sizes in a local game test")
    args = parser.parse_args()
    if args.clock_step and not (args.vdd and args.trace_dir and args.fps == 120
                                and args.rtc_playout == "immediate" and 8 <= args.seconds <= 30
                                and not (args.backlog or args.interrupt_rtc or args.rate_step or args.reconnect)):
        parser.error("--clock-step requires an isolated traced --vdd 120 fps immediate test of 8..30 seconds")
    if args.routed_mtu and not args.game:
        parser.error("--routed-mtu requires --game")
    if args.rate_step and (not args.trace_dir or args.fps != 120 or args.seconds < 12 or args.backlog):
        parser.error("--rate-step needs --trace-dir, --fps 120, at least 12 s and no backlog")
    if args.loopback_v6 and args.backlog:
        parser.error("the synthetic backlog proxy is IPv4-only")
    if args.backlog_burst and not args.backlog:
        parser.error("--backlog-burst requires --backlog")
    if args.backlog_trickle and not args.backlog:
        parser.error("--backlog-trickle requires --backlog")
    if args.backlog and (not (args.vdd or args.iddcx and args.split) or args.game
                         or not args.trace_dir or args.seconds != 6 or args.interrupt_rtc):
        parser.error("--backlog needs a traced --vdd or --iddcx --split synthetic test, "
                     "--seconds 6 and no other interruption")
    if args.split and not args.iddcx:
        parser.error("--split requires --iddcx")
    if args.game and not (args.iddcx and args.split and args.rtc_playout and args.fps):
        parser.error("--game requires --iddcx --split, --rtc-playout and --fps")
    if args.reconnect and not ((args.vdd or args.iddcx) and args.rtc_playout and args.fps):
        parser.error("--reconnect requires --vdd or --iddcx, --rtc-playout and --fps")
    if args.interrupt_rtc and not ((args.vdd or args.iddcx) and args.rtc_playout and args.fps):
        parser.error("--interrupt-rtc requires --vdd or --iddcx, --rtc-playout and --fps")
    if args.trace_dir and not ((args.vdd or args.iddcx) and args.rtc_playout and args.fps):
        parser.error("--trace-dir requires --vdd or --iddcx, --rtc-playout and --fps")
    if args.software_decode and not args.trace_dir:
        parser.error("--software-decode requires --trace-dir")
    if args.browser_lead_ms and (not args.trace_dir or not 0 < args.browser_lead_ms <= 10000):
        parser.error("--browser-lead-ms requires --trace-dir and a delay of 0..10000 ms")
    limit = 2100 if args.game else 420 if args.vdd or args.iddcx else 60
    if not 6 <= args.seconds <= limit:
        parser.error(f"expected 6..{limit} seconds for this source")
    if args.replay and args.fps == 120:
        parser.error("replay sanity test uses the 60 fps profile")
    if args.render_height and not args.rtc_render:
        parser.error("--render-height requires --rtc-render")
    if args.rtc_render:
        if not args.ffmpeg or not args.fps or args.seconds > 30 or args.rtc_playout == "baseline":
            parser.error("--rtc-render requires --ffmpeg, --fps, 6..30 seconds and immediate playout")
        args.rtc_playout = "immediate"
    env = {k: v for k, v in os.environ.items() if not k.upper().startswith("SUNRISE_")}
    if args.routed_mtu:
        env["SUNRISE_BENCH_ROUTED_MTU"] = "1"
    if args.trace_dir:
        args.trace_dir.mkdir(parents=True, exist_ok=False)
        env["SUNRISE_BENCH_TRACE"] = str(args.trace_dir.resolve())
        if args.rate_step:
            env["SUNRISE_BENCH_RATE_STEP"] = "1"
        if args.clock_step:
            env["SUNRISE_BENCH_CLOCK_STEP"] = "1"
    command = [str(args.host.resolve(strict=True))]
    if args.loopback_v6:
        command.append("--loopback-v6")
    if args.rtc_playout == "immediate":
        command.append("--rtc-immediate")
    browser_path = str(args.chrome.resolve(strict=True))
    with tempfile.TemporaryDirectory(dir="target") as tmp:
        fixture = None
        if args.backlog:
            fixture = (Path(tmp) / "rtc-backlog.exe").resolve()
            subprocess.run(["rustc", "--edition=2024", "-O", Path(__file__).with_name("rtc-backlog.rs"),
                            "-o", fixture], check=True)
            fixture = [fixture] + (["--burst"] if args.backlog_burst else [])
            if args.backlog_trickle:
                fixture.append("--trickle")
        if args.rtc_render:
            from rtc_render import generate
            fixture = (Path(tmp) / "numbered.h264").resolve()
            args.ffmpeg = args.ffmpeg.resolve(strict=True)
            generate(args.ffmpeg, fixture, args.fps, args.render_height or 1080)
            env["SUNRISE_H264_PATH"] = str(fixture)
            command.append("--bench-replay")
            source = "replay"
        elif args.vdd or args.iddcx:
            source = "bench-vdd" if args.vdd else "bench-iddcx"
            if args.game:
                source = "bench-iddcx-game"
            command.append("--" + source + ("-split" if args.split and not args.game else ""))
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
            link = host_link(host, counts, 40 if args.split else 20)
            if link[0].startswith("http://[::1]:") != args.loopback_v6:
                raise RuntimeError("unexpected signaling address family")
            with sync_playwright() as pw:
                flags = ["--allow-loopback-in-peer-connection",
                         "--disable-features=WebRtcHideLocalIpsWithMdns"]
                if args.software_decode:
                    flags.append("--disable-accelerated-video-decode")
                if args.collect_dawn_info_eagerly:
                    flags.append("--collect-dawn-info-eagerly")
                if args.no_delay_for_dx12_vulkan_info_collection:
                    flags.append("--no-delay-for-dx12-vulkan-info-collection")
                launch = time.perf_counter()
                browser = pw.chromium.launch(executable_path=browser_path, args=flags)
                try:
                    if args.browser_lead_ms:
                        time.sleep(args.browser_lead_ms / 1000)
                    launch_to_ready_ms = round((time.perf_counter() - launch) * 1000, 1)
                    for fps in ([60] if args.replay else [60, 120]):
                        if args.fps and fps != args.fps:
                            continue
                        try:
                            report = trial(browser, link, source, fps, args.seconds,
                                           args.rtc_playout, args.rtc_render, args.ffmpeg,
                                           interrupt=args.interrupt_rtc, trace_dir=args.trace_dir,
                                           backlog=args.backlog, fixture=fixture, clock_step=args.clock_step)
                            if args.rate_step and "failure" not in report:
                                report["rate_step"] = rate_step_summary(args.trace_dir)
                            if args.reconnect and "failure" not in report:
                                for index in range(args.reconnect):
                                    try:
                                        again = trial(browser, link, source, fps, 6, args.rtc_playout,
                                                      interrupt=args.interrupt_rtc, trace_dir=args.trace_dir,
                                                      page_index=index+1, backlog=args.backlog, fixture=fixture)
                                    except Exception as exc:
                                        again = {"failure": type(exc).__name__}
                                    if index == 0:
                                        report["reconnect"] = again
                                    else:
                                        report.setdefault("further_reconnects", []).append(again)
                                    if "failure" in again:
                                        report["failure"] = "reconnect failed"
                                        break
                            if args.rtc_render:
                                sampled = report["rtc"]["render"]
                                if sampled["height"] != (args.render_height or 1080):
                                    report["failure"] = "unexpected synthetic replay dimensions"
                        except Exception as exc:
                            # No Playwright stack traces containing private URLs or key values.
                            reason = str(exc) if type(exc) in (RuntimeError, ValueError) else type(exc).__name__
                            report = dict(source=source, fps=fps, route="WebRTC", failure=reason)
                        if args.window:
                            try:
                                report["wgc"] = counts.get(timeout=3)
                            except queue.Empty:
                                report.setdefault("failure", "no WGC session summary")
                        if args.trace_dir:
                            report["accelerated_decode_disabled"] = args.software_decode
                        if args.rate_step:
                            report["simulated_loss_report_ms"] = 6000
                        if args.routed_mtu:
                            report["routed_mtu"] = True
                        if args.collect_dawn_info_eagerly:
                            report["eager_dawn_requested"] = True
                        if args.no_delay_for_dx12_vulkan_info_collection:
                            report["eager_dx12_requested"] = True
                        if args.backlog_trickle:
                            report["backlog_trickle_ms"] = 160
                        if args.trace_dir:
                            report["browser_lead_ms"] = args.browser_lead_ms
                            report["browser_launch_to_ready_ms"] = launch_to_ready_ms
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
