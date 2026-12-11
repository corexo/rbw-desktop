# Run by passkeys.sh.
import base64, hashlib, http.server, json, os, pathlib, shutil, struct, subprocess, threading
from cryptography.hazmat.primitives import hashes, serialization
from cryptography.hazmat.primitives.asymmetric import ec
from playwright.sync_api import sync_playwright

RBW, HOME = os.environ["RBW"], pathlib.Path(os.environ["HOME"])
PASSWORD = "correct horse battery staple"
b64d = lambda t: base64.urlsafe_b64decode(t + "=" * (-len(t) % 4))
b64e = lambda b: base64.urlsafe_b64encode(b).decode().rstrip("=")


class Site(http.server.BaseHTTPRequestHandler):
    def do_GET(self):
        self.send_response(200)
        self.send_header("content-type", "text/html")
        self.end_headers()
        self.wfile.write(b"<!doctype html><title>t</title><h1>Example login</h1><input autofocus>")

    def log_message(self, *a):
        pass


site = http.server.ThreadingHTTPServer(("127.0.0.1", 0), Site)
threading.Thread(target=site.serve_forever, daemon=True).start()
URL = f"http://localhost:{site.server_port}/"


def rbw(*args, stdin=None):
    return subprocess.run([RBW, *args], input=stdin, capture_output=True, text=True, check=True).stdout


# The extension as Chromium takes it: manifest V3, `browser` for `chrome`,
# and answers to messages by callback. The files are otherwise as they are.
def extension():
    folder = HOME / "extension"
    shutil.copytree(os.environ["EXT"], folder)
    manifest = json.loads((folder / "manifest.json").read_text())
    for file in folder.glob("*.js"):
        if file.name != "passkeys-page.js":
            file.write_text("globalThis.browser ??= chrome;\n" + file.read_text())
    (folder / "worker.js").write_text("""
      const listen = chrome.runtime.onMessage.addListener.bind(chrome.runtime.onMessage);
      chrome.runtime.onMessage.addListener = (listener) => listen((message, sender, answer) => {
        listener(message, sender).then(answer);
        return true;
      });
      importScripts(""" + ", ".join(map(json.dumps, manifest["background"]["scripts"])) + ");")
    for key in ["browser_action", "browser_specific_settings"]:
        del manifest[key]
    manifest |= {"manifest_version": 3, "background": {"service_worker": "worker.js"},
                 "permissions": ["nativeMessaging", "tabs"], "host_permissions": ["<all_urls>"]}
    (folder / "manifest.json").write_text(json.dumps(manifest))
    # what Firefox passes the app: the extension's id among its arguments
    host = HOME / "host"
    host.write_text(f'#!/bin/sh\nexec "{os.environ["APP"]}" manifest.json fastwarden@corexo.github.io\n')
    host.chmod(0o700)
    name = "".join(chr(ord("a") + int(c, 16)) for c in hashlib.sha256(str(folder).encode()).hexdigest()[:32])
    hosts = HOME / "chromium" / "NativeMessagingHosts"
    hosts.mkdir(parents=True)
    (hosts / "fastwarden.json").write_text(json.dumps({
        "name": "fastwarden", "description": "x", "path": str(host), "type": "stdio",
        "allowed_origins": [f"chrome-extension://{name}/"]}))
    return folder


BYTES = "const d = t => Uint8Array.from(atob(t.replace(/-/g, '+').replace(/_/g, '/')), c => c.charCodeAt(0));"
CREATE = "async (x) => {" + BYTES + """
  try {
    const c = await navigator.credentials.create({ signal: x.abort ? AbortSignal.timeout(x.abort) : undefined, publicKey: {
      rp: { name: 'Example' }, user: { id: d('dXNlcg'), name: 'me@x.org', displayName: 'Me' }, challenge: d('Y2hhbGxlbmdl'),
      pubKeyCredParams: [{ type: 'public-key', alg: x.alg ?? -7 }],
      authenticatorSelection: { authenticatorAttachment: x.attachment, residentKey: 'required' },
      excludeCredentials: (x.exclude ?? []).map(id => ({ type: 'public-key', id: d(id) })), extensions: { credProps: true } } });
    return { json: c.toJSON(), ours: Object.hasOwn(c, 'rawId'), ext: c.getClientExtensionResults(), raw: c.rawId.byteLength,
             isClass: c instanceof PublicKeyCredential && c.response instanceof AuthenticatorAttestationResponse,
             pk: c.response.getPublicKey().byteLength, ad: c.response.getAuthenticatorData().byteLength };
  } catch (e) { return { error: e.name }; } }"""
GET = "async (x) => {" + BYTES + """
  try {
    const c = await navigator.credentials.get({ mediation: x.mediation, signal: x.abort ? AbortSignal.timeout(x.abort) : undefined,
      publicKey: { challenge: d('Y2hhbGxlbmdl'), allowCredentials: (x.allow ?? []).map(id => ({ type: 'public-key', id: d(id) })) } });
    return { json: c.toJSON(), ours: Object.hasOwn(c, 'rawId'), isClass: c.response instanceof AuthenticatorAssertionResponse,
             user: c.response.userHandle && new TextDecoder().decode(c.response.userHandle) };
  } catch (e) { return { error: e.name }; } }"""


# As the website checks a sign-in.
def verify(result, public):
    assert result.get("ours") and result["isClass"], result
    r = result["json"]["response"]
    data, client = b64d(r["authenticatorData"]), b64d(r["clientDataJSON"])
    assert data[:32] == hashlib.sha256(b"localhost").digest()
    said = json.loads(client)
    assert (said["type"], said["challenge"], said["origin"] + "/") == ("webauthn.get", "Y2hhbGxlbmdl", URL), said
    public.verify(b64d(r["signature"]), data + hashlib.sha256(client).digest(), ec.ECDSA(hashes.SHA256()))


with sync_playwright() as p:
    folder = extension()
    context = p.chromium.launch_persistent_context(
        str(HOME / "chromium"), executable_path=os.environ["CHROMIUM"], headless=False,
        args=["--headless=new", f"--disable-extensions-except={folder}", f"--load-extension={folder}"])
    page = context.new_page()
    page.on("pageerror", lambda e: print("page error:", e))
    cdp = context.new_cdp_session(page)
    # what the browser has of its own
    cdp.send("WebAuthn.enable")
    cdp.send("WebAuthn.addVirtualAuthenticator", {"options": {
        "protocol": "ctap2", "transport": "internal", "hasResidentKey": True, "hasUserVerification": True,
        "isUserVerified": True, "automaticPresenceSimulation": True}})
    page.goto(URL)

    def start(code, arg):
        page.evaluate("([code, x]) => { window.out = undefined; (0, eval)('(' + code + ')')(x).then(r => window.out = r); }", [code, arg])

    def result():
        return page.wait_for_function("window.out", timeout=20000).json_value()

    # The extension's window, once it asks; pressing a button closes it.
    def window(act, shot=None):
        with context.expect_page(timeout=20000) as opened:
            act()
        asked = opened.value
        asked.wait_for_selector("#choices button:enabled")
        if shot and "SHOTS" in os.environ:
            asked.screenshot(path=f"{os.environ['SHOTS']}/{shot}.png")
        return asked

    def run(code, arg, button="#choices button", shot=None):
        window(lambda: start(code, arg), shot).click(button)
        return result()

    def alone():
        page.wait_for_timeout(500)
        assert len(context.pages) == pages, "the window is still there"

    pages = len(context.pages)
    made = run(CREATE, {}, shot="create")
    assert made["ours"] and made["isClass"], made
    assert (made["raw"], made["pk"], made["ad"], made["ext"]) == (16, 91, 148, {"credProps": {"rk": True}}), made
    alone()
    mine = made["json"]["id"]
    public = serialization.load_der_public_key(b64d(made["json"]["response"]["publicKey"]))
    print("made")

    signed = run(GET, {}, shot="get")
    verify(signed, public)
    assert signed["user"] == "user"
    verify(run(GET, {"allow": [mine]}), public)
    print("signed in")

    # suggested in the page, confirmed in the window
    start(GET, {"mediation": "conditional"})
    page.wait_for_timeout(1500)
    if "SHOTS" in os.environ:
        page.screenshot(path=os.environ["SHOTS"] + "/suggested.png")
    box = page.viewport_size["width"] - 150
    window(lambda: page.mouse.click(box, 95)).click("#choices button")
    verify(result(), public)
    alone()
    print("signed in as suggested")

    # the page gives up, with a suggestion and with a window open
    start(GET, {"mediation": "conditional", "abort": 2000})
    assert result() == {"error": "TimeoutError"}
    assert page.evaluate("document.documentElement.children.length") == 2, "the suggestion is still there"
    window(lambda: start(GET, {"abort": 3000}))
    assert result() == {"error": "TimeoutError"}
    alone()
    # or goes away
    window(lambda: start(GET, {}))
    page.goto(URL)
    alone()
    print("given up")

    assert run(CREATE, {"exclude": [mine]}) == {"error": "InvalidStateError"}
    theirs = run(CREATE, {}, "#no")
    assert theirs.get("ours") is False, theirs
    theirs = run(GET, {}, "#no")
    assert theirs.get("ours") is False, theirs
    # a window closed instead of answered
    window(lambda: start(CREATE, {})).close()
    assert result().get("ours") is False
    # what Fastwarden can't or shouldn't make never asks; the browser goes
    # on waiting for a security key
    for arg in [{"alg": -257, "abort": 3000}, {"attachment": "cross-platform", "abort": 3000}]:
        start(CREATE, arg)
        page.wait_for_timeout(2000)
        alone()
        assert not result().get("ours"), arg
    print("left to the browser")

    # Bitwarden's clients use WebCrypto: it reads our key, and we read its
    items = json.loads(rbw("item", "list", "--secrets"))
    assert len(items) == 1, "something was saved that nobody chose"
    ours = items[0]["login"]["fido2Credentials"][0]
    page.evaluate("async (k) => {" + BYTES + """
      await crypto.subtle.importKey('pkcs8', d(k), { name: 'ECDSA', namedCurve: 'P-256' }, true, ['sign']); }""", ours["keyValue"])
    web = page.evaluate("""async () => {
      const e = b => btoa(String.fromCharCode(...new Uint8Array(b))).replace(/\\+/g, '-').replace(/\\//g, '_').replace(/=/g, '');
      const k = await crypto.subtle.generateKey({ name: 'ECDSA', namedCurve: 'P-256' }, true, ['sign', 'verify']);
      return { private: e(await crypto.subtle.exportKey('pkcs8', k.privateKey)), public: e(await crypto.subtle.exportKey('spki', k.publicKey)) }; }""")
    id = "0f0e0d0c-0b0a-4908-8706-050403020100"
    rbw("item", "create", stdin=json.dumps({"type": 1, "name": "From Bitwarden", "login": {
        "username": "bw", "uris": [{"uri": URL, "match": None}],
        "fido2Credentials": [{**ours, "credentialId": id, "keyValue": web["private"], "counter": "4"}]}}))
    signed = run(GET, {"allow": [b64e(bytes.fromhex(id.replace("-", "")))]})
    verify(signed, serialization.load_der_public_key(b64d(web["public"])))
    assert struct.unpack(">I", b64d(signed["json"]["response"]["authenticatorData"])[33:37]) == (5,)
    print("signed in with a key of WebCrypto's")

    rbw("lock")
    locked = window(lambda: start(GET, {"allow": [mine]}), "locked")
    rbw("unlock", "--password-stdin", stdin=PASSWORD)
    window(lambda: locked.click("#choices button")).click("#choices button")
    verify(result(), public)
    print("signed in after unlocking")
    context.close()
print("ok")
