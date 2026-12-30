// Fills logins into the page, notices logins sent from it, and asks whether
// to save them in Fastwarden.

(() => {
  if (window.fastwardenLoaded) return;
  window.fastwardenLoaded = true;

  const visible = (field) => {
    const box = field.getBoundingClientRect();
    return box.width > 0 && box.height > 0 && getComputedStyle(field).visibility !== "hidden";
  };
  const fields = (selector) => [...document.querySelectorAll(selector)].filter((field) => !field.disabled && !field.readOnly && visible(field));
  const passwords = () => fields("input[type=password]");
  const texts = () => fields("input:not([type]), input[type=text], input[type=email], input[type=tel]");

  // The username field: the text field before the password field in its
  // form, or the page's one meant for a username.
  function usernameFor(password) {
    const before = texts().filter((field) =>
      !password || (field.compareDocumentPosition(password) & Node.DOCUMENT_POSITION_FOLLOWING));
    const named = before.filter((field) => /user|mail|login|name|account|id/i.test(
      `${field.autocomplete} ${field.name} ${field.id} ${field.type}`));
    return (named.length ? named : before).at(-1);
  }

  // As if typed: the page's own code listens to these events.
  function type(field, value) {
    if (!field || value == null) return;
    field.focus();
    const setter = Object.getOwnPropertyDescriptor(HTMLInputElement.prototype, "value").set;
    setter.call(field, value);
    field.dispatchEvent(new Event("input", { bubbles: true }));
    field.dispatchEvent(new Event("change", { bubbles: true }));
  }

  // Only into the page the app checked the login for, should the tab
  // have moved on meanwhile.
  function fill({ url, username, password, code }) {
    if (url !== location.href) return;
    const passwordField = passwords()[0];
    const codeField = fields("input[autocomplete=one-time-code]")[0];
    // A sign-in that asks for the username first has no password field yet.
    if (username) type(usernameFor(passwordField), username);
    if (passwordField) type(passwordField, password);
    if (code && codeField && !passwordField) type(codeField, code);
  }

  // What the page sends: the password typed into the form sent, or, for a
  // page without forms, into the page, with its username.
  let sent = null;
  function noticeSending(form) {
    const passwordField = passwords().find((field) => field.value && (!form || field.form === form));
    if (!passwordField) return;
    const username = usernameFor(passwordField)?.value ?? "";
    const key = `${username}\n${passwordField.value}`;
    if (sent === key) return;
    // Enter, click and submit can all fire for one action. Forget the pair
    // next turn so a retry still works if the worker has lost the offer.
    if (sent === null) setTimeout(() => { sent = null; }, 0);
    sent = key;
    browser.runtime.sendMessage({ type: "submitted", url: location.href, username, password: passwordField.value });
  }
  document.addEventListener("submit", (event) => noticeSending(event.target), true);
  document.addEventListener("keydown", (event) => {
    if (event.key === "Enter" && event.target instanceof HTMLInputElement) noticeSending(event.target.form);
  }, true);
  // Buttons that send, of a form or of a page that signs in by script.
  document.addEventListener("click", (event) => {
    const button = event.target.closest?.("button, input[type=submit], [role=button]");
    if (!button || (button.type === "button" && button.form) || button.type === "reset") return;
    noticeSending(button.form ?? null);
  }, true);

  // A bar at the top of the page, in a shadow root the page's styles can't reach.
  let bar = null;
  let shown = 0;
  function offer({ id, status, name }) {
    if (window.top !== window || id === shown) return;
    bar?.remove();
    shown = id;
    bar = document.createElement("div");
    const root = bar.attachShadow({ mode: "closed" });
    root.innerHTML = `
      <style>
        div { position: fixed; top: 12px; right: 12px; z-index: 2147483647; display: flex; gap: 8px; align-items: center;
              padding: 10px 12px; border-radius: 10px; background: #1f2228; color: #f2f2f2; font: 13px system-ui, sans-serif;
              box-shadow: 0 6px 24px rgb(0 0 0 / .3); }
        button { border: 0; border-radius: 6px; padding: 6px 10px; font: inherit; cursor: pointer; }
        .save { background: #3d7bfd; color: white; }
        .no { background: #3a3e46; color: #f2f2f2; }
      </style>
      <div><span></span><button class="save"></button><button class="no">Not now</button></div>`;
    root.querySelector("span").textContent = status === "changed" ? `Update the password of ${name} in Fastwarden?` : `Save this login for ${name} in Fastwarden?`;
    root.querySelector(".save").textContent = status === "changed" ? "Update" : "Save";
    const answer = async (save) => {
      const saved = await browser.runtime.sendMessage({ type: "answer", id, save });
      if (saved?.error) {
        root.querySelector("span").textContent = saved.error === "locked"
          ? "Fastwarden is locked: unlock it, then send the login again."
          : `Fastwarden couldn't save it: ${saved.message ?? saved.error}`;
        root.querySelector(".save").remove();
        // a new button: the old one would answer the offer again
        const close = root.querySelector(".no").cloneNode();
        close.textContent = "Close";
        close.addEventListener("click", () => { bar.remove(); bar = null; });
        root.querySelector(".no").replaceWith(close);
        return;
      }
      bar.remove();
      bar = null;
    };
    root.querySelector(".save").addEventListener("click", () => answer(true));
    root.querySelector(".no").addEventListener("click", () => answer(false));
    document.documentElement.append(bar);
  }

  browser.runtime.onMessage.addListener((message) => {
    if (message.type === "fill") fill(message);
    if (message.type === "offer") offer(message);
  });
  if (window.top === window) browser.runtime.sendMessage({ type: "pending" });
})();
