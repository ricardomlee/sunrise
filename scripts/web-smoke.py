"""Local-only browser smoke test. Requires Python 3.10+, Playwright, Chrome, FFmpeg.

Run from the repository root after building the host with embedded assets.
Does not capture a desktop, access Tailscale, or print the private URL.
"""
import argparse
import os
import subprocess
import threading
from pathlib import Path
from urllib.request import build_opener, ProxyHandler, Request
from urllib.error import HTTPError

from playwright.sync_api import sync_playwright

ORIGIN = "http://127.0.0.1:18091"
OUT = Path("target/web-smoke")


def check_status(path, want, token, origin=ORIGIN, body=b""):
    headers = {"Origin": origin, "Content-Type": "text/plain"}
    if token:
        headers["Authorization"] = f"Bearer {token}"
    try:
        with build_opener(ProxyHandler({})).open(
                Request(ORIGIN + path, data=body, headers=headers), timeout=5) as res:
            actual = res.status
    except HTTPError as err:
        actual = err.code
    assert actual == want, (path, actual, want)


def test_viewer(browser, link):
    key = link.split("#")[1]
    for path in ["/offer", "/frames", "/stop"]:
        check_status(path, 401, "")
        check_status(path, 403, key, "https://untrusted.invalid")
        check_status(path, 401, "0" * 48)
    check_status("/offer", 422, key, body=b"invalid")
    errors = []
    page = browser.new_page(viewport={"width": 1280, "height": 800})
    page.on("pageerror", lambda error: errors.append(error))
    page.goto(ORIGIN)
    page.locator("#connect").wait_for()
    page.screenshot(path=str(OUT / "landing.png"))
    page.locator("#key").fill("a" * 48)
    page.locator("#key").press("Enter")
    page.locator("#hint", has_text="失效").wait_for()
    page.goto(link)
    page.wait_for_selector("body[data-state=live]", timeout=20000)
    assert page.url == ORIGIN + "/"
    assert page.locator("#source").inner_text() == "测试视频"
    assert "640 × 360" in page.locator("#metrics").inner_text()
    check_status("/frames", 409, key)
    check_status("/stop", 204, key, body=b"wrong-session")
    check_status("/frames", 409, key)
    page.screenshot(path=str(OUT / "view.png"))
    source = "#canvas" if page.locator("#canvas").is_visible() else "#video"
    sample = """node => {
        const c = document.createElement('canvas');
        c.width = 80; c.height = 45;
        const ctx = c.getContext('2d');
        ctx.drawImage(node,0,0,80,45);
        return Array.from(ctx.getImageData(0,0,80,45).data);
    }"""
    a = page.locator(source).evaluate(sample)
    page.wait_for_timeout(1340)
    b = page.locator(source).evaluate(sample)
    assert len(set(b)) > 40 and sum(x != y for x, y in zip(a, b)) > 500
    page.get_by_role("button", name="全屏").click()
    page.locator("#stage:fullscreen").wait_for()
    page.evaluate("document.exitFullscreen()")
    page.set_viewport_size({"width": 375, "height": 720})
    assert page.evaluate("document.body.scrollWidth <= 375")
    page.screenshot(path=str(OUT / "small.png"))
    print("Playback", page.locator("#metrics").inner_text())
    with page.expect_response(lambda r: r.url.endswith("/stop") and r.status == 204):
        page.locator("#stop").click()
    page.wait_for_selector("body[data-state=idle]")
    page.locator("#connect").click()
    page.wait_for_selector("body[data-state=live]", timeout=20000)
    # Hold back the old /stop while immediately reconnecting. The next
    # session must not overtake the previous one, even if HTTP aborts early.
    page.evaluate("""() => {
        const send = window.fetch.bind(window);
        window.events = [];
        window.fetch = async (request, ...args) => {
            if (!request.url) return send(request, ...args);
            const path = new URL(request.url).pathname;
            if (path === '/stop') {
                await new Promise(r => setTimeout(r, 650));
            }
            window.events.push(path);
            return send(request, ...args);
        };
        document.querySelector('#stop').click();
        document.querySelector('#connect').click();
    }""")
    page.wait_for_selector("body[data-state=live]", timeout=20000)
    events = page.evaluate("window.events")
    assert events[0] == "/stop" and len(events) > 1, events
    with page.expect_response(lambda r: r.url.endswith("/stop") and r.status == 204):
        page.locator("#stop").click()
    page.close()
    assert not errors, errors
    print("PASS auth, origin, single viewer, stale stop, changing pixels, fullscreen, immediate reconnect")


def test_late_reply(browser, link):
    # Hold the successful response until the user stops, while its id is
    # still unknown to Rust. The newly created lease must be released first.
    page = browser.new_page()
    errors = []
    page.on("pageerror", lambda error: errors.append(error))
    page.add_init_script("""{
        const send = window.fetch.bind(window);
        window.events = [];
        window.fetch = async (request, ...args) => {
            if (!request.url) return send(request, ...args);
            const path = new URL(request.url).pathname;
            const response = await send(request, ...args);
            window.events.push([path, response.status]);
            if (!window.release && response.headers.has('x-sunrise-session')) {
                await new Promise(r => {
                    window.release = r;
                    document.documentElement.dataset.held = '';
                });
            }
            return response;
        };
    }""")
    page.goto(link)
    page.locator("html[data-held]").wait_for(state="attached", timeout=6000)
    page.evaluate("""() => {
        document.querySelector('#stop').click();
        document.querySelector('#connect').click();
        window.release();
    }""")
    page.wait_for_selector("body[data-state=live]", timeout=20000)
    events = page.evaluate("window.events")
    assert ["/stop", 204] in events and all(v != 409 for _, v in events), events
    with page.expect_response(lambda r: r.url.endswith("/stop") and r.status == 204):
        page.locator("#stop").click()
    page.close()
    assert not errors, errors
    print("PASS reconnect before the old session id arrives")


def test_session_errors(browser, link):
    # Stub only the authenticated signaling replies. No Windows API on CI.
    page = browser.new_page()
    errors = []
    page.on("pageerror", lambda error: errors.append(error))
    page.route("**/offer", lambda r: r.fulfill(status=423))
    page.route("**/frames", lambda r: r.fulfill(status=423))
    page.goto(link)
    page.locator("#hint", has_text="Windows 会话已断开").wait_for(timeout=6000)
    assert page.locator("#key").is_hidden()
    page.unroute("**/offer")
    page.unroute("**/frames")
    page.route("**/offer", lambda r: r.fulfill(status=503))
    page.route("**/stop", lambda r: r.fulfill(status=204))
    for code, message in [(2, "首帧"), (3, "停止输出"), (4, "H.264"), (5, "超时"),
                          (6, "过慢"), (1, "释放"), (7, "Windows 会话已断开")]:
        terminal = bytes(4) + bytes([code]) + bytes(11)
        page.route("**/frames", lambda r: r.fulfill(
            status=200, headers={"x-sunrise-session": "mock"},
            content_type="application/octet-stream", body=terminal), times=1)
        page.locator("#connect").click()
        page.locator("#hint", has_text=message).wait_for(timeout=6000)
        assert page.locator("#key").is_hidden()
    page.close()
    assert not errors, errors
    print("PASS disconnected session, terminal codes and in-memory reconnect")


def test_recovery(browser, link):
    """Exercise a real, local WebRTC peer then interrupt its media."""
    key = link.split("#")[1]
    for kind in ("closed", "silent"):
        page = browser.new_page()
        errors, sessions = [], []
        page.on("pageerror", lambda error: errors.append(error))
        page.add_init_script("""window.RTCPeerConnection = class extends window.RTCPeerConnection {
            constructor(...args) { super(...args); window.testPeer = this; }
        }""")

        def record(response):
            if response.status == 200 and response.url.endswith(("/offer", "/frames")):
                sessions.append(response.headers["x-sunrise-session"])

        page.on("response", record)
        page.goto(link)
        page.locator("#metrics", has_text="WebRTC").wait_for(timeout=12000)
        page.wait_for_timeout(1200)
        if kind == "closed":
            page.evaluate("window.testPeer.close()")
        else:
            # Stop only this synthetic session on the local host. The browser
            # gets no close notification and must notice the missing frames.
            check_status("/stop", 204, key, body=sessions[-1].encode())
        page.locator("#metrics", has_text="WebCodecs").wait_for(timeout=14000)
        assert page.locator("#canvas").is_visible()
        assert len(sessions) == 2 and sessions[0] != sessions[1]
        check_status("/stop", 204, key, body=sessions[-1].encode())
        page.locator("#hint", has_text="正在重试").wait_for(timeout=5000)
        if kind == "closed":
            page.locator("#stop").click()
            page.wait_for_timeout(3200)
            assert len(sessions) == 2 and page.locator("#app").get_attribute("data-state") == "idle"
        else:
            page.locator("body[data-state=live]").wait_for(timeout=9000)
            assert len(sessions) == 3 and page.locator("#canvas").is_visible()
            with page.expect_response(lambda r: r.url.endswith("/stop") and r.status == 204):
                page.locator("#stop").click()
        page.close()
        assert not errors, errors
    print("PASS live RTC close, silent stall, WebCodecs retry and stop during recovery")


def test_web_only(browser, link):
    page = browser.new_page()
    paths, sessions, errors = [], [], []
    page.on("pageerror", lambda error: errors.append(error))

    def record(response):
        if response.url.endswith(("/offer", "/frames")):
            paths.append(response.url.rsplit("/", 1)[-1])
            if response.status == 200:
                sessions.append(response.headers["x-sunrise-session"])

    page.on("response", record)
    page.goto(ORIGIN)
    page.locator("#web-only").check()
    page.locator("#key").fill(link)
    page.locator("#connect").click()
    page.locator("#metrics", has_text="WebCodecs").wait_for(timeout=8000)
    # Disrupt the HTTP stream three times. Two automatic retries are allowed.
    for _ in range(3):
        check_status("/stop", 204, link.split("#")[1], body=sessions[-1].encode())
        if len(sessions) < 3:
            page.locator("#hint", has_text="正在重试").wait_for(timeout=5000)
            page.wait_for_selector("body[data-state=live]", timeout=10000)
    page.wait_for_selector("body[data-state=idle]", timeout=5000)
    page.wait_for_timeout(3200)
    assert paths == ["frames"] * 3, paths
    assert page.locator("#web-only").is_checked()
    assert not errors, errors
    page.close()
    print("PASS manual WebCodecs mode and bounded retry budget")


def main():
    parser = argparse.ArgumentParser()
    parser.add_argument("host", type=Path)
    parser.add_argument("--chrome")
    parser.add_argument("--recovery", action="store_true",
                        help="Also test WebRTC interruptions on an isolated loopback network")
    args = parser.parse_args()
    OUT.mkdir(parents=True, exist_ok=True)
    test = OUT / "test.h264"
    subprocess.run(["ffmpeg", "-loglevel", "error", "-y", "-f", "lavfi", "-i",
                    "testsrc2=size=640x360:rate=30", "-t", "4", "-pix_fmt", "yuv420p",
                    "-c:v", "libx264", "-preset", "ultrafast", "-tune", "zerolatency",
                    "-profile:v", "baseline", "-x264-params",
                    "keyint=30:min-keyint=30:scenecut=0:repeat-headers=1:aud=1",
                    "-f", "h264", str(test)], check=True)
    env = dict(os.environ, SUNRISE_VIDEO_SOURCE="file", SUNRISE_H264_PATH=str(test))
    host = subprocess.Popen([str(args.host.resolve())], stdout=subprocess.PIPE, env=env,
                            encoding="utf-8", errors="replace")
    try:
        link = next((line.strip() for line in host.stdout if line.startswith(ORIGIN + "/#")), None)
        assert link, "local host failed to start"
        threading.Thread(target=lambda: list(host.stdout), daemon=True).start()
        with sync_playwright() as pw:
            # These flags apply only to the isolated local test browser.
            flags = ["--allow-loopback-in-peer-connection",
                     "--disable-features=WebRtcHideLocalIpsWithMdns"] if args.recovery else []
            browser = pw.chromium.launch(executable_path=args.chrome, args=flags)
            test_viewer(browser, link)
            test_late_reply(browser, link)
            test_session_errors(browser, link)
            test_web_only(browser, link)
            if args.recovery:
                test_recovery(browser, link)
            browser.close()
    finally:
        host.terminate()
        host.wait(timeout=8)


if __name__ == "__main__":
    main()
