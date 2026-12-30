// Chrome and Edge MV3. Pending submissions live only in this worker, never
// in extension storage. A restart invalidates all outstanding save prompts.
const offers = new Map();
const refused = { error: "request" };
const website = (url) => /^https?:\/\//.test(url);

async function ask(request) {
  try {
    return await chrome.runtime.sendNativeMessage("fastwarden", request);
  } catch {
    return { error: "no-app" };
  }
}

async function activeTab() {
  const [tab] = await chrome.tabs.query({ active: true, currentWindow: true });
  return website(tab?.url) ? tab : null;
}

async function fill(tab, login) {
  const result = await ask({ type: "fill", url: tab.url, id: login.id, account: login.account });
  if (result.error) return result;
  const current = await activeTab();
  if (current?.id !== tab.id || current.url !== tab.url) return refused;
  // The receiving content script also checks location.href before filling.
  await chrome.tabs.sendMessage(tab.id, { ...result, type: "fill", url: tab.url }, { frameId: 0 });
  return { ok: true };
}

function show(tabId, offer) {
  // A navigation must not deliver even a login name to a different site.
  const { id, status, name, documentId } = offer;
  chrome.tabs.sendMessage(tabId, { type: "offer", id, status, name }, { documentId }).catch(() => {});
}

async function receive(message, sender) {
  if (sender.id !== chrome.runtime.id) return refused;
  if (!sender.tab && sender.url === chrome.runtime.getURL("popup.html")) {
    const tab = await activeTab();
    if (!tab) return refused;
    if (message.type === "logins") return ask({ type: "logins", url: tab.url });
    if (message.type === "fill") return fill(tab, message.login);
    return refused;
  }

  const { tab, frameId, documentId, url, origin } = sender;
  if (!tab || frameId !== 0 || !documentId || !website(url) || new URL(url).origin !== origin) return refused;
  const pending = offers.get(tab.id);
  switch (message.type) {
    case "submitted": {
      if (message.url !== url) return refused;
      const { username, password } = message;
      const offer = { id: crypto.randomUUID(), origin, documentId, url, username, password };
      offers.set(tab.id, offer);
      const checked = await ask({ type: "check", url, username, password });
      if (offers.get(tab.id) !== offer) return refused;
      if (checked.status !== "new" && checked.status !== "changed") {
        offers.delete(tab.id);
        return {};
      }
      Object.assign(offer, { status: checked.status, name: checked.name, account: checked.account, item: checked.id });
      show(tab.id, offer);
      return {};
    }
    case "pending":
      if (pending && pending.origin === origin) {
        pending.documentId = documentId;
        if (pending.status) show(tab.id, pending);
      } else {
        offers.delete(tab.id);
      }
      return {};
    case "answer":
      if (!pending?.status || pending.id !== message.id || pending.origin !== origin || pending.documentId !== documentId) {
        return { error: "request", message: "That offer is gone. Submit the login again." };
      }
      offers.delete(tab.id);
      if (message.save !== true) return {};
      return ask({
        type: "save", url: pending.url, username: pending.username, password: pending.password,
        account: pending.account, id: pending.item,
      });
    default:
      return refused;
  }
}

// Keep the response channel open on MV3 versions without Promise listeners.
chrome.runtime.onMessage.addListener((message, sender, reply) => {
  receive(message, sender).then(reply, () => reply(refused));
  return true;
});
chrome.tabs.onUpdated.addListener((tabId, change, tab) => {
  const pending = offers.get(tabId);
  if (!pending || (change.url === undefined && change.status === undefined)) return;
  // Tab updates track the main frame even when no content script runs.
  // Without host access Chrome omits the destination URL; fail closed.
  const url = change.url ?? tab.url;
  if (!website(url) || new URL(url).origin !== pending.origin) offers.delete(tabId);
});
chrome.tabs.onRemoved.addListener((tabId) => offers.delete(tabId));
chrome.commands.onCommand.addListener(async (command) => {
  if (command !== "fill") return;
  const tab = await activeTab();
  if (!tab) return;
  const found = await ask({ type: "logins", url: tab.url });
  if (found.logins?.length === 1) {
    await fill(tab, found.logins[0]).catch(() => {});
  } else {
    await chrome.action.openPopup().catch(() => {});
  }
});
