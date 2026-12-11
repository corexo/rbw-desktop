// Talks to the Fastwarden app through native messaging, for the popup, the
// shortcut and the pages' content script. Secrets pass through here only on
// their way into a page.

const HOST = "fastwarden";

// Logins sent on a page, waiting for the user to save them or not, by tab.
const offers = new Map();

async function ask(request) {
  try {
    return await browser.runtime.sendNativeMessage(HOST, request);
  } catch (error) {
    return { error: "no-app", message: String(error) };
  }
}

async function activeTab() {
  const [tab] = await browser.tabs.query({ active: true, currentWindow: true });
  return tab;
}

// Fills the login into the tab's page itself, not its frames, which may
// be other sites. The app checks the login is for the page's address; the
// page checks it is still there, should the tab have moved on meanwhile.
async function fill(tab, login) {
  const filled = await ask({ type: "fill", account: login.account, id: login.id, url: tab.url });
  if (filled.error) return filled;
  await browser.tabs.sendMessage(tab.id, { type: "fill", url: tab.url, ...filled }, { frameId: 0 });
  return { ok: true };
}

let nextOffer = 1;

async function offer(tabId) {
  const pending = offers.get(tabId);
  if (pending) {
    browser.tabs
      .sendMessage(tabId, { type: "offer", id: pending.id, status: pending.status, name: pending.name }, { frameId: 0 })
      .catch(() => {});
  }
}

browser.runtime.onMessage.addListener(async (message, sender) => {
  switch (message.type) {
    case "logins": {
      const tab = await activeTab();
      return { tab: tab.id, ...(await ask({ type: "logins", url: tab.url })) };
    }
    case "fill":
      return fill(await activeTab(), message.login);
    case "submitted": {
      const tabId = sender.tab.id;
      const checked = await ask({ type: "check", url: message.url, username: message.username, password: message.password });
      if (checked.status === "new" || checked.status === "changed") {
        offers.set(tabId, {
          ...message, id: nextOffer++, status: checked.status, name: checked.name,
          account: checked.account, item: checked.id,
        });
        offer(tabId);
      }
      return checked;
    }
    // Passkeys, for the page itself only, not its frames: the app checks
    // them against the address the browser gives, not one from the page.
    case "passkeys":
    case "passkey-get":
    case "passkey-check":
    case "passkey-create":
      if (sender.frameId !== 0) return { error: "request" };
      return ask({ ...message, url: sender.url });
    case "hello":
      return ask({ type: "hello" });
    // The page asks again once it has loaded, after the form sent it away.
    case "pending":
      offer(sender.tab.id);
      return {};
    // Only the offer shown, answered from its own site, saves.
    case "answer": {
      const pending = offers.get(sender.tab.id);
      if (!pending || pending.id !== message.id || new URL(pending.url).origin !== new URL(sender.url).origin) {
        return { error: "request", message: "That offer is gone." };
      }
      offers.delete(sender.tab.id);
      if (!message.save) return {};
      // a changed password goes into the very login the offer named
      return ask({
        type: "save", url: pending.url, username: pending.username, password: pending.password,
        account: pending.account, id: pending.item,
      });
    }
  }
});

browser.tabs.onRemoved.addListener((tabId) => offers.delete(tabId));

// The shortcut fills the only login for the page, or shows the choice.
browser.commands.onCommand.addListener(async (command) => {
  if (command !== "fill") return;
  const tab = await activeTab();
  const found = await ask({ type: "logins", url: tab.url });
  if (found.logins && found.logins.length === 1) {
    fill(tab, found.logins[0]);
  } else {
    browser.browserAction.openPopup();
  }
});
