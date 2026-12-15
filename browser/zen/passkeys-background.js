// The passkeys a page asks for through passkeys.js, after background.js. The
// choice is made in a window of the extension's own, which no page can cover,
// move or click, and only a choice made there signs or saves anything. The
// app checks it against the page's address, as the browser gives it.

const CHOICE = browser.runtime.getURL("passkey.html");

// The questions put to the user, by the id in their window's address.
const questions = new Map();

// One of the choices, each [title, details, value], or null for none.
async function choose(job, title, choices, note, pin = false) {
  if (job.gone) return null;
  const id = crypto.randomUUID();
  const answered = new Promise((resolve) => {
    questions.set(id, {
      shown: { site: new URL(job.url).origin, title, note, pin, choices: choices.map(([text, details]) => [text, details]) },
      answer: (reply) => {
        const index = typeof reply === "number" ? reply : reply?.index ?? -1;
        const value = choices[index]?.[2] ?? null;
        resolve(value ? { value, pin: reply?.pin } : null);
      },
    });
    job.cancel = () => resolve(null);
  });
  let made;
  try {
    const { left, top, width } = await browser.windows.get(job.window);
    made = await browser.windows.create({
      url: `${CHOICE}#${id}`, type: "popup", width: 400, height: 420,
      left: Math.max(0, Math.round(left + (width - 400) / 2)), top: Math.max(0, top + 90),
    });
    return await answered;
  } catch {
    return null;
  } finally {
    questions.delete(id);
    if (made) await browser.windows.remove(made.id).catch(() => {});
  }
}

// The app's answer, once the vault is unlocked and a required PIN is set.
async function unlocked(job, type) {
  for (;;) {
    const answer = await ask({ ...job.request, type, url: job.url });
    if (answer.error === "locked") {
      if (!(await choose(job, "Fastwarden is locked", [["Try again", "Unlock it in the app first", true]]))) return answer;
      continue;
    }
    if (!answer.error && answer.pin === "missing" && !answer.excluded && (type !== "passkeys" || answer.passkeys.length > 0)) {
      if (!(await choose(
        job,
        "Verification required",
        [["Try again", "Set a PIN in Fastwarden Settings → Accounts first", true]],
        "This site requires a PIN, and none is set in Fastwarden.",
      ))) return { error: "pin-required" };
      continue;
    }
    return answer;
  }
}

const problem = (answer) => {
  if (answer.error === "locked") return "Fastwarden is locked. Unlock it in the app, then try again.";
  if (answer.error === "wrong-pin" || answer.error === "no-pin" || answer.error === "pin-required") {
    return answer.message ?? answer.error;
  }
  return `That didn't work: ${answer.message ?? answer.error}`;
};

// What the page gets is a credential, word that it has one already, or
// neither: the browser goes on.
const BROWSER = {};

// Until one of the choices worked, or none is taken.
async function settle(job, type, title, choices, needsPin = false) {
  let note;
  for (;;) {
    const picked = await choose(job, title, choices, note, needsPin);
    if (!picked || job.gone) return BROWSER;
    const answer = await ask({
      ...job.request,
      ...picked.value,
      ...(needsPin ? { pin: picked.pin } : {}),
      type,
      url: job.url,
    });
    if (!answer.error) return { credential: answer };
    if (answer.error === "no-pin" && job.request.userVerification !== "required") needsPin = false;
    note = problem(answer);
  }
}

async function signIn(job) {
  const found = await unlocked(job, "passkeys");
  if (found.error || !found.passkeys.length) return BROWSER;
  return settle(job, "passkey-get", `Sign in to ${found.rpId} with a passkey`,
    found.passkeys.map((passkey) => [passkey.username || passkey.name, passkey.name, passkey]),
    found.pin === "required");
}

async function create(job) {
  const found = await unlocked(job, "passkey-check");
  if (found.error) return BROWSER;
  if (found.excluded) {
    const known = await choose(job, `Fastwarden already has a passkey for ${found.rpId}`, [["OK", "", true]]);
    return known ? { excluded: true } : BROWSER;
  }
  const logins = found.logins.map((login) => [`Add to ${login.name}`, login.username, login]);
  return settle(job, "passkey-create", `Save a passkey for ${job.request.userName || found.rpId} in Fastwarden?`,
    [...logins, ["Save as a new login", found.rpId, { id: "" }]],
    found.pin === "required");
}

browser.runtime.onConnect.addListener((port) => {
  const { url, tab, frameId } = port.sender;
  // the window with a question
  if (url?.startsWith(CHOICE)) {
    const question = questions.get(new URL(url).hash.slice(1));
    if (!question) return;
    port.onMessage.addListener(question.answer);
    port.onDisconnect.addListener(() => question.answer(-1));
    port.postMessage(question.shown);
    return;
  }
  // a page, itself and not its frames, with one request; it closes the
  // port when it gives up or goes away
  if (port.name !== "passkey" || !tab || frameId !== 0) return;
  const job = { url, window: tab.windowId, gone: false };
  port.onDisconnect.addListener(() => {
    job.gone = true;
    job.cancel?.();
  });
  port.onMessage.addListener(async (request) => {
    if (job.request) return;
    job.request = request;
    const answer = await (request.type === "create" ? create(job) : signIn(job));
    if (!job.gone) port.postMessage(answer);
  });
});
