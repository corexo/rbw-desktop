// The window with a question of passkeys-background.js, which closes it.

const at = (id) => document.getElementById(id);
const port = browser.runtime.connect();
let needsPin = false;
let choiceCount = 0;

function send(index) {
  if (needsPin) {
    const pin = at("pin").value;
    if (!pin) {
      at("note").textContent = "Enter your PIN.";
      at("note").hidden = false;
      at("pin").focus();
      return;
    }
    port.postMessage({ index, pin });
    return;
  }
  port.postMessage({ index });
}

port.onMessage.addListener(({ site, title, note, choices, pin }) => {
  needsPin = Boolean(pin);
  choiceCount = choices.length;
  at("title").textContent = title;
  at("site").textContent = site;
  at("note").textContent = note ?? "";
  at("note").hidden = !note;
  at("pin").hidden = !needsPin;
  choices.forEach(([text, details], index) => {
    const button = document.createElement("button");
    button.textContent = text;
    button.disabled = true;
    if (details) button.append(Object.assign(document.createElement("small"), { textContent: details }));
    button.addEventListener("click", () => send(index));
    at("choices").append(button);
  });
  // Not at once: a click or key meant for the page must not choose here.
  setTimeout(() => {
    for (const button of document.querySelectorAll("button")) button.disabled = false;
    if (needsPin) {
      at("pin").disabled = false;
      at("pin").focus();
    } else {
      document.querySelector("#choices button").focus();
    }
  }, 500);
});

at("pin").addEventListener("keydown", (event) => {
  if (event.key !== "Enter" || at("pin").disabled) return;
  if (choiceCount === 1) send(0);
  else document.querySelector("#choices button")?.focus();
});

at("no").addEventListener("click", () => port.postMessage({ index: -1 }));
document.addEventListener("keydown", (event) => {
  if (event.key === "Escape") port.postMessage({ index: -1 });
});
