"""Local-only browser smoke test. Requires Python 3.10+, Playwright, Chrome, FFmpeg.

Run from the repository root after building the host with embedded assets.
Does not capture a desktop, access Tailscale, or print the private URL.
"""
import argparse
import json
import os
import subprocess
import tempfile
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
    # Decode the embedded artwork under the viewer's content security policy.
    page.locator(".brand").evaluate("image => image.decode()")
    page.evaluate("""async () => {
        const cover = getComputedStyle(document.querySelector('#cover')).backgroundImage;
        const icons = Array.from(document.querySelectorAll('link[rel=icon]'), link => link.href);
        if (!cover.includes('/connect.webp') || !icons.length) throw Error('Missing artwork');
        for (const url of [...icons, '/connect.webp']) {
            const image = new Image();
            image.src = url;
            await image.decode();
        }
    }""")
    page.screenshot(path=str(OUT / "landing.png"))
    page.locator("#key").fill("a" * 48)
    page.locator("#key").press("Enter")
    page.locator("#hint", has_text="失效").wait_for()
    page.goto(link)
    page.wait_for_selector("body[data-state=live]", timeout=20000)
    assert page.locator("#cover").is_hidden()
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
    page.route("**/offer", lambda r: r.fulfill(status=424))
    page.route("**/frames", lambda r: r.fulfill(status=424))
    page.locator("#connect").click()
    page.locator("#hint", has_text="Parsec 虚拟屏已不可用").wait_for(timeout=6000)
    page.locator("#web-only").check()
    page.locator("#connect").click()
    page.locator("#hint", has_text="Parsec 虚拟屏已不可用").wait_for(timeout=6000)
    assert page.locator("#key").is_hidden()
    page.locator("#web-only").uncheck()
    page.unroute("**/offer")
    page.unroute("**/frames")
    page.route("**/offer", lambda r: r.fulfill(status=503))
    page.route("**/stop", lambda r: r.fulfill(status=204))
    for code, message in [(2, "首帧"), (3, "停止输出"), (4, "H.264"), (5, "超时"),
                          (6, "过慢"), (1, "释放"), (7, "Windows 会话已断开"),
                          (8, "Parsec 虚拟屏已不可用"), (9, "无法创建或维持虚拟屏")]:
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


def test_display_labels(browser, link):
    # Leave the real local H.264 response body and session lease intact.
    # Only simulate Windows' source metadata, changing it on reconnect.
    page = browser.new_page()
    page.add_init_script("""{
        const send = window.fetch.bind(window);
        window.fetch = async (request, ...args) => {
            const r = await send(request, ...args);
            if (!r.ok || !request.url?.endsWith('/frames')) return r;
            const headers = new Headers(r.headers);
            headers.set('x-sunrise-source', window.testSource);
            return new Response(r.body, {status: r.status, headers});
        };
    }""")
    page.goto(ORIGIN)
    page.locator("#web-only").check()
    page.locator("#key").fill(link)
    for source, label in [("rdp", "RDP 桌面"), ("parsec", "Parsec 虚拟屏"),
                          ("parsec-managed", "按需虚拟屏")]:
        page.evaluate("value => { window.testSource = value; }", source)
        page.locator("#connect").click()
        page.wait_for_selector("body[data-state=live]", timeout=10000)
        assert page.locator("#source").inner_text() == label
        if source == "rdp":
            page.locator("#notice", has_text="最小化").wait_for(timeout=3000)
        else:
            assert page.locator("#notice").is_hidden()
        with page.expect_response(lambda r: r.url.endswith("/stop") and r.status == 204):
            page.locator("#stop").click()
    page.close()
    print("PASS RDP warning and Parsec source label after reconnect (simulated metadata)")


def check_performance(page, transport, already_open=False):
    """Use the real loopback lease, matching WebRTC and WebCodecs frame keys."""
    if not already_open:
        assert page.locator("#telemetry").is_hidden()
        page.locator("#performance").click()
    page.locator("#perf-transport", has_text=transport).wait_for(timeout=4000)
    assert page.locator("#telemetry").evaluate("el => getComputedStyle(el).pointerEvents") == "none"
    page.locator("#perf-path", has_text="本机").wait_for(timeout=5000)
    page.locator("#perf-probe", has_text="ms").wait_for(timeout=8500)
    assert 0 < float(page.locator("#perf-probe").inner_text().split()[0]) <= 2200
    assert page.locator("#perf-encode").inner_text() == "—"
    assert page.locator("#perf-fresh").inner_text() == "—"
    for name in ["host", "play"]:
        assert float(page.locator("#perf-" + name).inner_text()) > 0
    for name in ["decode", "render", "queue", "rtt"]:
        page.locator("#perf-" + name, has_text="ms").wait_for(timeout=4000)
    unit = "帧" if transport == "WebCodecs" else "ms"
    page.locator("#perf-buffer", has_text=unit).wait_for(timeout=4000)
    if transport == "WebRTC":
        page.locator("#perf-submit", has_text="ms").wait_for(timeout=4500)
    else:
        assert not page.locator("#perf-submit").is_visible()
    assert page.locator("#perf-ice").is_visible() == (transport == "WebRTC")
    assert page.locator("#control").is_hidden()
    assert page.locator("#sound").is_hidden()
    page.screenshot(path=str(OUT / f"performance-{transport}.png"))
    print(f"PASS {transport} frame-matched probe, interval counters and read-only diagnostics")


def test_recovery(browser, link):
    """Exercise a real, local WebRTC peer then interrupt its media."""
    key = link.split("#")[1]
    for kind in ("closed", "silent"):
        page = browser.new_page()
        errors, sessions, stops, profiles = [], [], [], []
        page.on("request", lambda req: stops.append(req.headers.get("x-sunrise-reconnect"))
                if req.url.endswith("/stop") else None)
        page.on("pageerror", lambda error: errors.append(error))
        page.add_init_script("""window.RTCPeerConnection = class extends window.RTCPeerConnection {
            constructor(...args) { super(...args); window.testPeer = this; }
        }""")

        def record(response):
            if response.status == 200 and response.url.endswith(("/offer", "/frames")):
                sessions.append(response.headers["x-sunrise-session"])
                profiles.append(response.request.headers.get("x-sunrise-quality"))

        page.on("response", record)
        if kind == "closed":
            page.goto(ORIGIN)
            page.locator("#settings").click()
            page.locator("#quality").select_option("game120")
            page.locator("#dismiss").click()
            page.locator("#key").fill(link)
            page.locator("#connect").click()
        else:
            page.goto(link)
        page.locator("#metrics", has_text="WebRTC").wait_for(timeout=12000)
        page.wait_for_timeout(1200)
        if kind == "closed":
            check_performance(page, "WebRTC")
            assert page.evaluate("""() => {
                const receiver = window.testPeer.getReceivers()[0];
                return !('jitterBufferTarget' in receiver) || receiver.jitterBufferTarget === 0;
            }""")
            page.evaluate("window.testPeer.close()")
        else:
            # Stop only this synthetic session on the local host. The browser
            # gets no close notification and must notice the missing frames.
            check_status("/stop", 204, key, body=sessions[-1].encode())
        page.locator("#metrics", has_text="WebCodecs").wait_for(timeout=14000)
        assert stops == ["1"], stops
        assert page.locator("#canvas").is_visible()
        assert len(sessions) == 2 and sessions[0] != sessions[1]
        assert profiles == (["game120"] if kind == "closed" else ["host"]) * 2, profiles
        if kind == "closed":
            check_performance(page, "WebCodecs", already_open=True)
        check_status("/stop", 204, key, body=sessions[-1].encode())
        page.locator("#hint", has_text="正在重试").wait_for(timeout=5000)
        assert page.locator("#telemetry").is_hidden()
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


def test_policy(browser, link):
    """A custom client may try capabilities the viewer doesn't expose."""
    page = browser.new_page()
    page.goto(ORIGIN)
    results = page.evaluate("""async token => {
        const auth = {Authorization:'Bearer '+token};
        const bad = await fetch('/frames',{method:'POST',headers:{...auth,'x-sunrise-quality':'bogus'}});
        const video = await fetch('/frames',{method:'POST',headers:auth});
        const id = video.headers.get('x-sunrise-session');
        const take = ws => new Promise(resolve=>{
            const timer=setTimeout(()=>resolve('timeout'),4000);
            ws.onmessage=e=>{clearTimeout(timer);resolve(e.data)};
            ws.onclose=()=>{clearTimeout(timer);resolve('closed')};
        });
        const open = async hello => {
            const ws=new WebSocket('ws://'+location.host+'/companion');
            const p=take(ws);
            ws.onopen=()=>ws.send(hello);
            return [ws,await p];
        };
        const authline = id+' '+auth.Authorization;
        const [,wrong] = await open(id+' Bearer wrong');
        const [,stale] = await open('old '+auth.Authorization);
        const [socket,mode] = await open(authline);
        const [,second] = await open(authline);
        const command = async line => {const r=take(socket);socket.send(line);return await r};
        const control=await command('input on');
        const audio=await command('audio on');
        const revoked=take(socket);
        await fetch('/stop',{method:'POST',headers:auth,body:id});
        await video.body.cancel();
        return [bad.status,wrong,stale,mode,second,control,audio,await revoked];
    }""", link.split("#")[1])
    assert results == [400, "closed", "closed", "ready 0 0", "closed", "denied", "denied", "closed"], results
    page.close()
    print("PASS host-side device denial, malformed quality, stale and duplicate sockets, session revocation")


def test_companion(browser, link):
    """Exercise the actual WS policy and meter on the local read-only host."""
    page = browser.new_page()
    errors = []
    sessions = []
    page.on("pageerror", lambda e: errors.append(str(e)))

    def record(response):
        if response.status == 200 and response.url.endswith("/frames"):
            sessions.append(response.headers["x-sunrise-session"])

    page.on("response", record)
    page.goto(ORIGIN)
    page.locator("#web-only").check()
    page.locator("#key").fill(link)
    page.locator("#connect").click()
    page.locator("body[data-state=live]").wait_for(timeout=8000)
    page.locator("#settings").click()
    page.locator("#rate", has_text="Mbps").wait_for(timeout=6000)
    assert float(page.locator("#rate").inner_text().split()[0]) > 0
    assert page.locator("#rtt").inner_text().endswith("ms")
    assert page.locator("#quality").is_disabled()
    assert not page.locator("#control").is_visible()
    assert not page.locator("#sound").is_visible()
    page.locator("#recover").uncheck()
    page.locator("#dismiss").click()
    check_performance(page, "WebCodecs")
    page.locator("#full").click()
    page.locator("#stage:fullscreen").wait_for()
    assert page.locator("#telemetry").is_visible()
    page.locator("#full-performance").click()
    assert page.locator("#telemetry").is_hidden()
    page.locator("#exit-full").click()
    page.locator("#stage:fullscreen").wait_for(state="detached")
    assert page.locator("#performance").get_attribute("aria-pressed") == "false"
    check_status("/stop", 204, link.split("#")[1], body=sessions[0].encode())
    page.locator("body[data-state=idle]").wait_for(timeout=5000)
    page.wait_for_timeout(1500)
    assert len(sessions) == 1 and not errors, errors
    page.locator("#change").click()
    assert page.locator("#key").is_visible() and not page.locator("#key").input_value()
    page.close()
    print("PASS authenticated telemetry, read-only UI, recovery opt-out and changing a link")


def test_devices(browser, link, managed=False):
    """A browser-only device double. No OS input injection or speaker capture."""
    context = browser.new_context(has_touch=True, viewport={"width": 1080, "height": 760})
    page = context.new_page()
    errors, events, profiles = [], [], []
    page.on("pageerror", lambda e: errors.append(str(e)))

    def socket(route):
        def receive(msg):
            if " Bearer " in msg:
                route.send("ready 1 0" if managed else "ready 1 1")
            elif msg.startswith("ping "):
                route.send("stats " + msg.split()[1] + " 16000")
            elif msg == "meter":
                route.send("meter direct wgc 60.0 48.0 12500 4700 9100 1300 1")
            else:
                events.append(msg)
                if msg == "input on":
                    route.send("input on")
                if msg == "audio on":
                    route.send("audio on")
                    route.send(bytes([0,64,0,192]) * 960)

        route.on_message(receive)

    page.route_web_socket("**/companion", socket)
    page.add_init_script("""{
        // Two batches of real decoded frames, one game tick apart. Keep
        // drawing on the second tick even with a fixed decoder delay.
        const close = VideoFrame.prototype.close;
        const draw = CanvasRenderingContext2D.prototype.drawImage;
        const send = WebSocket.prototype.send;
        WebSocket.prototype.send = function(message) {
            if (message.startsWith("probe ")) {
                window.frameProbe = [this, message];
                return;
            }
            return send.call(this, message);
        };
        window.burst = {closed:[], painted:[]};
        VideoFrame.prototype.close = function() {
            if (window.measuring) burst.closed.push(this.timestamp);
            return close.call(this);
        };
        CanvasRenderingContext2D.prototype.drawImage = function(frame, ...args) {
            if (window.frameProbe) {
                const [socket, message] = window.frameProbe;
                window.frameProbe = null;
                const data = message + " " + frame.timestamp + " 120 100 300 200";
                queueMicrotask(() => socket.dispatchEvent(new MessageEvent("message", {data})));
            }
            if (window.measuring) burst.painted.push(frame.timestamp);
            return draw.call(this, frame, ...args);
        };
        window.VideoDecoder = class extends window.VideoDecoder {
            constructor(init) {
                let batch = [];
                super({...init, output(frame) {
                    if (!window.gameProbe || !batch) return init.output(frame);
                    batch.push(frame);
                    if (batch.length < 5) return;
                    const start = performance.now();
                    window.measuring = true;
                    try {
                        for (const [i,pending] of batch.entries()) {
                            performance.now = () => start + (i < 2 ? 0 : 1000/60);
                            init.output(pending);
                        }
                    } finally {
                        delete performance.now;
                        window.measuring = false;
                    }
                    batch = null;
                }});
            }
        };
        const fetch = window.fetch.bind(window);
        window.fetch = async (req, ...args) => {
            let response = await fetch(req, ...args);
            if (req.url && req.url.endsWith('/frames') && response.status === 200) {
                window.gameProbe = req.headers.get('x-sunrise-quality') === 'game60';
                const h = new Headers(response.headers);
                h.set('x-sunrise-source',window.testManaged ? 'parsec-managed' : 'desktop');
                response = new Response(response.body,{headers:h});
            }
            return response;
        };
        const start = AudioBufferSourceNode.prototype.start;
        AudioBufferSourceNode.prototype.start = function(...args) {
            window.pcm = [this.buffer.sampleRate,this.buffer.length,
                          this.buffer.getChannelData(0)[0],this.buffer.getChannelData(1)[0]];
            return start.apply(this,args);
        };
    }""")
    stops = []
    page.on("request", lambda r: stops.append(r.headers.get("x-sunrise-reconnect"))
            if r.url.endswith("/stop") else None)
    page.on("request", lambda r: profiles.append(r.headers.get("x-sunrise-quality"))
            if r.url.endswith("/frames") else None)
    page.goto(ORIGIN)
    page.evaluate("value => { window.testManaged = value; }", managed)
    page.locator("#web-only").check()
    page.locator("#key").fill(link)
    page.locator("#connect").click()
    page.locator("#control").wait_for(timeout=8000)
    assert not events
    if managed:
        assert page.locator("#source").inner_text() == "按需虚拟屏"
        assert page.locator("#sound").is_hidden()
        page.locator("#control").click()
        page.locator("#stage.controlling").wait_for(timeout=4000)
        page.keyboard.press("Escape")
        page.locator("#stage.controlling").wait_for(state="detached")
        page.wait_for_function("document.getElementById('control').getAttribute('aria-pressed') === 'false'")
    else:
        page.locator("#sound").click()
        page.wait_for_function("window.pcm !== undefined", timeout=4000)
        assert page.evaluate("window.pcm") == [48000, 960, 0.5, -0.5]
    page.locator("#settings").click()
    if not managed:
        page.locator("#volume").fill("42")
        assert page.locator("#gain").inner_text() == "42%"
    page.locator("#quality").select_option("smooth")
    if not managed:
        page.screenshot(path=str(OUT / "settings.png"))
    page.locator("#apply").click()
    page.locator("#control").wait_for(timeout=8000)
    assert profiles == ["host", "smooth"], profiles
    assert stops == ["1"], stops
    assert page.locator("#sound").get_attribute("aria-pressed") == "false"
    if managed:
        assert events == ["input on", "input off"], events
        assert page.locator("#source").inner_text() == "按需虚拟屏"
        assert page.locator("#control").get_attribute("aria-pressed") == "false"
        assert page.locator("#sound").is_hidden()
        events.clear()
        page.locator("#performance").click()
        page.locator("#perf-path", has_text="直连").wait_for(timeout=4000)
        assert page.locator("#perf-encode").inner_text() == "4.7 / 9.1 ms"
        assert page.locator("#perf-capture").inner_text() == "12.5 ms"
        assert page.locator("#perf-fresh").inner_text() == "48.0"
        assert not events
    page.locator("#control").click()
    page.locator("#stage.controlling").wait_for(timeout=4000)
    assert page.locator("#lock").is_hidden()
    box = page.locator("#stage").bounding_box()
    cx, cy = box["width"]/2, box["y"] + box["height"]/2
    # The stage is taller than the 16:9 picture. Click the upper bar first.
    page.mouse.click(cx, box["y"] + 1)
    page.wait_for_timeout(100)
    assert "button 0 1" not in events, events
    page.mouse.click(cx, cy)
    page.keyboard.press("Control+a")
    page.mouse.wheel(0, 120)
    page.touchscreen.tap(cx, cy)
    if managed:
        page.locator("#perf-probe-label", has_text="输入后首帧").wait_for(timeout=3000)
        page.locator("#perf-probe", has_text="ms").wait_for(timeout=3500)
        values = page.locator("#perf-probe").get_attribute("data-trace").split()
        assert list(map(float, values[2:6])) == [0.12, 0.1, 0.3, 0.2]
        for pressed in ["false", "true"]:
            page.locator("#performance").click()
            assert page.locator("#performance").get_attribute("aria-pressed") == pressed
            assert page.locator("#stage.controlling").is_visible()
            assert page.evaluate("document.activeElement === document.getElementById('stage')")
    page.wait_for_timeout(200)
    assert "move 32768 32768" in events, events
    assert events.count("button 0 1") == events.count("button 0 0") == 2, events
    for msg in ["key ControlLeft 1", "key KeyA 1", "key KeyA 0", "key ControlLeft 0", "wheel -120"]:
        assert msg in events, events
    # Touch-specific gestures also work when no physical touch device exists.
    page.evaluate("""([x,y])=>{
        const stage=document.getElementById('stage');
        const finger=(phase,id,dy)=>stage.dispatchEvent(new PointerEvent('pointer'+phase,
           {pointerId:id,isPrimary:id===11,pointerType:'touch',clientX:x,clientY:y+dy,
            buttons:phase==='up'?0:1,bubbles:true,cancelable:true}));
        finger('down',11,0);finger('move',11,16);finger('up',11,16);
        finger('down',11,0);finger('down',12,0);finger('move',12,20);
        finger('up',12,20);finger('up',11,0);
        window.hold=finger;finger('down',11,0);
    }""",[cx,cy])
    page.wait_for_timeout(620)
    page.evaluate("window.hold('up',11,0)")
    page.wait_for_timeout(150)
    assert "wheel 80" in events and "button 2 1" in events and "button 2 0" in events, events
    assert events.count("button 0 1") == events.count("button 0 0") == 3, events
    page.keyboard.press("Escape")
    page.locator("#stage.controlling").wait_for(state="detached")
    page.locator("#control").click()
    page.locator("#stage.controlling").wait_for()
    page.evaluate("window.dispatchEvent(new Event('blur'))")
    page.wait_for_timeout(100)
    assert events.count("input off") == 2, events
    assert not page.locator("#notice").is_visible()
    page.locator("#full").click()
    page.locator("#stage:fullscreen").wait_for()
    page.locator("#full-control").click()
    page.locator("#stage.controlling").wait_for(timeout=4000)
    page.locator("#full-control").click()
    page.locator("#stage.controlling").wait_for(state="detached")
    page.locator("#exit-full").click()
    page.locator("#stage:fullscreen").wait_for(state="detached")
    for w, h in [(375, 720), (667, 375), (320, 568)]:
        page.set_viewport_size({"width": w, "height": h})
        assert page.evaluate("document.body.scrollWidth <= innerWidth")
        if managed:
            assert page.locator("#telemetry").evaluate("""el => {
                const box = el.getBoundingClientRect();
                return box.bottom <= el.parentElement.getBoundingClientRect().bottom &&
                    box.right <= innerWidth && el.scrollWidth <= el.clientWidth;
            }""")
            page.screenshot(path=str(OUT / f"performance-{w}.png"))
        if not managed:
            page.screenshot(path=str(OUT / f"controls-{w}.png"))
    page.set_viewport_size({"width": 1080, "height": 760})
    page.locator("#settings").click()
    page.locator("#quality").select_option("game60")
    page.locator("#apply").click()
    page.locator("#control").wait_for(timeout=8000)
    assert profiles == ["host", "smooth", "game60"], profiles
    batch = page.evaluate("window.burst")
    assert len(batch["closed"]) == 5 and 0 < len(batch["painted"]) < 5, batch
    assert batch["painted"][:2] == batch["closed"][::2][:2], batch
    assert page.locator("#lock").is_hidden()
    page.locator("#control").click()
    page.locator("#stage.controlling").wait_for(timeout=4000)
    if managed:
        assert page.locator("#lock").is_hidden()
        page.keyboard.press("Escape")
    else:
        page.locator("#lock").click()
        page.locator("#stage.locked").wait_for(timeout=4000)
        assert page.evaluate("document.pointerLockElement === document.getElementById('stage')")
        events.clear()
        page.evaluate("""() => {
            const stage = document.getElementById('stage');
            stage.dispatchEvent(new MouseEvent('mousemove',{movementX:-31, movementY:7}));
            for (const [name, button] of [['mousedown',2],['mousedown',0],['mouseup',0],['mouseup',2]])
                stage.dispatchEvent(new MouseEvent(name,{button}));
            stage.dispatchEvent(new WheelEvent('wheel',{deltaY:-120}));
        }""")
        page.keyboard.down("w")
        page.evaluate("document.exitPointerLock()")
        page.locator("#stage.controlling").wait_for(state="detached", timeout=4000)
        page.keyboard.up("w")
        page.wait_for_timeout(150)
        assert "rel -31 7" in events and "wheel 120" in events, events
        assert [e for e in events if e.startswith("button ")] == [
            "button 2 1", "button 0 1", "button 0 0", "button 2 0"], events
        assert not any(e.startswith("move ") for e in events), events
        assert events[-2:] == ["key KeyW 1", "input off"], events
        assert page.locator("#lock").is_hidden()
        print("PASS game selection, pointer lock, signed motion, chords, wheel and forced release")
    with page.expect_response(lambda r: r.url.endswith("/stop") and r.status == 204):
        page.locator("#stop").click()
    assert stops == ["1", "1", None], stops
    context.close()
    assert not errors, errors
    if managed:
        assert "audio on" not in events
        print("PASS simulated managed display with control only, manual re-enable, mouse, touch, keys and release")
    else:
        print("PASS mock devices: PCM stereo, volume, quality request, letterbox, mouse, touch, keys, Esc and blur")


def test_trial(browser, host_path, env):
    """Run alongside the ordinary host, with synthetic frames and no input."""
    origin = "http://127.0.0.1:18092"
    host = subprocess.Popen([str(host_path), "--trial"], stdout=subprocess.PIPE, env=env,
                            encoding="utf-8", errors="replace")
    try:
        link = next((line.strip() for line in host.stdout if line.startswith(origin + "/#")), None)
        assert link, "trial host failed to start"
        threading.Thread(target=lambda: list(host.stdout), daemon=True).start()
        remaining = 900001
        for mode in ("switch", "unsupported", "slow"):
            page = browser.new_page(viewport={"width": 720, "height": 500})
            page.set_default_timeout(10000)
            errors, offers = [], []
            page.on("pageerror", lambda error: errors.append(error))
            page.on("request", lambda r: offers.append(1) if r.url.endswith("/offer") else None)
            if mode == "unsupported":
                page.add_init_script("Object.defineProperty(window,'MediaStreamTrackProcessor',{value:undefined})")
            if mode == "slow":
                page.add_init_script("""{
                    const draw = CanvasRenderingContext2D.prototype.drawImage;
                    CanvasRenderingContext2D.prototype.drawImage = function (...args) {
                        if (this.canvas.id === 'rtc-canvas' && !window.slowDraw) {
                            window.slowDraw = true;
                            const until = performance.now() + 145;
                            while (performance.now() < until) {}
                        }
                        return draw.apply(this,args);
                    };
                }""")
            page.goto(link)
            page.locator("body[data-state=live]").wait_for()
            assert page.url == origin + "/"
            assert page.locator("#trial").is_visible() and page.locator("#control").is_hidden()
            ms = int(page.locator("body").get_attribute("data-trial-ms"))
            assert 0 < ms < remaining
            remaining = ms
            assert page.locator("#quality").input_value() == "game120"
            canvas = page.locator("#rtc-canvas")
            toggle = page.locator("#rtc-fast")
            if mode == "switch":
                canvas.wait_for()
                sample = """node => {
                    const c = document.createElement('canvas');
                    c.width = 40; c.height = 24;
                    const ctx = c.getContext('2d');
                    ctx.drawImage(node, 0, 0, 40, 24);
                    return Array.from(ctx.getImageData(0,0,40,24).data);
                }"""
                before = canvas.evaluate(sample)
                page.wait_for_timeout(540)
                after = canvas.evaluate(sample)
                assert len(set(after)) > 40 and before != after
                page.locator("#performance").click()
                page.locator("#perf-transport", has_text="Canvas").wait_for()
                page.locator("#perf-play-label", has_text="绘制").wait_for()
                page.locator("#settings").click()
                toggle.uncheck()
                canvas.wait_for(state="hidden")
                page.locator("#perf-play-label", has_text="播放").wait_for()
                toggle.check()
                canvas.wait_for()
                page.locator("#dismiss").click()
                page.set_viewport_size({"width": 375, "height": 720})
                assert page.evaluate("document.body.scrollWidth <= 375")
            else:
                page.locator("#rtc-fast:not(:checked)").wait_for(state="attached")
                assert canvas.is_hidden()
                if mode == "slow":
                    assert page.evaluate("window.slowDraw")
            video = page.locator("#video")
            at = video.evaluate("v => v.currentTime")
            page.wait_for_timeout(320)
            assert video.evaluate("v => v.currentTime") > at
            assert len(offers) == 1 and page.locator("#canvas").is_hidden()
            with page.expect_response(lambda r: r.url.endswith("/stop") and r.status == 204):
                page.locator("#stop").click()
            assert canvas.is_hidden() and not errors
            page.close()
            print("PASS trial", mode)
    finally:
        host.terminate()
        host.wait(timeout=8)


def test_trial_diagnostics(browser, host_path, env, strict):
    """Real local RTC, an interrupted peer and a rejected offer. No desktop."""
    origin = "http://127.0.0.1:18092"
    cmd = [str(host_path), "--trial"] + (["--rtc-only"] if strict else [])
    with tempfile.TemporaryDirectory(dir=OUT) as work:
        env = dict(env, SUNRISE_H264_PATH=str(Path(env["SUNRISE_H264_PATH"]).resolve()))
        host = subprocess.Popen(cmd, cwd=work, env=env, stdout=subprocess.PIPE,
                                encoding="utf-8", errors="replace")
        try:
            link = next(line.strip() for line in host.stdout if line.startswith(origin + "/#"))
            threading.Thread(target=lambda: list(host.stdout), daemon=True).start()
            frames, errors, ids = [], [], []
            page = browser.new_page(viewport={"width": 720, "height": 500})
            page.set_default_timeout(12500)
            page.on("pageerror", lambda e: errors.append(e))
            page.on("request", lambda r: frames.append(1) if r.url.endswith("/frames") else None)
            page.on("response", lambda r: ids.append(r.headers["x-sunrise-session"])
                    if "x-sunrise-session" in r.headers else None)
            page.add_init_script("""window.RTCPeerConnection = class extends window.RTCPeerConnection {
                constructor(...args) { super(...args); window.testPeer = this; }
            }""")
            page.goto(link)
            page.locator("#metrics", has_text="WebRTC · Canvas").wait_for()
            page.wait_for_timeout(1900)  # leave the performance panel off
            if strict:
                # Exercise a renderer-only freeze with the actual H.264
                # receiver still decoding. Do not negotiate a new session.
                page.locator("#settings").click()
                page.locator("#rtc-fast").uncheck()
                page.locator("#dismiss").click()
                page.wait_for_function("""() => !document.querySelector('#metrics')
                    .textContent.includes('Canvas')""")
                video = page.locator("#video")
                paused = video.evaluate("v => { v.pause(); return v.currentTime; }")
                page.wait_for_function("""at => {
                    const v = document.querySelector('#video');
                    return !v.paused && v.currentTime > at + 0.15;
                }""", arg=paused, timeout=6000)
                page.wait_for_timeout(2500)
                assert len(ids) == 1 and not frames
                assert page.evaluate("testPeer.connectionState === 'connected'")
                page.locator("#performance").click()
                page.wait_for_function("""() => document.querySelector('#perf-rx').textContent
                    .split(' / ').filter(n => +n > 0).length === 3""")
                page.locator("#settings").click()
                page.locator("#refresh-frame").click()
                page.locator("#notice", has_text="有颜色").wait_for()
                assert len(ids) == 1 and not frames
            page.evaluate("window.testPeer.close()")
            if strict:
                page.locator("#hint", has_text="仅限 WebRTC").wait_for()
                assert page.locator("#mode-choice").is_hidden() and not frames
                res = page.request.post(origin + "/frames", headers={
                    "Origin": origin, "Authorization": "Bearer " + link.split("#")[1]})
                assert res.status == 403
            else:
                page.locator("#metrics", has_text="WebCodecs").wait_for()
                page.locator("#performance").click()
                page.locator("#perf-connection", has_text="连接已关闭").wait_for()
                page.wait_for_timeout(1700)
                with page.expect_response(lambda r: r.url.endswith("/stop") and r.status == 204):
                    page.locator("#stop").click()
            # Pass an invalid offer to the actual host. Keep the real headers.
            page.route("**/offer", lambda route: route.continue_(post_data="invalid"))
            page.locator("#connect").click()
            if strict:
                page.locator("#hint", has_text="拒绝了视频协商").wait_for()
                assert not frames
            else:
                page.locator("#metrics", has_text="WebCodecs").wait_for()
                assert len(frames) == 2
                with page.expect_response(lambda r: r.url.endswith("/stop") and r.status == 204):
                    page.locator("#stop").click()
            page.close()
            assert not errors
        finally:
            host.terminate()
            host.wait(timeout=8)
        report, = (Path(work) / "target/sunrise-trials").glob("*.jsonl")
        raw = report.read_text(encoding="utf-8")
        assert ids and not any(v in raw for v in [*ids, link.split("#")[1], "127.0.0.1", "Bearer", "v=0"])
        rows = [json.loads(line) for line in raw.splitlines()]
        assert rows[0]["rtc_only"] == strict
        assert {"requested", "rtc_connected", "offer_rejected"} <= {r["event"] for r in rows}
        # A peer close may reach the media task before the viewer's /stop.
        assert any(r.get("stream") == 1 and r["event"] in ("stopped", "ended", "error") for r in rows)
        assert any(r.get("renderer") == "canvas" for r in rows)
        assert any(r.get("reason") == "connection_closed" for r in rows)
        if strict:
            assert not any(r.get("transport") == "webcodecs" for r in rows)
            assert sum(r["event"] == "refresh_requested" for r in rows) == 2
            assert any(r.get("rtp_packets_sent", 0) > 0 for r in rows)
            rx = [r["rx"] for r in rows if r.get("rx")]
            assert len(rx) >= 3 and rx[-1]["decoded"] > rx[0]["decoded"] > 0
            assert set(rx[0]) == {"packets", "lost", "frames", "decoded", "dropped", "keyframes", "pli", "nack"}
            assert all(x not in raw for x in ["画面", "有颜色", "ssrc", "candidate"])
            print("PASS same-peer playback recovery, local picture check and bounded receiver counters")
        else:
            assert any(r.get("reason") == "offer_422" for r in rows)
            assert any(r.get("renderer") == "webcodecs" for r in rows)
        samples = [r for r in rows if r.get("backend") == "file"]
        assert any((r.get("submitted_fps") or 0) > 0 for r in samples)
        assert all(r["encoded_fps"] is None and r["fresh_fps"] is None for r in samples)
        print("PASS durable trial report, renderer, rejection and", "RTC-only" if strict else "fallback")


def test_trial_black(browser, host_path, env):
    """A black picture that keeps decoding must not masquerade as a lost peer."""
    origin = "http://127.0.0.1:18092"
    with tempfile.TemporaryDirectory(dir=OUT) as work:
        black = Path(work).resolve() / "black.h264"
        subprocess.run(["ffmpeg", "-loglevel", "error", "-f", "lavfi", "-i",
                        "color=black:size=640x360:rate=30", "-t", "1", "-c:v", "libx264",
                        "-preset", "ultrafast", "-tune", "zerolatency", "-profile:v", "baseline",
                        "-x264-params", "keyint=30:repeat-headers=1:aud=1", str(black)], check=True)
        host = subprocess.Popen([str(host_path), "--trial", "--rtc-only"], cwd=work,
                                env=dict(env, SUNRISE_H264_PATH=str(black)),
                                stdout=subprocess.PIPE, encoding="utf-8", errors="replace")
        try:
            link = next(line.strip() for line in host.stdout if line.startswith(origin + "/#"))
            threading.Thread(target=lambda: list(host.stdout), daemon=True).start()
            page = browser.new_page()
            page.set_default_timeout(10000)
            errors, offers = [], []
            page.on("pageerror", lambda e: errors.append(e))
            page.on("request", lambda r: offers.append(1) if r.url.endswith("/offer") else None)
            page.goto(origin)
            page.locator("#settings").click()
            page.locator("#quality").select_option("game60")
            page.locator("#recover").uncheck()
            page.locator("#dismiss").click()
            page.locator("#key").fill(link)
            page.locator("#connect").click()
            page.locator("body[data-state=live]").wait_for()
            page.locator("#settings").click()
            assert not page.locator("#rtc-fast").is_checked()
            page.locator("#refresh-frame").click()
            page.locator("#notice", has_text="接近全黑").wait_for()
            page.locator("#settings").click()
            page.locator("#rtc-fast").check()
            page.locator("#rtc-canvas").wait_for()
            page.locator("#rtc-fast").uncheck()
            page.locator("#dismiss").click()
            page.wait_for_timeout(1600)
            # With recovery disabled, a genuine stall must still terminate.
            page.locator("#video").evaluate("v => v.pause()")
            page.locator("#hint", has_text="画面停止更新").wait_for()
            assert len(offers) == 1 and not errors
            page.close()
        finally:
            host.terminate()
            host.wait(timeout=8)
        report, = (Path(work) / "target/sunrise-trials").glob("*.jsonl")
        raw = report.read_text(encoding="utf-8")
        assert raw.count('"refresh_requested"') == 1
        assert "全黑" not in raw and link.split("#")[1] not in raw
        print("PASS black frame probe, game60 renderer switch and opt-out of in-place recovery")


def main():
    parser = argparse.ArgumentParser()
    parser.add_argument("host", type=Path)
    parser.add_argument("--chrome")
    parser.add_argument("--recovery", action="store_true",
                        help="Also test WebRTC interruptions on an isolated loopback network")
    parser.add_argument("--devices", action="store_true",
                        help="Test viewer controls with simulated input and audio (Playwright 1.48+)")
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
            test_policy(browser, link)
            test_viewer(browser, link)
            test_late_reply(browser, link)
            test_session_errors(browser, link)
            test_display_labels(browser, link)
            test_web_only(browser, link)
            test_companion(browser, link)
            if args.devices:
                test_devices(browser, link)
                test_devices(browser, link, managed=True)
            if args.recovery:
                test_recovery(browser, link)
                test_trial(browser, args.host.resolve(), env)
                for strict in (True, False):
                    test_trial_diagnostics(browser, args.host.resolve(), env, strict)
                test_trial_black(browser, args.host.resolve(), env)
            browser.close()
    finally:
        host.terminate()
        host.wait(timeout=8)


if __name__ == "__main__":
    main()
