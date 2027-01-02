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
    check_status("/frames", 404, key)
    for path in ["/offer", "/stop"]:
        check_status(path, 401, "")
        check_status(path, 403, key, "https://untrusted.invalid")
        check_status(path, 401, "0" * 48)
    check_status("/offer", 422, key, body=b"invalid")
    errors = []
    page = browser.new_page(viewport={"width": 1280, "height": 800})
    page.on("pageerror", lambda error: errors.append(error))
    page.goto(ORIGIN)
    page.locator("#connect").wait_for()
    assert not page.locator("#web-only, #mode-choice, #canvas").count()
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
    check_status("/offer", 409, key, body=b"invalid")
    check_status("/stop", 204, key, body=b"wrong-session")
    check_status("/offer", 409, key, body=b"invalid")
    page.screenshot(path=str(OUT / "view.png"))
    source = "#video"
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


def test_desktop_quality(browser, link):
    """Test the real viewer's display negotiation without desktop access."""
    for width, height, dpr, expected in [
            (1280, 720, 1, "1280x720"), (1280, 800, 1.25, "1600x1000"),
            (1280, 720, 1.5, "1920x1080"), (2560, 1600, 1, "2560x1600"), (1920,1080,2,"3840x2160")]:
        page = browser.new_page(viewport={"width": 900, "height": 615},
                                screen={"width": width, "height": height},
                                device_scale_factor=dpr)
        page.set_default_timeout(6000)
        errors = []
        page.on("pageerror", lambda e: errors.append(str(e)))

        def desktop(route):
            reply = route.fetch()
            route.fulfill(response=reply, body=reply.text().replace(
                'id="app"', 'id="app" data-vdd data-desktop', 1))

        page.route(ORIGIN + "/", desktop)
        page.route("**/offer", lambda route: route.fulfill(status=423))
        page.goto(ORIGIN)
        page.locator("#connect").wait_for()
        page.locator("#settings").click()
        assert page.locator("#quality").input_value() == "detail60"
        assert page.locator("#resolution").input_value() == "auto"
        assert page.locator("#net-cap").input_value() == "0"
        assert page.locator("#pref-balanced").is_checked()
        assert expected.replace("x", " × ") in page.locator("#resolution-auto").inner_text()
        assert page.locator("#rtc-fast").is_checked()
        if dpr == 1.5:
            page.locator("#panel").screenshot(path=str(OUT / "desktop-settings.png"))
            assert page.locator("#details").is_hidden() and page.locator("#tab-manage").is_hidden()
            page.locator("#tab-settings").press("ArrowRight")
            assert page.locator("#tab-info").get_attribute("aria-selected") == "true"
            assert page.locator("#screen-size").is_visible() and page.locator("#quality").is_hidden()
            page.locator("#tab-info").press("ArrowRight")
            assert page.locator("#tab-settings").get_attribute("aria-selected") == "true"
        page.locator("#dismiss").click()
        page.locator("#key").fill(link)

        def negotiate(profile, size, cap="0", preference="balanced", hz=None):
            with page.expect_request("**/offer") as sent:
                page.locator("#connect").click()
            headers = sent.value.headers
            assert headers["x-sunrise-quality"] == profile
            assert headers.get("x-sunrise-resolution") == size
            assert headers["x-sunrise-hz"] in ("60","75","90","120","144","165")
            if hz:
                assert headers["x-sunrise-hz"] == hz
            assert headers["x-sunrise-limit"] == cap
            assert headers["x-sunrise-preference"] == preference
            page.locator("#hint", has_text="Windows 会话已断开").wait_for()

        negotiate("detail60", expected)
        if dpr == 1.5:
            page.locator("#settings").click()
            page.locator("#resolution").select_option("1280x720")
            page.locator("#net-cap").select_option("12")
            page.locator("#pref-stable").check()
            assert "缓慢提速" in page.locator("#pref-hint").inner_text()
            assert "12 Mbps" in page.locator("#profile-info").inner_text()
            page.locator("#dismiss").click()
            negotiate("detail60", "1280x720", "12", "stable")
            page.reload()
            page.locator("#key").fill(link)
            page.locator("#settings").click()
            assert page.locator("#net-cap").input_value() == "12"
            assert page.locator("#pref-stable").is_checked()
            page.locator("#pref-quality").check()
            assert "恢复画面细节" in page.locator("#pref-hint").inner_text()
            page.locator("#pref-balanced").check()
            page.locator("#net-cap").select_option("0")
            page.locator("#capture-path").select_option("game")
            page.locator("#stream-fps").select_option("120")
            page.locator("#refresh").select_option("60")
            page.locator("#resolution").select_option("2560x1600")
            assert page.locator("#resolution-row").is_visible()
            page.locator("#dismiss").click()
            negotiate("game120", "2560x1600", hz="60")
            page.locator("#settings").click()
            page.locator("#refresh").select_option("144")
            page.locator("#stream-fps").select_option("60")
            assert "WGC" in page.locator("#profile-info").inner_text()
            assert page.locator("#resolution option").count() == 17
            assert page.locator("#refresh option").count() == 7
            page.locator("#dismiss").click()
            negotiate("game60", "2560x1600", hz="144")
            assert page.evaluate("!localStorage.length")
        assert not errors, errors
        page.close()
    print("PASS desktop defaults, physical screen fit, manual size, video cap and direct profile")


def test_session_errors(browser, link):
    # Stub only the authenticated signaling replies. No Windows API on CI.
    page = browser.new_page()
    errors = []
    page.on("pageerror", lambda error: errors.append(error))
    attempts = []
    page.on("request", lambda r: attempts.append(r.url.rsplit("/", 1)[-1])
            if r.url.endswith(("/offer", "/frames")) else None)
    page.goto(ORIGIN)
    page.locator("#key").fill(link)
    for status, message in [(423, "Windows 会话已断开"), (424, "Parsec 虚拟屏已不可用"),
                            (503, "无法绑定 UDP 端口"), (422, "拒绝了视频协商")]:
        page.route("**/offer", lambda route: route.fulfill(status=status), times=1)
        page.locator("#connect").click()
        page.locator("#hint", has_text=message).wait_for(timeout=6000)
        assert page.locator("#key").is_hidden()
    assert attempts == ["offer"] * 4, attempts
    page.close()
    assert not errors, errors
    print("PASS terminal session and negotiation errors without a second transport")


def test_display_labels(browser, link):
    # Leave the real WebRTC answer and session lease intact.
    # Only simulate Windows' source metadata, changing it on reconnect.
    page = browser.new_page()
    page.add_init_script("""{
        const send = window.fetch.bind(window);
        window.fetch = async (request, ...args) => {
            const r = await send(request, ...args);
            if (!r.ok || !request.url?.endsWith('/offer')) return r;
            const headers = new Headers(r.headers);
            headers.set('x-sunrise-source', window.testSource);
            return new Response(r.body, {status: r.status, headers});
        };
    }""")
    page.goto(ORIGIN)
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


def check_performance(page):
    """Use real WebRTC RTP timestamps for playback and probe measurements."""
    assert page.locator("#telemetry").is_hidden()
    page.locator("#performance").click()
    page.locator("#perf-transport", has_text="WebRTC").wait_for(timeout=4000)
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
    page.locator("#perf-buffer", has_text="ms").wait_for(timeout=4000)
    page.locator("#perf-submit", has_text="ms").wait_for(timeout=4500)
    assert page.locator("#perf-ice").is_visible()
    assert page.locator("#control").is_hidden()
    assert page.locator("#sound").is_hidden()
    page.screenshot(path=str(OUT / "performance-WebRTC.png"))
    print("PASS WebRTC frame-matched probe, interval counters and read-only diagnostics")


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
            constructor(...args) { super(...args); window.testPeer = this;
                window.peers = (window.peers || 0) + 1; }
        }""")

        def record(response):
            if response.status == 200 and response.url.endswith("/offer"):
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
            check_performance(page)
            assert page.evaluate("""() => {
                const receiver = window.testPeer.getReceivers()[0];
                return !('jitterBufferTarget' in receiver) || receiver.jitterBufferTarget === 0;
            }""")
            page.evaluate("window.testPeer.close()")
        else:
            # Stop only this synthetic session on the local host. The browser
            # gets no close notification and must notice the missing frames.
            check_status("/stop", 204, key, body=sessions[-1].encode())
        def recovered(n):
            page.wait_for_function("""n => window.peers === n && testPeer.connectionState === 'connected' &&
                document.body.dataset.state === 'live' && document.querySelector('#metrics').textContent.includes('WebRTC')
            """, arg=n, timeout=14000)
            assert len(set(sessions)) == n and len(sessions) == n
            assert stops == ["1"] * (n - 1), stops
            assert profiles == (["game120"] if kind == "closed" else ["host"]) * n, profiles
            assert page.locator("#attempts").inner_text() == str(n - 1)
        recovered(2)
        if kind == "closed":
            # A second loss can still be recovered. A third must not spin.
            page.evaluate("testPeer.close()")
            recovered(3)
            page.evaluate("testPeer.close()")
            page.locator("#hint", has_text="连接已关闭").wait_for(timeout=6000)
            page.wait_for_timeout(950)
            assert len(sessions) == 3
        else:
            # Stop while the previous lease is still being returned.
            page.evaluate("""() => {
                const send = window.fetch.bind(window);
                window.fetch = async (req,...args) => {
                    if (req.url?.endsWith('/stop')) await new Promise(r=>setTimeout(r,900));
                    return send(req,...args);
                };
                testPeer.close();
            }""")
            page.locator("body[data-state=starting]").wait_for(timeout=6000)
            page.locator("#stop").click()
            page.wait_for_timeout(1600)
            assert len(sessions) == 2 and page.locator("#app").get_attribute("data-state") == "idle"
        page.close()
        assert not errors, errors
    print("PASS RTC-only close, silent stall, bounded retries and stop during recovery")


def test_policy(browser, link):
    """A custom client may try capabilities the viewer doesn't expose."""
    page = browser.new_page()
    page.goto(ORIGIN)
    results = page.evaluate("""async token => {
        const auth = {Authorization:'Bearer '+token};
        const peer = new RTCPeerConnection();
        peer.addTransceiver('video', {direction:'recvonly'});
        const offer = await peer.createOffer();
        await peer.setLocalDescription(offer);
        const bad = await fetch('/offer',{method:'POST',headers:{...auth,'x-sunrise-quality':'bogus'},body:offer.sdp});
        const video = await fetch('/offer',{method:'POST',headers:auth,body:offer.sdp});
        const id = video.headers.get('x-sunrise-session');
        await peer.setRemoteDescription({type:'answer',sdp:await video.text()});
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
        peer.close();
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
        if response.status == 200 and response.url.endswith("/offer"):
            sessions.append(response.headers["x-sunrise-session"])

    page.on("response", record)
    page.goto(ORIGIN)
    page.locator("#key").fill(link)
    page.locator("#connect").click()
    page.locator("body[data-state=live]").wait_for(timeout=8000)
    page.locator("#settings").click()
    page.locator("#tab-info").click()
    page.locator("#rate", has_text="Mbps").wait_for(timeout=6000)
    assert float(page.locator("#rate").inner_text().split()[0]) > 0
    assert page.locator("#rtt").inner_text().endswith("ms")
    assert page.locator("#quality").is_hidden()
    page.locator("#tab-settings").click()
    assert page.locator("#quality").is_disabled()
    assert not page.locator("#control").is_visible()
    assert not page.locator("#sound").is_visible()
    page.locator("#recover").uncheck()
    page.locator("#dismiss").click()
    check_performance(page)
    page.locator("#full").click()
    page.locator("#stage:fullscreen").wait_for()
    assert page.locator("#telemetry").is_visible()
    page.locator("#full-performance").click()
    assert page.locator("#telemetry").is_hidden()
    page.locator("#exit-full").click()
    page.locator("#stage:fullscreen").wait_for(state="detached")
    assert page.locator("#performance").get_attribute("aria-pressed") == "false"
    check_status("/stop", 204, link.split("#")[1], body=sessions[0].encode())
    page.locator("body[data-state=idle]").wait_for(timeout=8000)
    page.wait_for_timeout(1500)
    assert len(sessions) == 1 and not errors, errors
    page.locator("#change").click()
    assert page.locator("#key").is_visible() and not page.locator("#key").input_value()
    page.close()
    print("PASS authenticated telemetry, read-only UI, recovery opt-out and changing a link")


def test_desktop_inputs(page, events, wire):
    """Drive the real WASM viewer with a synthetic controller, lock API and host."""
    page.evaluate("""() => {
        window.pads = [];
        window.unlocks = 0;
        Object.defineProperty(navigator, 'getGamepads', {value: () => {
            if (window.blockPad) throw new DOMException("blocked", "SecurityError");
            return window.pads;
        }});
        Object.defineProperty(navigator, 'keyboard', {value: {
            lock: () => window.deny ? Promise.reject(new Error("denied")) :
                window.defer ? new Promise(resolve => window.finishLock = resolve) : Promise.resolve(),
            unlock: () => ++window.unlocks
        }});
    }""")
    page.locator("#control").click()
    page.locator("#keys").click(timeout=4000)
    assert page.locator("#xpad").is_hidden() and page.locator("#key-capture").is_hidden()
    page.locator("#pad-status", has_text="尚未检测到").wait_for(timeout=2000)
    page.locator("#keys-panel").dispatch_event("wheel", {"deltaY": 120, "bubbles": True})
    for w, h in [(320, 568), (667, 375), (844, 390), (1080, 760)]:
        page.set_viewport_size({"width": w, "height": h})
        assert page.locator("#keys-panel").evaluate("""p => {
            const panel = p.getBoundingClientRect(), stage = document.getElementById('stage').getBoundingClientRect();
            return panel.left >= 0 && panel.right <= innerWidth && panel.bottom <= stage.bottom &&
                p.scrollWidth <= p.clientWidth && p.scrollHeight <= p.clientHeight;
        }"""), (w, h)
    page.evaluate("window.pads=[{index:0,mapping:'',connected:true,buttons:[{pressed:true}],axes:[]}]")
    page.locator("#pad-status", has_text="非标准手柄").wait_for(timeout=2000)
    assert not any(e.startswith("pad ") for e in events)
    page.evaluate("window.pads[0]={index:0,mapping:'standard',connected:true,buttons:[{value:0}],axes:[]}")
    page.locator("#pad-status", has_text="已识别").wait_for(timeout=2000)
    page.evaluate("window.pads[0].buttons=[{pressed:true}]")
    page.locator("#pad-status", has_text="已接入").wait_for(timeout=2000)
    page.evaluate("window.blockPad=true")
    page.locator("#pad-status", has_text="拒绝").wait_for(timeout=2000)
    page.wait_for_timeout(50)
    reports = [e for e in events if e.startswith("pad ")]
    assert reports[0] == "pad 4096 0 0 0 0 0 0" and reports[-1] == "pad 0 0 0 0 0 0 0", reports
    page.evaluate("window.blockPad=false; window.pads=[]")
    page.locator("#key-switch").click()
    assert page.evaluate("document.activeElement.id") == "stage"
    page.keyboard.down("a")
    page.keyboard.down("Meta")
    page.keyboard.up("a")
    page.keyboard.up("Meta")
    page.keyboard.down("w")
    page.locator("#keys").focus()
    page.keyboard.up("w")
    page.locator("#keys").click()
    page.locator("#key-esc").click()
    page.wait_for_timeout(80)
    assert [e for e in events if e.startswith("key ")] == [
        "key AltLeft 1", "key Tab 1", "key Tab 0", "key AltLeft 0",
        "key KeyA 1", "key KeyA 0", "key KeyW 1", "key KeyW 0",
        "key Escape 1", "key Escape 0"], events
    assert not any(e.startswith(("button ", "wheel ")) for e in events)
    back = page.locator("#return-app")
    assert back.is_hidden()
    before = len(events)
    wire.send("input tray")
    page.locator("#notice", has_text="拦截右键").wait_for(timeout=2000)
    assert page.locator("#stage.controlling").count() and events[before:] == []
    wire.send("input elevated return")
    page.locator("#notice", has_text="管理员权限").wait_for(timeout=2000)
    back.click(timeout=2000)
    assert back.is_hidden() and not page.locator("#stage.controlling").count()
    wire.send("return ok")
    page.locator("#notice", has_text="确认画面").wait_for(timeout=2000)
    assert events.count("input return") == 1 and events.count("input on") == 1, events
    assert not page.locator("#stage.controlling").count()
    page.locator("#control").click()
    page.locator("#keys").wait_for(timeout=2000)
    wire.send("input elevated return")
    back.click(timeout=2000)
    wire.send("return unavailable")
    page.locator("#notice", has_text="未能切回").wait_for(timeout=2000)
    assert events.count("input return") == 2 and events.count("input on") == 2, events
    assert back.is_hidden() and not page.locator("#stage.controlling").count()
    wire.send("input elevated menu")
    page.locator("#notice", has_text="菜单").wait_for(timeout=2000)
    assert back.is_hidden() and not page.locator("#stage.controlling").count()
    page.locator("#control").click()
    page.locator("#stage.controlling").wait_for(timeout=2000)
    wire.send("input protected menu")
    page.locator("#notice", has_text="主机键盘").wait_for(timeout=2000)
    assert back.is_hidden() and not page.locator("#stage.controlling").count()
    print("PASS tray warning keeps control, protected menu releases it without a focus offer")
    page.locator("#control").click()
    page.locator("#keys").wait_for(timeout=2000)
    wire.send("input elevated")
    page.locator("#notice", has_text="管理员权限").wait_for(timeout=2000)
    assert back.is_hidden()
    assert page.locator("#keys").is_hidden() and page.locator("#pad-toggle").is_hidden()
    page.locator("#full").click()
    page.locator("#stage:fullscreen").wait_for()
    page.locator("#full-control").click()
    page.locator("#keys").click()
    page.evaluate("window.deny=true")
    page.locator("#key-capture").click()
    page.locator("#notice", has_text="未允许").wait_for(timeout=2000)
    page.evaluate("window.deny=false")
    page.locator("#key-capture").click()
    page.locator("#notice", has_text="已捕获").wait_for(timeout=2000)
    page.keyboard.press("Escape")
    page.keyboard.press("Shift+Escape")
    page.locator("#stage.controlling").wait_for(state="detached", timeout=2000)
    assert page.evaluate("window.unlocks") == 1
    page.wait_for_timeout(100)
    assert events.count("key Escape 1") == events.count("key Escape 0") == 2, events
    assert events[-1] == "input off", events
    page.locator("#full-control").click()
    page.locator("#keys").click()
    page.evaluate("window.defer=true")
    page.locator("#key-capture").click()
    page.evaluate("window.dispatchEvent(new Event('blur')); window.finishLock()")
    page.wait_for_timeout(100)
    assert not page.locator("#stage.controlling").count() and page.evaluate("window.unlocks") >= 2
    assert events[-1] == "input pause"
    page.locator("#resume-control").click()
    page.locator("#stage.controlling").wait_for(timeout=2000)
    assert page.locator("#full-control").inner_text() == "释放控制"
    page.locator("#full-control").click()
    page.locator("#exit-full").click()
    page.locator("#settings").wait_for()
    assert page.locator("#admin-access").is_hidden()
    wire.send("ready desktop-admin-xbox 1")
    page.locator("#settings").click()
    page.locator("#tab-manage").click()
    code = page.locator("#admin-code")
    code.fill("not-a-grant")
    page.locator("#admin-enable").click()
    assert not code.input_value() and not any(e.startswith("input admin ") for e in events)
    code.fill("a" * 32)
    page.locator("#admin-enable").click()
    page.locator("#admin-error", has_text="未授权").wait_for(timeout=2000)
    assert not code.input_value() and not page.locator("#stage.controlling").count()
    code.fill("b" * 32)
    page.locator("#admin-enable").click()
    page.locator("#control", has_text="释放管理员控制").wait_for(timeout=2000)
    assert not code.input_value() and page.locator("#stage.controlling").count()
    assert page.locator("#full-control").inner_text() == "释放管理员控制"
    wire.send("input tray")
    page.locator("#notice", has_text="拦截右键").wait_for(timeout=2000)
    assert page.locator("#control").inner_text() == "释放管理员控制"
    granted = len(events)
    page.evaluate("window.dispatchEvent(new Event('blur'))")
    page.locator("#resume-control").wait_for(timeout=2000)
    page.wait_for_timeout(100)
    assert events[-1] == "input pause" and not page.locator("#stage.controlling").count()
    page.keyboard.press("KeyZ")
    page.locator("#stage").click(position={"x": 300, "y": 200})
    page.locator("#stage.controlling").wait_for(timeout=2000)
    assert events[granted:] == ["input pause", "input resume"], events[granted:]
    assert page.locator("#control").inner_text() == "释放管理员控制"
    page.locator("#full").click()
    page.locator("#stage:fullscreen").wait_for()
    page.locator("#stage > #panel").wait_for(state="attached")
    page.locator("#stage.controlling").wait_for(timeout=2000)
    page.locator("#full-settings").click()
    page.locator("#stage.paused").wait_for(timeout=2000)
    page.locator("#tab-manage").click()
    code.fill("1234")
    page.locator("#tab-info").click()
    assert not code.input_value() and page.locator("#stage.paused").count()
    page.locator("#dismiss").click()
    page.locator("#stage.controlling").wait_for(timeout=2000)
    assert not code.input_value() and page.locator("#stage.controlling").count()
    page.locator("#exit-full").click()
    page.locator("#app > #panel").wait_for(state="attached", timeout=2000)
    page.locator("#stage.controlling").wait_for(timeout=2000)
    assert page.locator("#control").inner_text() == "释放管理员控制"
    assert "input off" not in events[granted:] and events.count("input admin " + "b" * 32) == 1
    assert not code.input_value() and page.locator("#admin-access").is_hidden()
    # Reopen the panel in the same JS task, before the resume reply can arrive.
    before = len(events)
    page.evaluate("""() => {
        document.querySelector('#settings').click();
        document.querySelector('#dismiss').click();
        document.querySelector('#settings').click();
    }""")
    page.wait_for_timeout(100)
    assert events[before:] == ["input pause", "input resume", "input pause"], events[before:]
    assert page.locator("#stage.paused").count() and page.locator("#panel").is_visible()
    page.locator("#dismiss").click()
    page.locator("#stage.controlling").wait_for(timeout=2000)
    assert page.locator("#control").inner_text() == "释放管理员控制"
    page.locator("#settings").click()
    page.evaluate("window.dispatchEvent(new Event('blur'))")
    page.locator("#dismiss").click()
    page.locator("#resume-control").wait_for(timeout=2000)
    assert not page.locator("#stage.controlling").count()
    page.locator("#resume-control").click()
    page.locator("#stage.controlling").wait_for(timeout=2000)
    page.keyboard.press("Escape")
    page.locator("#resume-control").wait_for(timeout=2000)
    wire.send("input expired")
    page.locator("#control", has_text="启用控制").wait_for(timeout=2000)
    assert page.locator("#resume-control").is_hidden()
    wire.send("ready desktop-password-xbox 1")
    page.locator("#settings").click()
    page.locator("#tab-manage").click()
    page.locator("#admin-label", has_text="口令").wait_for(timeout=2000)
    assert code.get_attribute("type") == "password"
    assert code.get_attribute("autocomplete") == "off"
    before = len(events)
    code.fill("short")
    code.press("Enter")
    assert not code.input_value() and not any(e.startswith("input admin ") for e in events[before:])
    for cause, hint in [("mismatch", "口令不匹配"), ("protected", "窗口受保护"),
                        ("protected menu", "主机键盘"),
                        ("device", "输入设备"), ("unavailable", "输入服务"),
                        ("busy", "没有释放"), ("retry 1", "倒计时")]:
        code.fill("fixture-" + cause)
        code.press("Enter")
        page.locator("#admin-error", has_text=hint).wait_for(timeout=2000)
        assert not code.input_value() and not page.locator("#stage.controlling").count()
        if cause == "retry 1":
            assert page.locator("#admin-enable").is_disabled()
            page.wait_for_function("() => !document.querySelector('#admin-enable').disabled", timeout=3000)
    page.locator("#panel").screenshot(path=str(OUT / "desktop-management.png"))
    print("PASS distinct grant errors, cooldown and retry in the open management tab")
    code.fill("demo!6")
    code.press("Enter")
    page.locator("#control", has_text="释放管理员控制").wait_for(timeout=2000)
    assert not code.input_value() and events[before:].count("input admin demo!6") == 1
    wire.send("input protected menu")
    page.locator("#notice", has_text="主机键盘").wait_for(timeout=2000)
    assert not page.locator("#stage.controlling").count() and page.locator("#panel").is_hidden()
    page.locator("#control", has_text="启用控制").wait_for(timeout=2000)
    print("PASS password mode, invalid short entry, Enter, one grant and cleared field")
    wire.send("input memory ready")
    page.locator("#settings").click()
    page.locator("#tab-manage").click()
    remember = page.locator("#admin-remember")
    remember.wait_for(timeout=2000)
    assert not remember.is_checked()
    before = len(events)
    remember.check()
    code.fill("demo!6")
    code.press("Enter")
    page.locator("#control", has_text="释放管理员控制").wait_for(timeout=2000)
    page.locator("#control").click()
    page.locator("#control", has_text="启用管理员控制").wait_for(timeout=2000)
    page.locator("#control").click()
    page.locator("#control", has_text="释放管理员控制").wait_for(timeout=2000)
    page.locator("#settings").click()
    page.locator("#tab-manage").click()
    assert code.is_hidden() and not code.input_value()
    page.locator("#admin-forget").click()
    page.locator("#admin-error", has_text="已取消").wait_for(timeout=2000)
    assert events[before:].count("input remember demo!6") == 1
    assert events[before:].count("input trusted") == 1
    assert events[-2:] == ["input off", "input forget"], events[before:]
    assert not remember.is_checked() and not page.locator("#stage.controlling").count()
    page.locator("#dismiss").click()
    page.locator("#control", has_text="启用控制").wait_for(timeout=2000)
    wire.send("input memory trusted")
    page.locator("#control", has_text="启用管理员控制").wait_for(timeout=2000)
    page.locator("#control").click()
    page.locator("#admin-error", has_text="已失效").wait_for(timeout=2000)
    assert not code.input_value() and not page.locator("#stage.controlling").count()
    page.locator("#dismiss").click()
    print("PASS opt-in browser approval, repeat access, cancellation and stale approval")
    wire.send("budget 22500000")
    page.locator("#settings").click()
    page.locator("#pixel-fit").check()
    assert page.locator("#apply").is_hidden()
    page.locator("#tab-info").click()
    page.locator("#budget", has_text="22.5 Mbps").wait_for(timeout=2000)
    page.locator("#scale", has_text="100.0%").wait_for(timeout=2000)
    page.locator("#panel").screenshot(path=str(OUT / "desktop-info.png"))
    page.locator("#dismiss").click()
    picture = page.locator("#video").bounding_box()
    assert picture["width"] == 640 and picture["height"] == 360, picture
    page.locator("#control").click()
    page.locator("#stage.controlling").wait_for()
    offset = len(events)
    # The black margin must not map to a click on the edge of the desktop.
    page.mouse.click(picture["x"] - 20, picture["y"] + 90)
    page.mouse.click(picture["x"] + 160, picture["y"] + 90)
    page.wait_for_timeout(120)
    clicks = events[offset:]
    assert clicks.count("button 0 1") == clicks.count("button 0 0") == 1, clicks
    assert "move 16384 16384" in clicks, clicks
    page.locator("#control").click()
    page.set_viewport_size({"width": 400, "height": 550})
    assert page.locator("#video").bounding_box()["width"] <= 400
    print("PASS native pixels, fit on small displays, letterbox exclusion and bitrate budget")
    assert page.evaluate("!localStorage.length && !sessionStorage.length")
    print("PASS desktop pause, consumed return click, fullscreen, settings, blur, expiry and one admin grant")
    page.locator("#stop").click()


def test_devices(browser, link, managed=False, xbox=False, desktop=False):
    """A browser-only device double. No OS input injection or speaker capture."""
    context = browser.new_context(has_touch=True, viewport={"width": 1080, "height": 760})
    page = context.new_page()
    errors, events, profiles = [], [], []
    wires = []
    page.on("pageerror", lambda e: errors.append(str(e)))

    def socket(route):
        wires.append(route)
        grant = None
        remembered = False
        def receive(msg):
            nonlocal grant, remembered
            if " Bearer " in msg:
                route.send("ready desktop-xbox 1" if desktop else "ready xbox game" if xbox else
                           "ready 1 0" if managed else "ready 1 1")
            elif msg.startswith("ping "):
                route.send("stats " + msg.split()[1] + " 16000")
            elif msg == "meter":
                route.send("meter direct wgc 60.0 48.0 12500 4700 9100 1300 1")
            else:
                events.append(msg)
                if msg == "input on":
                    grant = msg
                    route.send("input on")
                if msg == "input off":
                    grant = None
                if msg == "input resume":
                    route.send(grant or "input expired")
                if msg == "input remember demo!6":
                    remembered, grant = True, "input admin"
                    route.send("input memory trusted")
                    route.send(grant)
                if msg == "input trusted":
                    grant = "input admin" if remembered else None
                    route.send(grant or "input untrusted")
                if msg == "input forget":
                    assert not grant
                    remembered = False
                    route.send("input memory forgotten")
                if msg.startswith("input admin "):
                    grant = "input admin" if msg in ("input admin " + "b" * 32, "input admin demo!6") else None
                    if msg.startswith("input admin fixture-"):
                        route.send("input " + msg.split("fixture-", 1)[1])
                    else:
                        route.send(grant or "input refused")
                if msg == "audio on":
                    route.send("audio on")
                    route.send(bytes([0,64,0,192]) * (480 if xbox else 960))

        route.on_message(receive)

    page.route_web_socket("**/companion", socket)
    page.add_init_script("""{
        // Pair the doubles' probe replies with actual decoded RTC timestamps.
        const rvfc = HTMLVideoElement.prototype.requestVideoFrameCallback;
        const send = WebSocket.prototype.send;
        WebSocket.prototype.send = function(message) {
            if (message.startsWith("probe ")) {
                window.frameProbe = [this, message];
                return;
            }
            return send.call(this, message);
        };
        HTMLVideoElement.prototype.requestVideoFrameCallback = function(callback) {
            return rvfc.call(this, (time, meta) => {
                if (window.frameProbe && meta.rtpTimestamp !== undefined) {
                    const [socket, message] = window.frameProbe;
                    window.frameProbe = null;
                    const data = message + " " + meta.rtpTimestamp + " 120 100 300 200";
                    queueMicrotask(() => socket.dispatchEvent(new MessageEvent("message", {data})));
                }
                callback(time, meta);
            });
        };
        const fetch = window.fetch.bind(window);
        window.fetch = async (req, ...args) => {
            let response = await fetch(req, ...args);
            if (req.url && req.url.endsWith('/offer') && response.status === 200) {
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
            if r.url.endswith("/offer") else None)
    page.goto(ORIGIN)
    page.evaluate("value => { window.testManaged = value; }", managed)
    page.locator("#key").fill(link)
    page.locator("#connect").click()
    page.locator("#control").wait_for(timeout=8000)
    assert not events
    if desktop:
        test_desktop_inputs(page, events, wires[-1])
        assert not errors, errors
        context.close()
        print("PASS desktop shortcuts, lock denial, late lock, elevated window and gamepad status")
        return
    if xbox:
        page.evaluate("""() => {
            window.pads = [];
            Object.defineProperty(navigator,'getGamepads',{value:()=>window.pads});
        }""")
        page.locator("#sound").click()
        page.wait_for_function("window.pcm !== undefined", timeout=4000)
        assert page.evaluate("window.pcm") == [48000, 480, 0.5, -0.5]
        page.set_viewport_size({"width": 844, "height": 390})
        page.locator("#control").click()
        page.locator("#xpad").wait_for(timeout=4000)
        assert page.locator("#lock").is_hidden()
        page.screenshot(path=str(OUT / "gamepad.png"))
        page.locator("#gp-0").click()
        page.locator("#pad-toggle").click()
        page.locator("#xpad").wait_for(state="hidden")
        page.evaluate("""() => {
            const buttons = Array.from({length:17},(_,i)=>({value:i===7?0.5:i===1||i===16?1:0}));
            window.pads=[null,{index:1,mapping:'standard',connected:true,buttons,axes:[-1,-1,0.5,0]}];
        }""")
        page.wait_for_timeout(170)
        page.evaluate("window.pads=[]")
        page.wait_for_timeout(90)
        reports = [s for s in events if s.startswith("pad ")]
        assert "pad 4096 0 0 0 0 0 0" in reports, reports
        assert reports.count("pad 8192 0 128 -32768 32767 16384 0") >= 2, reports
        assert reports[-1]=="pad 0 0 0 0 0 0 0", reports
        page.keyboard.press("Escape")
        page.locator("#stage.controlling").wait_for(state="detached")
        page.locator("#stop").click()
        page.wait_for_timeout(200)
        assert "input off" in events and not errors, (events, errors)
        context.close()
        print("PASS Xbox touch pad, external analog input, disconnect, release and 10 ms game audio")
        return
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
            assert len(offers) == 1 and page.locator("#video").is_visible()
            with page.expect_response(lambda r: r.url.endswith("/stop") and r.status == 204):
                page.locator("#stop").click()
            assert canvas.is_hidden() and not errors
            page.close()
            print("PASS trial", mode)
    finally:
        host.terminate()
        host.wait(timeout=8)


def test_trial_diagnostics(browser, host_path, env):
    """Real local RTC, an interrupted peer and a rejected offer. No desktop."""
    origin = "http://127.0.0.1:18092"
    cmd = [str(host_path), "--trial"]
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
            page.wait_for_function("""() => document.querySelector('#attempts').textContent === '1'
                && document.body.dataset.state === 'live'""")
            assert len(ids) == 2 and not frames
            res = page.request.post(origin + "/frames", headers={
                "Origin": origin, "Authorization": "Bearer " + link.split("#")[1]})
            assert res.status == 404
            with page.expect_response(lambda r: r.url.endswith("/stop") and r.status == 204):
                page.locator("#stop").click()
            # Pass an invalid offer to the actual host. Keep the real headers.
            page.route("**/offer", lambda route: route.continue_(post_data="invalid"))
            page.locator("#connect").click()
            page.locator("#hint", has_text="拒绝了视频协商").wait_for()
            assert not frames
            page.close()
            assert not errors
        finally:
            host.terminate()
            host.wait(timeout=8)
        report, = (Path(work) / "target/sunrise-trials").glob("*.jsonl")
        raw = report.read_text(encoding="utf-8")
        assert ids and not any(v in raw for v in [*ids, link.split("#")[1], "127.0.0.1", "Bearer", "v=0"])
        rows = [json.loads(line) for line in raw.splitlines()]
        assert rows[0]["rtc_only"] is True
        assert {"requested", "rtc_connected", "offer_rejected"} <= {r["event"] for r in rows}
        # A peer close may reach the media task before the viewer's /stop.
        assert any(r.get("stream") == 1 and r["event"] in ("stopped", "ended", "error") for r in rows)
        assert any(r.get("renderer") == "canvas" for r in rows)
        assert any(r.get("reason") == "connection_closed" for r in rows)
        assert all(r.get("transport", "webrtc") == "webrtc" for r in rows)
        assert sum(r["event"] == "refresh_requested" for r in rows) == 2
        assert any(r.get("rtp_packets_sent", 0) > 0 for r in rows)
        rx = [r["rx"] for r in rows if r.get("rx") and r.get("stream") == 1]
        assert len(rx) >= 3 and rx[-1]["decoded"] > rx[0]["decoded"] > 0
        assert set(rx[0]) == {"packets", "lost", "frames", "decoded", "dropped", "keyframes", "pli", "nack"}
        assert all(x not in raw for x in ["画面", "有颜色", "ssrc", "candidate"])
        print("PASS same-peer playback recovery, local picture check and bounded receiver counters")
        samples = [r for r in rows if r.get("backend") == "file"]
        assert any((r.get("submitted_fps") or 0) > 0 for r in samples)
        assert all(r["encoded_fps"] is None and r["fresh_fps"] is None for r in samples)
        print("PASS durable trial report, renderer and rejected offer")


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
            page.locator("#hint", has_text="自动恢复已关闭").wait_for()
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
            test_desktop_quality(browser, link)
            test_late_reply(browser, link)
            test_session_errors(browser, link)
            test_display_labels(browser, link)
            test_companion(browser, link)
            if args.devices:
                test_devices(browser, link)
                test_devices(browser, link, managed=True)
                test_devices(browser, link, xbox=True)
                test_devices(browser, link, desktop=True)
            if args.recovery:
                test_recovery(browser, link)
                test_trial(browser, args.host.resolve(), env)
                test_trial_diagnostics(browser, args.host.resolve(), env)
                test_trial_black(browser, args.host.resolve(), env)
            browser.close()
    finally:
        host.terminate()
        host.wait(timeout=8)


if __name__ == "__main__":
    main()
