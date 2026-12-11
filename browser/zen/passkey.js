// The window with a question of passkeys-background.js, which closes it.

const at = (id) => document.getElementById(id);
const port = browser.runtime.connect();

port.onMessage.addListener(({ site, title, note, choices }) => {
  at("title").textContent = title;
  at("site").textContent = site;
  at("note").textContent = note ?? "";
  at("note").hidden = !note;
  choices.forEach(([text, details], index) => {
    const button = document.createElement("button");
    button.textContent = text;
    button.disabled = true;
    if (details) button.append(Object.assign(document.createElement("small"), { textContent: details }));
    button.addEventListener("click", () => port.postMessage(index));
    at("choices").append(button);
  });
  // Not at once: a click or key meant for the page must not choose here.
  setTimeout(() => {
    for (const button of document.querySelectorAll("button")) button.disabled = false;
    document.querySelector("#choices button").focus();
  }, 500);
});

at("no").addEventListener("click", () => port.postMessage(-1));
document.addEventListener("keydown", (event) => {
  if (event.key === "Escape") port.postMessage(-1);
});
