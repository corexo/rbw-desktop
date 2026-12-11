// Between passkeys-page.js, in the page, and the extension: passes on what
// the page asks for, and offers a passkey beside the page's sign-in form.

(() => {
  // Not for a page that is kept apart from its own website.
  if (window.top !== window || window.origin === "null") return;

  // What ends each of the page's calls early, by its number.
  const running = new Map();

  // The extension asks the user and answers; {} leaves it to the browser.
  const passOn = (request) => new Promise((resolve) => {
    let port;
    try {
      port = browser.runtime.connect({ name: "passkey" });
    } catch {
      return resolve({}); // the extension was updated or removed
    }
    running.set(request.call, () => {
      port.disconnect();
      resolve({});
    });
    port.onMessage.addListener((answer) => {
      port.disconnect();
      resolve({ ...answer, asked: true });
    });
    port.onDisconnect.addListener(() => resolve({}));
    port.postMessage(request);
  });

  // The page's passkeys in a corner of it. It is only an offer, which the
  // page could hide or click: the one taken is confirmed in the
  // extension's window.
  async function suggest(request) {
    let wanted = true;
    let close = () => {};
    running.set(request.call, () => {
      wanted = false;
      close(null);
    });
    const found = await browser.runtime.sendMessage({ type: "passkeys", rpId: request.rpId, allow: request.allow }).catch(() => ({}));
    if (!wanted || !found.passkeys?.length) return {};
    const chosen = await new Promise((resolve) => {
      const make = (tag, text, parent) => {
        const element = document.createElement(tag);
        element.textContent = text;
        parent.append(element);
        return element;
      };
      // a shadow root, so that the page's styles don't get in
      const host = document.createElement("div");
      host.style.setProperty("all", "initial", "important");
      const root = host.attachShadow({ mode: "closed" });
      make("style", `
        section { position: fixed; top: 12px; right: 12px; z-index: 2147483647; width: 300px; box-sizing: border-box;
                  padding: 14px; border-radius: 12px; background: #1f2228; color: #f2f2f2;
                  font: 13px system-ui, sans-serif; box-shadow: 0 6px 24px rgb(0 0 0 / .4); overflow-wrap: anywhere; }
        h1 { margin: 0 0 10px; font-size: 14px; }
        div { max-height: 40vh; overflow-y: auto; }
        button { display: block; width: 100%; margin: 0 0 6px; padding: 9px 12px; border: 0; border-radius: 8px;
                 background: #2c3038; color: inherit; font: inherit; text-align: left; cursor: pointer; }
        button:hover, button:focus-visible { background: #3d7bfd; outline: none; }
        .no { margin: 6px 0 0; background: none; text-align: center; color: #b8bcc4; }
        small { display: block; opacity: .75; }`, root);
      const section = make("section", "", root);
      section.setAttribute("aria-label", "Fastwarden");
      make("h1", `Sign in to ${found.rpId} with a passkey`, section);
      const list = make("div", "", section);
      for (const passkey of found.passkeys) {
        const button = make("button", passkey.username || passkey.name, list);
        make("small", passkey.name, button);
        button.addEventListener("click", () => close(passkey));
      }
      const no = make("button", "Not now", section);
      no.className = "no";
      no.addEventListener("click", () => close(null));
      close = (passkey) => {
        host.remove();
        resolve(passkey);
      };
      document.documentElement.append(host);
    });
    if (!chosen || !wanted) return {};
    return passOn({ ...request, allow: [chosen.credentialId] });
  }

  const answers = {
    get: (request) => (request.suggested ? suggest(request) : passOn(request)),
    create: passOn,
    hello: async () => ({ ready: !(await browser.runtime.sendMessage({ type: "hello" }).catch(() => ({ error: "no-app" }))).error }),
  };

  document.addEventListener("fastwarden-ask", async (event) => {
    event.preventDefault(); // says that this is here
    const request = JSON.parse(event.detail);
    if (request.type === "abort") {
      running.get(request.call)?.();
      return;
    }
    const answer = await answers[request.type](request);
    running.delete(request.call);
    document.dispatchEvent(new CustomEvent("fastwarden-answer", { detail: JSON.stringify({ ...answer, call: request.call }) }));
  });
})();
