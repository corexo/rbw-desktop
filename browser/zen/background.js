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

// Fills the login into the tab's frames: each fills what it has fields for.
async function fill(tab, login) {
  const filled = await ask({ type: "fill", account: login.account, id: login.id });
  if (filled.error) return filled;
  await browser.tabs.sendMessage(tab.id, { type: "fill", ...filled });
  return { ok: true };
}

async function offer(tabId) {
  const pending = offers.get(tabId);
  if (pending) {
    browser.tabs.sendMessage(tabId, { type: "offer", status: pending.status, name: pending.name }).catch(() => {});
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
        offers.set(tabId, { ...message, status: checked.status, name: checked.name });
        offer(tabId);
      }
      return checked;
    }
    // The page asks again once it has loaded, after the form sent it away.
    case "pending":
      offer(sender.tab.id);
      return {};
    case "answer": {
      const pending = offers.get(sender.tab.id);
      offers.delete(sender.tab.id);
      if (!pending || !message.save) return {};
      return ask({ type: "save", url: pending.url, username: pending.username, password: pending.password });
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
