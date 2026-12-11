// Asks which of Fastwarden's passkeys to sign in with, or where to save a
// new one, for passkeys-page.js. The choice is made here, out of the page's
// reach, and the app checks it against the page's address.

(() => {
  // Not for a page that is kept apart from its own website.
  if (window.top !== window || window.origin === "null") return;

  const BROWSER = {}; // the browser goes on

  const ask = async (message) => {
    try {
      return await browser.runtime.sendMessage(message);
    } catch {
      return { error: "no-app" }; // the extension was updated or removed
    }
  };

  // The choice on the page, one at a time, and the calls the page gave up.
  let open = null;
  const gone = new Set();

  // One of the choices, each [title, details, value], or null for none.
  function choose(request, title, choices, note) {
    open?.close(null);
    if (gone.has(request.call)) return null;
    return new Promise((resolve) => {
      const make = (tag, text, parent) => {
        const element = document.createElement(tag);
        element.textContent = text;
        parent?.append(element);
        return element;
      };
      // a shadow root, so that neither the page's styles nor its code get in
      const host = document.createElement("div");
      host.style.setProperty("all", "initial", "important");
      const root = host.attachShadow({ mode: "closed" });
      make("style", `
        dialog { width: 320px; box-sizing: border-box; padding: 14px; border: 0; border-radius: 12px; background: #1f2228;
                 color: #f2f2f2; font: 13px system-ui, sans-serif; box-shadow: 0 6px 24px rgb(0 0 0 / .4); }
        dialog.suggested { position: fixed; inset: 12px 12px auto auto; margin: 0; z-index: 2147483647; }
        dialog::backdrop { background: rgb(0 0 0 / .4); }
        h1 { margin: 0 0 10px; font-size: 14px; overflow-wrap: anywhere; }
        p { margin: 0 0 10px; color: #ffb4a8; }
        div { max-height: 50vh; overflow-y: auto; }
        button { display: block; width: 100%; margin: 0 0 6px; padding: 9px 12px; border: 0; border-radius: 8px;
                 background: #2c3038; color: inherit; font: inherit; text-align: left; cursor: pointer; overflow-wrap: anywhere; }
        button:hover, button:focus-visible { background: #3d7bfd; outline: none; }
        button.no { margin: 6px 0 0; background: none; text-align: center; color: #b8bcc4; }
        button.no:hover, button.no:focus-visible { background: #2c3038; }
        small { display: block; opacity: .75; }`, root);
      const dialog = make("dialog", "", root);
      make("h1", title, dialog);
      if (note) make("p", note, dialog).setAttribute("role", "alert");
      const list = make("div", "", dialog);
      const button = (text, value, parent) => {
        const made = make("button", text, parent);
        made.addEventListener("click", (event) => {
          if (event.isTrusted) close(value);
        });
        return made;
      };
      for (const [text, details, value] of choices) {
        const choice = button(text, value, list);
        if (details) make("small", details, choice);
      }
      button(request.suggested ? "Not now" : "Use the browser instead", null, dialog).className = "no";
      dialog.setAttribute("aria-label", title);
      dialog.addEventListener("cancel", (event) => {
        event.preventDefault();
        close(null);
      });

      const close = (value) => {
        open = null;
        host.remove();
        resolve(value);
      };
      open = { call: request.call, close };
      document.documentElement.append(host);
      if (request.suggested) {
        dialog.className = "suggested";
        dialog.setAttribute("open", ""); // the form beside it keeps the focus
      } else {
        dialog.showModal();
      }
    });
  }

  // The app's answer, once the vault is unlocked. A suggestion doesn't ask
  // for that.
  async function unlocked(request, message) {
    for (;;) {
      const answer = await ask(message);
      if (answer.error !== "locked" || request.suggested) return answer;
      const again = await choose(request, "Fastwarden is locked", [["Try again", "Unlock it in the app first", true]]);
      if (!again) return answer;
    }
  }

  const problem = (answer) => (answer.error === "locked"
    ? "Fastwarden is locked. Unlock it in the app, then try again."
    : `That didn't work: ${answer.message ?? answer.error}`);

  // Until one of the choices worked, or none is taken.
  async function settle(request, title, choices, type) {
    let note;
    for (;;) {
      const chosen = await choose(request, title, choices, note);
      if (!chosen) return BROWSER;
      const answer = await ask({ ...request, ...chosen, type });
      if (!answer.error) return { credential: answer };
      note = problem(answer);
    }
  }

  async function signIn(request) {
    const found = await unlocked(request, { ...request, type: "passkeys" });
    if (found.error || !found.passkeys.length) return BROWSER;
    return settle(request, `Sign in to ${found.rpId} with a passkey`,
      found.passkeys.map((passkey) => [passkey.username || passkey.name, passkey.name, passkey]), "passkey-get");
  }

  async function create(request) {
    const found = await unlocked(request, { ...request, type: "passkey-check" });
    if (found.error) return BROWSER;
    if (found.excluded) {
      const known = await choose(request, `Fastwarden already has a passkey for ${found.rpId}`, [["OK", "", true]]);
      return known ? { excluded: true } : BROWSER;
    }
    const logins = found.logins.map((login) => [`Add to ${login.name}`, login.username, login]);
    const title = `Save a passkey for ${request.userName || found.rpId} in Fastwarden?`;
    return settle(request, title, [...logins, ["Save as a new login", found.rpId, { id: "" }]], "passkey-create");
  }

  const answers = {
    get: signIn,
    create,
    hello: async () => ({ ready: !(await ask({ type: "hello" })).error }),
  };

  document.addEventListener("fastwarden-ask", async (event) => {
    event.preventDefault(); // says that this is here
    const request = JSON.parse(event.detail);
    if (request.type === "abort") {
      gone.add(request.call);
      if (open?.call === request.call) open.close(null);
      return;
    }
    const answer = await answers[request.type](request);
    document.dispatchEvent(new CustomEvent("fastwarden-answer", { detail: JSON.stringify({ ...answer, call: request.call }) }));
  });
})();
