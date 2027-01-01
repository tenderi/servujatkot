"""Headless OBS and operator smoke test. Run cargo build first."""
import base64
import json
import os
from pathlib import Path
import socket
import subprocess
import tempfile
import time
from urllib.request import Request, urlopen


def address():
    with socket.socket() as sock:
        sock.bind(("127.0.0.1", 0))
        return f"127.0.0.1:{sock.getsockname()[1]}"


def request(url, data=None, method=None):
    body = json.dumps(data).encode() if data is not None else None
    with urlopen(Request(url, body, {"Content-Type": "application/json"}, method=method),
                 timeout=25) as response:
        return response.read()


def wait(check, timeout=10):
    deadline = time.monotonic() + timeout
    while time.monotonic() < deadline:
        try:
            if check():
                return
        except OSError:
            pass
        time.sleep(0.1)
    raise AssertionError(f"Timed out waiting for {check}")


def exercise(server, driver):
    wait(lambda: request(driver + "/status") and request(server + "/control"))
    options = ["--headless", "--disable-background-networking", "--disable-dev-shm-usage"]
    if not os.getenv("SHOW_ART"):
        options.append("--host-resolver-rules=MAP * ~NOTFOUND, EXCLUDE 127.0.0.1")
    caps = {"alwaysMatch": {"goog:chromeOptions": {"args": options}, "pageLoadStrategy": "eager"}}
    session = json.loads(request(driver + "/session", {"capabilities": caps}))["value"]["sessionId"]
    endpoint = driver + "/session/" + session

    def js(script):
        return json.loads(request(endpoint + "/execute/sync", {"script": script, "args": []}))["value"]

    def visit(path):
        request(endpoint + "/url", {"url": server + path})

    def screenshot(name):
        time.sleep(1.5)
        image = json.loads(request(endpoint + "/screenshot"))["value"]
        Path(f"target/{name}.png").write_bytes(base64.b64decode(image))

    try:
        request(endpoint + "/goog/cdp/execute", {
            "cmd": "Emulation.setDeviceMetricsOverride",
            "params": {"width": 1920, "height": 1080, "deviceScaleFactor": 1, "mobile": False},
        })
        visit("/control")
        js("window.feed=document.getElementById('feed'); document.querySelector('[name=radiant]').value='Unsaved'")
        wait(lambda: js("return window.feed && window.feed !== document.getElementById('feed')"))
        assert js("return document.querySelector('[name=radiant]').value") == "Unsaved"
        js("document.querySelector('details').open=true")
        screenshot("control")
        js("""const form=document.querySelector('.corrections');
           form.elements.radiant_pick_0.value='Invalid choice';
           form.requestSubmit()""")
        wait(lambda: js("return document.querySelector('.corrections output').value.includes('Unknown hero')"))
        js("""const form=document.querySelector('.corrections');
           form.elements.radiant_pick_0.value='Axe';
           form.requestSubmit()""")
        wait(lambda: js("return document.querySelector('.corrections output').value==='Saved'"))
        assert js("return document.querySelector('[name=radiant]').value") == "Unsaved"
        js("document.querySelector('.corrections').reset(); document.querySelector('.corrections').requestSubmit()")
        wait(lambda: js("return document.querySelector('.corrections output').value==='Saved'"))
        for path, selector, name in [
            ("/dota/draft/demo", ".slot.pick.filled", "bar"),
            ("/dota/draft/full/demo", ".card.filled video", "full"),
            ("/dota/draft/full/demo?still=1", ".card.filled img", "still"),
        ]:
            visit(path)
            assert js(f"return document.querySelectorAll('{selector}').length") == 3
            screenshot(name)
        visit("/dota/draft/full?still=1")
        assert js("return !!document.querySelector('.full.idle')")
        sample = json.loads(Path("data/dota/sample_draft.json").read_text())
        request(server + "/gsi/dota", sample)
        wait(lambda: js("return document.querySelectorAll('.card.filled').length===3"))
        js("window.first=document.querySelector('.card.filled img')")
        sample["draft"]["activeteam_time_remaining"] = 15
        request(server + "/gsi/dota", sample)
        wait(lambda: js("return document.querySelector('.timer')?.innerText==='0:15'"))
        assert js("return window.first===document.querySelector('.card.filled img')")
        js("""fetch('/control/draft',{method:'POST',body:new URLSearchParams({
           radiant_pick_0:'Axe', radiant_player_0:'Substitute', dire_ban_0:'-'})})""")
        wait(lambda: js("return !!document.querySelector('[data-hero=axe]') && document.body.innerText.includes('Substitute')"))
        if os.getenv("WAIT_FOR_STALE"):
            wait(lambda: js("return !!document.querySelector('.full.idle')"), 35)
            request(server + "/gsi/dota", sample)
            wait(lambda: js("return !!document.querySelector('[data-hero=axe]')"))
        js("fetch('/control/reset',{method:'POST'})")
        wait(lambda: js("return !!document.querySelector('.full.idle')"))
        print("Control refresh, demos, live updates, corrections and reset passed")
    finally:
        request(endpoint, method="DELETE")


if __name__ == "__main__":
    with tempfile.TemporaryDirectory() as tmp:
        bind, webdriver = address(), address()
        env = dict(os.environ, SERVUJATKOT_CACHE_DIR=tmp)
        for key in ["SERVUJATKOT_TOKEN", "SERVUJATKOT_CONTROL_PASSWORD"]:
            env.pop(key, None)
        with subprocess.Popen(["target/debug/servujatkot", "serve", "--bind", bind,
                               "--no-player-stats"], env=env) as server_process:
            try:
                with subprocess.Popen(["chromedriver", "--port=" + webdriver.split(":")[1]]) as chrome:
                    try:
                        exercise("http://" + bind, "http://" + webdriver)
                    finally:
                        chrome.terminate()
            finally:
                server_process.terminate()
