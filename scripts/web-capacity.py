"""Measure desktop WebRTC recovery over a shaped IPv6 loopback link on Windows."""
import argparse
import json
import os
import re
import subprocess
import threading
import time
from pathlib import Path

from playwright.sync_api import sync_playwright

ORIGIN = "http://[::1]:18091"
PLAN = [(80, 10), (15, 12), (80, 12), (15, 10), (80, 13)]
STATS = """async () => {
    const r = [...(await window.peer.getStats()).values()].find(
        v => v.type === "inbound-rtp" && v.kind === "video");
    const gap = window.maxDrawGap;
    window.maxDrawGap = 0;
    return {at:r.timestamp, bytes:r.bytesReceived, frames:r.framesDecoded,
            lost:r.packetsLost, drops:r.framesDropped, count:r.freezeCount,
            frozen:r.totalFreezesDuration, width:r.frameWidth, height:r.frameHeight,
            processing:r.totalProcessingDelay, decode:r.totalDecodeTime,
            rtx:r.retransmittedPacketsReceived || 0, drawGap:gap || null,
            target:parseFloat(document.getElementById('budget').textContent) || 0};
}"""


def check_switches(page):
    """A high-capacity synthetic stream should change policy on one peer."""
    page.evaluate("() => {window.firstPeer = window.peer}")
    page.locator("#settings").click()
    for pref, condition in [("quality", "v > 16"), ("stable", "v <= 12"),
                            ("balanced", "v > 12")]:
        page.locator("#pref-" + pref).check()
        page.wait_for_function("() => { const v = parseFloat(document.getElementById('budget').textContent);"
                               "return " + condition + " }")
        assert page.locator("#apply").is_hidden()
        assert page.evaluate("window.peer === firstPeer && firstPeer.connectionState === 'connected'")
        print("PASS", pref, page.locator("#budget").inner_text(), flush=True)
    page.locator("#dismiss").click()


def run(page, link, relay, cap, preference, switch):
    offers = []

    def signal(route):
        assert route.request.headers["x-sunrise-preference"] == preference
        response = route.fetch(max_redirects=0)
        sdp = response.text()
        ports = re.findall(r"(?im)^a=candidate:[^\r\n]+? ::1 (\d+) typ host", sdp)
        assert response.status == 200 and len(ports) == 1 and not offers
        offers.append(ports[0])
        print(ports[0], file=relay.stdin, flush=True)
        port = int(relay.stdout.readline())
        page_sdp = sdp.replace(f" ::1 {ports[0]} typ host", f" ::1 {port} typ host")
        route.fulfill(response=response, body=page_sdp)

    page.route(ORIGIN + "/offer", signal)
    page.add_init_script("""{
        const Peer = window.RTCPeerConnection;
        window.RTCPeerConnection = class extends Peer {
            constructor(...args) { super(...args); window.peer = this; }
        };
        // Browser freezeCount can miss a visible gap. Track only the viewer
        // canvas, keeping the previous timestamp across one-second samples.
        let previous;
        window.maxDrawGap = 0;
        const draw = CanvasRenderingContext2D.prototype.drawImage;
        CanvasRenderingContext2D.prototype.drawImage = function (...args) {
            if (this.canvas.id === "rtc-canvas") {
                const t = performance.now();
                if (previous != null) window.maxDrawGap = Math.max(window.maxDrawGap, t - previous);
                previous = t;
            }
            return draw.apply(this, args);
        };
    }""")
    if cap:
        page.add_init_script(f"localStorage.setItem('sunrise.desktop.mbps','{cap}')")
    if preference != "balanced":
        page.add_init_script(f"localStorage.setItem('sunrise.desktop.preference','{preference}')")
    page.goto(link)
    page.locator("body[data-state=live]").wait_for()
    prev = page.evaluate(STATS)
    clock = time.monotonic()
    second = 0
    if switch:
        check_switches(page)
    for rate, seconds in ([] if switch else PLAN):
        print(rate, file=relay.stdin, flush=True)
        for _ in range(seconds):
            second += 1
            page.wait_for_timeout(max(0, (clock + second - time.monotonic()) * 1000))
            cur = page.evaluate(STATS)
            assert (cur["width"], cur["height"]) == (1920, 1080)

            def delta(key):
                return cur[key] - prev[key]

            dt = delta("at") / 1000
            frames = delta("frames")
            row = dict(second=second, link=rate, target=cur["target"], preference=preference,
                       rx=round(delta("bytes") * 8 / dt / 1e6, 2),
                       fps=round(frames / dt, 1), drop=delta("drops"), rtx=delta("rtx"),
                       draw_gap_ms=round(cur["drawGap"], 1) if cur["drawGap"] else None,
                       processing_ms=round(1000 * delta("processing") / frames, 2) if frames else None,
                       decode_ms=round(1000 * delta("decode") / frames, 2) if frames else None,
                       loss=delta("lost"), freeze=delta("count"),
                       pause=round(1000 * delta("frozen")))
            print(json.dumps(row), flush=True)
            if second >= 3:
                assert 0 < cur["target"] <= (cap or 40)
            prev = cur
    assert len(offers) == 1 and page.locator("body[data-state=live]").count()
    page.locator("#stop").click()


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--host", type=Path, default=Path("target/release/sunrise-bench.exe"))
    parser.add_argument("clip", type=Path, help="60 synthetic 1920x1080 BGRA frames")
    parser.add_argument("--chrome", required=True)
    parser.add_argument("--cap", type=int, choices=(5, 8, 12, 16, 20, 24, 30, 35, 40))
    parser.add_argument("--preference", choices=("stable", "balanced", "quality"), default="balanced")
    parser.add_argument("--switch", action="store_true", help="Check live preference changes instead")
    args = parser.parse_args()
    if args.switch and (args.cap or args.preference != "balanced"):
        parser.error("--switch requires the default preference and no manual cap")
    if args.clip.stat().st_size != 1920 * 1080 * 4 * 60:
        parser.error("Expected 60 raw 1080p BGRA frames")
    env = {k: v for k, v in os.environ.items() if not k.startswith("SUNRISE_")}
    env["SUNRISE_TEST_BGRA"] = str(args.clip.resolve())
    command = [args.host.resolve(strict=True), "--bench-network"]
    host = subprocess.Popen(command, env=env, stdout=subprocess.PIPE, text=True, encoding="utf8")
    try:
        link = next((s.strip() for s in host.stdout if s.startswith(ORIGIN + "/#")), None)
        if not link:
            raise RuntimeError("Loopback test host unavailable")
        threading.Thread(target=host.stdout.read, daemon=True).start()
        with sync_playwright() as pw:
            browser = pw.chromium.launch(executable_path=args.chrome, args=["--no-proxy-server"])
            try:
                page = browser.new_page(viewport={"width": 1920, "height": 1080})
                page.set_default_timeout(10000)
                with subprocess.Popen([args.host.with_name("rtc-capacity.exe").resolve(strict=True)], stdin=subprocess.PIPE,
                                      stdout=subprocess.PIPE, text=True) as relay:
                    run(page, link, relay, args.cap, args.preference, args.switch)
            finally:
                browser.close()
    finally:
        if host.poll() is None:
            host.terminate()
        host.wait(timeout=5)


if __name__ == "__main__":
    main()
