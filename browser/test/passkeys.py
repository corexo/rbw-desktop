# Run by passkeys.sh.
import base64, hashlib, http.server, json, os, struct, subprocess, threading
from cryptography.hazmat.primitives import hashes, serialization
from cryptography.hazmat.primitives.asymmetric import ec
from playwright.sync_api import sync_playwright

RBW, EXT = os.environ["RBW"], os.environ["EXT"]
b64d = lambda t: base64.urlsafe_b64decode(t + "=" * (-len(t) % 4))
b64e = lambda b: base64.urlsafe_b64encode(b).decode().rstrip("=")

class Page(http.server.BaseHTTPRequestHandler):
    def do_GET(self):
        self.send_response(200); self.send_header("content-type", "text/html")
        self.send_header("content-security-policy", "default-src 'self'; script-src 'unsafe-eval'; style-src 'unsafe-inline'")
        self.end_headers()
        self.wfile.write(b"<!doctype html><title>t</title><h1>Example login</h1><input autofocus>")
    def log_message(self, *a): pass
srv = http.server.ThreadingHTTPServer(("127.0.0.1", 0), Page)
threading.Thread(target=srv.serve_forever, daemon=True).start()
URL = f"http://localhost:{srv.server_port}/"

def app(message):  # as Firefox's sendNativeMessage: a process per message
    data = json.dumps(message).encode()
    out = subprocess.run([os.environ["APP"], "manifest.json", "fastwarden@corexo.github.io"],
                         input=struct.pack("<I", len(data)) + data, capture_output=True, timeout=60).stdout
    return json.loads(out[4:4 + struct.unpack("<I", out[:4])[0]])

def rbw(*args, stdin=None):
    return subprocess.run([RBW, *args], input=stdin, capture_output=True, text=True, check=True).stdout

log = []
B64 = "const d=t=>Uint8Array.from(atob(t.replace(/-/g,'+').replace(/_/g,'/')),c=>c.charCodeAt(0));"
CREATE = B64 + """async (x) => { const o = {publicKey:{rp:{name:'Example'},user:{id:d('dXNlcg'),name:'me@x.org',displayName:'Me'},
  challenge:d('Y2hhbGxlbmdl'),pubKeyCredParams:[{type:'public-key',alg:x.alg??-7}],excludeCredentials:(x.exclude??[]).map(id=>({type:'public-key',id:d(id)})),extensions:{credProps:true}}};
  try { const c = await navigator.credentials.create(o);
    return {json:c.toJSON(), ours:Object.hasOwn(c,'rawId'), isClass:c instanceof PublicKeyCredential && c.response instanceof AuthenticatorAttestationResponse, ext:c.getClientExtensionResults(),
            raw:c.rawId.byteLength, pk:c.response.getPublicKey().byteLength, tr:c.response.getTransports(), ad:c.response.getAuthenticatorData().byteLength}; }
  catch (e) { return {error:e.name}; } }"""
GET = B64 + """async (x) => { const a = x.abort ? AbortSignal.timeout(x.abort) : undefined;
  try { const c = await navigator.credentials.get({mediation:x.mediation, signal:a, publicKey:{challenge:d('Y2hhbGxlbmdl'),allowCredentials:(x.allow??[]).map(id=>({type:'public-key',id:d(id)}))}});
    return {json:c.toJSON(), ours:Object.hasOwn(c,'rawId'), isClass:c.response instanceof AuthenticatorAssertionResponse, uh:c.response.userHandle && new TextDecoder().decode(c.response.userHandle)}; }
  catch (e) { return {error:e.name}; } }"""

def wrap(code):  # last statement is the function
    head, fn = code.split("async (x)", 1)
    return "(x) => { " + head + " return (async (x)" + fn + ")(x); }"

def verify(result, public):
    r = result["json"]["response"]
    ad, cd = b64d(r["authenticatorData"]), b64d(r["clientDataJSON"])
    assert ad[:32] == hashlib.sha256(b"localhost").digest()
    c = json.loads(cd); assert c["origin"] + "/" == URL and c["type"] == "webauthn.get" and c["challenge"] == "Y2hhbGxlbmdl", c
    public.verify(b64d(r["signature"]), ad + hashlib.sha256(cd).digest(), ec.ECDSA(hashes.SHA256()))

with sync_playwright() as p:
    b = p.chromium.launch(executable_path=os.environ["CHROMIUM"], headless=True)
    page = b.new_context().new_page()
    page.on("pageerror", lambda e: print("PAGEERROR", e))
    cdp = page.context.new_cdp_session(page)
    cdp.send("WebAuthn.enable")
    cdp.send("WebAuthn.addVirtualAuthenticator", {"options": {"protocol": "ctap2", "transport": "internal", "hasResidentKey": True, "hasUserVerification": True, "isUserVerified": True, "automaticPresenceSimulation": True}})
    cdp.send("Runtime.enable"); cdp.send("Page.enable")
    cdp.send("Runtime.addBinding", {"name": "toApp", "executionContextName": "ext"})
    pending = []
    cdp.on("Runtime.bindingCalled", lambda e: pending.append((e["executionContextId"], json.loads(e["payload"]))))
    stub = """globalThis.browser={runtime:{sendMessage:(m)=>new Promise(r=>{const n=(globalThis.n=(globalThis.n??0)+1);
      (globalThis.w??=new Map()).set(n,r);toApp(JSON.stringify({n,m}));})}};"""
    cdp.send("Page.addScriptToEvaluateOnNewDocument", {"source": stub + open(EXT + "/passkeys.js").read(), "worldName": "ext"})
    page.add_init_script(open(EXT + "/passkeys-page.js").read())
    page.goto(URL)

    def pump(seconds=0.05):
        page.wait_for_timeout(seconds * 1000)
        while pending:
            ctx, call = pending.pop(0)
            answer = app({**call["m"], "url": URL}); log.append((call["m"]["type"], "error" in answer and answer))
            cdp.send("Runtime.evaluate", {"contextId": ctx, "expression": f"w.get({call['n']})({json.dumps(answer)})"})
            page.wait_for_timeout(150)

    def run(code, arg, act=None, shot=None, limit=40):
        page.evaluate("([code, x]) => { window.out = undefined; eval(code)(x).then(r => window.out = r); }", [wrap(code), arg])
        asked = len(log); acted = False
        for _ in range(limit * 10):
            pump(0.1)
            if not acted and act and len(log) > asked:
                page.wait_for_timeout(200)
                if shot and "SHOTS" in os.environ: page.screenshot(path=f"{os.environ['SHOTS']}/{shot}.png")
                act(); acted = True
            out = page.evaluate("window.out ?? null")
            if out: return out
        raise SystemExit(f"no answer for {arg}; {log}")
    enter = lambda: page.keyboard.press("Enter")
    escape = lambda: page.keyboard.press("Escape")

    # 1 nothing stored: straight to the browser, no dialog (none of its own either yet)
    r = run(CREATE, {}, enter, "pk-create"); print("create", {k: v for k, v in r.items() if k != "json"})
    assert r["ours"] and r["isClass"] and r["raw"] == 16 and r["pk"] == 91 and r["ad"] == 148 and r["ext"] == {"credProps": {"rk": True}}, r
    cid = r["json"]["id"]
    public = serialization.load_der_public_key(b64d(r["json"]["response"]["publicKey"]))

    r = run(GET, {}, enter, "pk-get"); verify(r, public); assert r["ours"] and r["isClass"] and r["uh"] == "user"; print("get ok")
    r = run(GET, {"allow": [cid]}, enter); verify(r, public); print("get allow ok")
    click = lambda: page.mouse.click(page.viewport_size["width"] - 150, 95)
    r = run(GET, {"mediation": "conditional"}, click, "pk-suggest"); verify(r, public); assert r["ours"]; print("suggested ok")
    r = run(GET, {"mediation": "conditional", "abort": 3000}); assert r == {"error": "TimeoutError"}, r; print("abort suggested ok")
    r = run(GET, {"abort": 3000}); assert r == {"error": "TimeoutError"}, r
    page.wait_for_timeout(200); assert page.evaluate("document.documentElement.children.length") == 2; print("abort modal ok, dialog gone")
    r = run(CREATE, {"exclude": [cid]}, enter, "pk-excluded"); assert r == {"error": "InvalidStateError"}, r; print("excluded ok")

    # fallback to the browser's (virtual) authenticator
    r = run(CREATE, {}, escape); assert not r["ours"], r; print("escape -> browser create ok")
    r = run(CREATE, {"alg": -257}); print("RS256 ->", r.get("error") or ("browser" if not r["ours"] else "OURS?!"))
    r = run(GET, {}, escape); assert not r.get("ours"), r; print("escape -> browser get", r.get("error", "ok"))

    # what Bitwarden's WebCrypto makes of our key, and we of its
    items = json.loads(rbw("item", "list", "--secrets"))
    cred = items[0]["login"]["fido2Credentials"][0]
    print("stored", sorted(k for k in cred), cred["counter"], cred["discoverable"], cred["creationDate"])
    ok = page.evaluate("""async (k) => { const d=t=>Uint8Array.from(atob(t.replace(/-/g,'+').replace(/_/g,'/')),c=>c.charCodeAt(0));
       const key = await crypto.subtle.importKey('pkcs8', d(k), {name:'ECDSA',namedCurve:'P-256'}, true, ['sign']);
       return (await crypto.subtle.sign({name:'ECDSA',hash:'SHA-256'}, key, new Uint8Array(3))).byteLength; }""", cred["keyValue"])
    assert ok == 64; print("WebCrypto imports our key ok")
    other = page.evaluate("""async () => { const e=b=>btoa(String.fromCharCode(...new Uint8Array(b))).replace(/\\+/g,'-').replace(/\\//g,'_').replace(/=/g,'');
       const k = await crypto.subtle.generateKey({name:'ECDSA',namedCurve:'P-256'}, true, ['sign','verify']);
       return {priv:e(await crypto.subtle.exportKey('pkcs8',k.privateKey)), pub:e(await crypto.subtle.exportKey('spki',k.publicKey))}; }""")
    theirs = {**cred, "credentialId": "0f0e0d0c-0b0a-4908-8706-050403020100", "keyValue": other["priv"], "counter": "4", "userName": "bw@x.org"}
    rbw("item", "create", stdin=json.dumps({"type": 1, "name": "From Bitwarden", "login": {"username": "bw", "uris": [{"uri": URL, "match": None}], "fido2Credentials": [theirs]}}))
    r = run(GET, {"allow": [b64e(bytes.fromhex("0f0e0d0c0b0a49088706050403020100"))]}, enter, "pk-get2")
    verify(r, serialization.load_der_public_key(b64d(other["pub"])))
    assert struct.unpack(">I", b64d(r["json"]["response"]["authenticatorData"])[33:37])[0] == 5; print("Bitwarden's key signs, counter 5 ok")

    # locked
    rbw("lock")
    def unlock():
        subprocess.run([RBW, "unlock", "--password-stdin"], input="correct horse battery staple", text=True, check=True, capture_output=True); enter()
        for _ in range(30):
            pump(0.1)
            if log[-1] == ("passkeys", False): break
        page.wait_for_timeout(300); enter()
    r = run(GET, {"allow": [cid]}, unlock, "pk-locked"); verify(r, public); print("locked, unlocked, signed in ok")
    print("UVPAA", page.evaluate("PublicKeyCredential.isUserVerifyingPlatformAuthenticatorAvailable()"))
    b.close()
print("ALL OK")
