// The logins for the page; choosing one fills it in.

const note = document.getElementById("note");
const list = document.getElementById("logins");

const NOTES = {
  "no-app": "Fastwarden isn't reachable. Start the app once, so the browser finds it.",
  locked: "Your vault is locked. Unlock it in Fastwarden.",
  request: "This page isn't a website Fastwarden fills in.",
};

(async () => {
  const found = await browser.runtime.sendMessage({ type: "logins" });
  if (found.error) {
    note.textContent = NOTES[found.error] ?? `Fastwarden: ${found.message ?? found.error}`;
    return;
  }
  if (!found.logins.length) {
    note.textContent = "No login for this website.";
    return;
  }
  note.remove();
  for (const login of found.logins) {
    const button = document.createElement("button");
    button.textContent = login.name;
    const username = document.createElement("small");
    username.textContent = login.username;
    button.append(username);
    button.addEventListener("click", async () => {
      const filled = await browser.runtime.sendMessage({ type: "fill", login });
      if (filled.error) {
        list.replaceChildren(Object.assign(document.createElement("p"), {
          textContent: filled.message ?? NOTES[filled.error] ?? filled.error,
        }));
      } else {
        window.close();
      }
    });
    list.append(button);
  }
  list.querySelector("button").focus();
})();
