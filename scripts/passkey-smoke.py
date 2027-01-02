"""Isolated IPv6 file playback with real WebAuthn ceremonies in Chromium.
Nothing is installed in the user's browser profile, DNS or trust store.
"""
import argparse
import base64
import hashlib
import http.client
import json
import os
from pathlib import Path
import ssl
import subprocess as sp
import tempfile
import threading
import time

from playwright.sync_api import sync_playwright

DOMAIN = "sunrise.test"
PORT = 18091
ORIGIN = f"https://{DOMAIN}:{PORT}"


def generate(work, name):
    key, cert = work / "server.key", work / "server.crt"
    sp.run(["openssl", "req", "-new", "-newkey", "ec", "-pkeyopt", "ec_paramgen_curve:prime256v1",
            "-nodes", "-x509", "-days", "1", "-subj", f"/CN={name}",
            "-addext", "subjectAltName=DNS:" + name, "-keyout", key, "-out", cert],
           check=True, stderr=sp.DEVNULL)
    pub = sp.check_output(["openssl", "pkey", "-in", key, "-pubout", "-outform", "DER"])
    return (cert.read_bytes() + key.read_bytes(), base64.b64encode(hashlib.sha256(pub).digest()).decode())


def raw(path, origin=ORIGIN, token="", body="{}", host=f"{DOMAIN}:{PORT}"):
    conn = http.client.HTTPSConnection("::1", PORT, timeout=5, context=ssl._create_unverified_context())
    try:
        conn.request("POST", path, body=body, headers={
            "Origin": origin, "Host": host, "Content-Type": "application/json",
            "Authorization": "Bearer " + token})
        res = conn.getresponse()
        return res.status, res.read()
    finally:
        conn.close()


def open_page(browser):
    page = browser.new_context(viewport={"width": 1130, "height": 780}).new_page()
    page.set_default_timeout(7500)
    client = page.context.new_cdp_session(page)
    client.send("WebAuthn.enable")
    client.send("WebAuthn.addVirtualAuthenticator", {"options": {
        "protocol": "ctap2", "transport": "internal", "hasResidentKey": True,
        "hasUserVerification": True, "isUserVerified": True,
        "automaticPresenceSimulation": True}})
    errors = []
    page.on("pageerror", lambda e: errors.append(str(e)))
    page.goto(ORIGIN + "/#"+ "0"*48)
    page.locator("#pair").wait_for()
    assert page.locator("#key").is_hidden() and not errors
    return page


def enter(page, invite=None, name=""):
    if invite:
        page.locator("#pair").click()
        page.locator("#device-name").fill(name)
        page.locator("#invite").fill(invite)
    with page.expect_response(lambda r: r.url.endswith("/auth") and
                              r.request.post_data_json.get("action") == "finish") as done:
        page.locator("#connect").click()
    assert done.value.status == 200
    assert page.evaluate("!localStorage.length && !sessionStorage.length && !location.hash")
    return done.value.json()["key"], done.value.request.post_data


def admin_reload(page):
    """Real HTTPS, passkey and WebRTC. Only the local input channel is a double."""
    sent = []
    granted = False
    def channel(route):
        def message(data):
            nonlocal granted
            if " Bearer " in data:
                route.send("ready desktop-password-xbox 0")
                if granted:
                    route.send("input paused admin")
            elif data.startswith("ping "):
                route.send("stats " + data.split()[1] + " 20000")
            elif data == "input admin check6":
                sent.append("grant")
                granted = True
                route.send("input admin")
            elif data == "input resume":
                sent.append("resume")
                route.send("input admin" if granted else "input expired")
            elif data == "input off":
                sent.append("release")
                granted = False
            elif data.startswith(("key ", "button ", "pad ")):
                sent.append("unexpected input")
        route.on_message(message)
    page.route_web_socket("**/companion", channel)
    page.reload()
    page.locator("body[data-state=live]").wait_for()
    page.locator("#settings").click()
    page.locator("#tab-manage").click()
    page.locator("#admin-code").fill("check6")
    page.locator("#admin-code").press("Enter")
    page.locator("#control", has_text="释放管理员控制").wait_for()
    page.reload()
    page.locator("body[data-state=live]").wait_for()
    page.locator("#resume-control", has_text="管理员").wait_for()
    assert sent == ["grant"] and not page.locator("#admin-code").input_value()
    assert not page.locator("#stage.controlling").count()
    assert page.evaluate("!localStorage.length && !sessionStorage.length && !JSON.stringify(history.state).includes('check6')")
    page.locator("#resume-control").click()
    page.locator("#stage.controlling").wait_for()
    assert sent == ["grant", "resume"]
    page.locator("#control").click()
    page.wait_for_timeout(100)
    assert sent == ["grant", "resume", "release"]
    page.reload()
    page.locator("body[data-state=live]").wait_for()
    page.locator("#control").wait_for()
    assert page.locator("#resume-control").is_hidden() and not granted
    print("PASS simulated administrator grant, reload, one local click, explicit release and no password replay")


def main(exe, chrome, reload):
    with tempfile.TemporaryDirectory(dir="target") as directory, sync_playwright() as pw:
        work = Path(directory).resolve()
        root = work / "Sunrise" / DOMAIN
        root.mkdir(parents=True)
        pem, pin = generate(work, DOMAIN)
        replacement, second_pin = generate(work, DOMAIN)
        tls = root / "tls.pem"
        tls.write_bytes(pem)
        video = work / "clip.h264"
        sp.run(["ffmpeg", "-loglevel", "error", "-f", "lavfi", "-i",
                "testsrc2=size=640x360:rate=30", "-t", "3", "-c:v", "libx264", "-pix_fmt", "yuv420p",
                "-preset", "ultrafast", "-tune", "zerolatency", "-profile:v", "baseline",
                "-x264-params", "keyint=30:repeat-headers=1:aud=1", "-f", "h264", video], check=True)
        env = dict(os.environ, LOCALAPPDATA=str(work), SUNRISE_DOMAIN=DOMAIN,
                   SUNRISE_H264_PATH=str(video), SUNRISE_VIDEO_SOURCE="file")

        def host():
            p = sp.Popen([exe, "--loopback-v6"], stdout=sp.PIPE, stderr=sp.STDOUT, env=env,
                         encoding="utf8", errors="replace")
            for line in p.stdout:
                if ("Sunrise Passkey " + ORIGIN) in line:
                    threading.Thread(target=lambda: list(p.stdout), daemon=True).start()
                    return p
                if "Error:" in line:
                    print(line.strip())
            raise RuntimeError("isolated host failed")

        def cli(*args):
            return sp.check_output([exe, args[0], DOMAIN, *args[1:]], env=env, encoding="utf8")

        p = host()
        try:
            browser = pw.chromium.launch(executable_path=chrome, args=[
                "--allow-loopback-in-peer-connection", "--disable-features=WebRtcHideLocalIpsWithMdns",
                "--no-proxy-server", "--host-resolver-rules=MAP sunrise.test [::1]",
                "--ignore-certificate-errors-spki-list=" + pin + "," + second_pin])
            assert raw("/auth", origin="https://invalid.test", body='{"action":"login"}')[0] == 403
            assert raw("/auth", host="localhost", body='{"action":"login"}')[0] == 400
            assert raw("/offer", token="a"*48)[0] == 401
            assert raw("/auth", body='{"action":"devices"}')[0] == 401
            print("PASS origin, authority, disabled legacy key and private device list")
            first = open_page(browser)
            invite = cli("--pair-device").split()[-1]
            token, proof = enter(first, invite, "笔记本")
            first.locator("body[data-state=live]").wait_for()
            assert raw("/auth", body=proof)[0] == 401
            again = json.dumps(dict(action="pair", code=invite, name="replay"))
            assert raw("/auth", body=again)[0] == 401
            assert invite not in (root/"devices.json").read_text() and token not in (root/"devices.json").read_text()
            print("PASS user-verified resident key, one-time enrollment, challenge replay and live WebRTC")
            ticket = first.evaluate("history.state.tab")
            assert len(ticket) == 48 and ticket != token
            cookies = first.context.cookies()
            assert len(cookies) == 1 and cookies[0]["name"].startswith("__Host-sunrise-")
            assert cookies[0]["secure"] and cookies[0]["httpOnly"] and cookies[0]["sameSite"] == "Strict"
            assert token not in cookies[0]["value"] and not first.evaluate("document.cookie")
            assert raw("/auth", body=json.dumps(dict(action="resume", tx=ticket)))[0] == 401
            sibling = first.context.new_page()
            sibling.goto(ORIGIN)
            sibling.locator("#pair").wait_for(timeout=3000)
            sibling.reload()
            sibling.locator("#pair").wait_for(timeout=3000)
            sibling.close()
            actions = []
            first.on("request", lambda req: actions.append(req.post_data_json.get("action"))
                     if req.url.endswith("/auth") else None)
            for _ in range(3):
                previous = first.evaluate("history.state.session")
                first.reload()
                first.locator("body[data-state=live]").wait_for()
                assert first.evaluate("history.state.session") != previous
                assert first.evaluate("history.state.tab") == ticket
                assert first.evaluate("!localStorage.length && !sessionStorage.length && !location.hash")
                assert token not in first.evaluate("JSON.stringify(history.state)")
            assert actions == ["resume"] * 3
            print("PASS three live reloads without a new passkey prompt, separate tab and cookie isolation")
            admin_reload(first)
            first.locator("#stop").click()
            first.reload()
            first.locator("#change", has_text="退出登录").wait_for()
            assert first.locator("body[data-state=idle]").count()
            assert actions == ["resume"] * 7
            print("PASS stopped stream stays stopped after reload")
            first.locator("#change").click()
            first.locator("#pair").wait_for()
            first.wait_for_timeout(200)
            assert raw("/media-idle", token=token)[0] == 401
            assert not first.context.cookies() and first.evaluate("history.state === null")
            first.reload()
            first.locator("#pair").wait_for()
            print("PASS logout invalidates session")
            p.terminate()
            p.wait(timeout=8)
            p = host()
            first.reload()
            first.locator("#pair").wait_for()
            token, proof = enter(first)
            first.locator("body[data-state=live]").wait_for()
            assert raw("/auth", body=proof)[0] == 401
            print("PASS passkey login after restart")
            if reload:
                def fingerprint():
                    with ssl._create_unverified_context().wrap_socket(
                        __import__("socket").create_connection(("::1", PORT), 5), server_hostname=DOMAIN
                    ) as s:
                        return s.getpeercert(binary_form=True)
                old = fingerprint()
                tls.write_bytes(generate(work, "wrong.test")[0])
                first.wait_for_timeout(16000)
                assert fingerprint() == old
                tls.write_bytes(replacement)
                first.wait_for_timeout(16000)
                assert fingerprint() != old
                assert first.locator("body[data-state=live]").count()
                print("PASS bad bundle rejected, hot TLS rotation preserves video")
            other = open_page(browser)
            key2, _ = enter(other, cli("--pair-device").split()[-1], "平板")
            other.locator("body[data-state=idle]").wait_for()
            assert raw("/media-idle", token=key2)[0] == 200
            other.locator("#settings").click()
            other.locator("#tab-manage").click()
            other.locator("#list-keys").click()
            other.locator("#trusted").wait_for()
            assert other.locator("#trusted option").count() == 2
            other.locator("#trusted").select_option(index=0)
            other.on("dialog", lambda d: d.accept())
            other.locator("#revoke").click()
            other.locator("#trust-info", has_text="已撤销").wait_for()
            assert raw("/media-idle", token=token)[0] == 401
            for _ in range(30):
                if raw("/media-idle", token=key2)[0] == 204:
                    break
                first.wait_for_timeout(120)
            else:
                raise AssertionError("stream did not release")
            print("PASS separate user verification revokes only selected credential and active video")
            first.reload()
            first.locator("#pair").wait_for()
            first.locator("#hint",has_text="失效").wait_for()
            assert first.evaluate("history.state === null")
            print("PASS revoked credential cannot resume a saved page")
            ident = cli("--trusted-devices").split()[0]
            cli("--revoke-device", ident)
            other.wait_for_timeout(1350)
            assert raw("/media-idle", token=key2)[0] == 401
            print("PASS local removal revokes remaining login")
            browser.close()
        finally:
            p.terminate()
            p.wait(timeout=8)


if __name__ == "__main__":
    parser = argparse.ArgumentParser()
    parser.add_argument("host", type=Path)
    parser.add_argument("--chrome")
    parser.add_argument("--reload", action="store_true")
    args = parser.parse_args()
    main(args.host.resolve(), args.chrome, args.reload)
