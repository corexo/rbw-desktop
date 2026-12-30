// Synthetic Chrome API only: no installed browser, native process or vault.
import assert from "node:assert/strict";
import { readFileSync } from "node:fs";
import test from "node:test";
import { runInNewContext } from "node:vm";

const worker = readFileSync(new URL("../chromium/worker.js", import.meta.url), "utf8");
const content = readFileSync(new URL("../zen/content.js", import.meta.url), "utf8");
const id = "abcdefghijklmnopabcdefghijklmnop";
const url = "https://login.example.test/sign-in";
const tab = { id: 8, url };
const login = { id: "synthetic", account: "fixture" };
const popup = { id, url: `chrome-extension://${id}/popup.html` };
const page = { id, tab, frameId: 0, documentId: "first", origin: new URL(url).origin, url };
const submitted = { type: "submitted", url, username: "fixture", password: "synthetic" };

function start(native) {
  const requests = [], sent = [], events = {};
  const listener = (name) => ({ addListener(handler) { events[name] = handler; } });
  const chrome = {
    runtime: {
      id, getURL: (file) => `chrome-extension://${id}/${file}`,
      onMessage: listener("message"),
      async sendNativeMessage(host, request) {
        requests.push({ host, ...request });
        return native(request);
      },
    },
    tabs: {
      onUpdated: listener("updated"), onRemoved: listener("removed"), query: async () => [tab],
      async sendMessage(tabId, message, target) { sent.push({ tabId, ...message, ...target }); },
    },
    commands: { onCommand: listener("command") },
    action: { async openPopup() { sent.push({ type: "popup" }); } },
  };
  runInNewContext(worker, { chrome, URL, crypto: { randomUUID: () => "test-offer" } });
  const send = (message, sender = page) => new Promise((resolve) => {
    assert.equal(events.message(message, sender, resolve), true);
  });
  return { requests, sent, events, send };
}

test("popup and shortcut fill only the active main frame", async () => {
  const { requests, sent, events, send } = start(({ type }) =>
    type === "logins" ? { logins: [login] } : { password: "synthetic" });
  assert.equal((await send({ type: "logins" }, popup)).logins[0].id, login.id);
  assert.equal((await send({ type: "fill", login }, popup)).ok, true);
  await events.command("fill");
  assert.deepEqual(requests.map((r) => r.type), ["logins", "fill", "logins", "fill"]);
  assert.ok(requests.every((r) => r.host === "fastwarden" && r.url === url));
  assert.equal(sent.length, 2);
  assert.ok(sent.every((m) => m.tabId === tab.id && m.frameId === 0 && m.url === url && m.password === "synthetic"));
});

test("content scripts cannot list or fill; no iframe, foreign URL or passkey requests", async () => {
  const { requests, send } = start(() => ({}));
  for (const message of [{ type: "logins" }, { type: "fill", login }, { type: "passkeys" }, { ...submitted, url: "https://other.test/" }]) {
    assert.equal((await send(message)).error, "request");
  }
  for (const change of [{ frameId: 1 }, { id: "unknown" }, { origin: "null" }]) {
    assert.equal((await send(submitted, { ...page, ...change })).error, "request");
  }
  assert.equal(requests.length, 0);
});

test("save after same-origin navigation is bound to the new document and consumed once", async () => {
  const { requests, sent, events, send } = start(() => ({ status: "changed", name: "Fixture", ...login }));
  await send(submitted);
  const answer = { type: "answer", id: sent[0].id, save: true };
  assert.equal(sent[0].password, undefined);
  const next = { ...page, documentId: "second", url: `${page.origin}/done` };
  events.updated(tab.id, { url: next.url }, { ...tab, url: next.url });
  await send({ type: "pending" }, next);
  assert.equal(sent[1].documentId, next.documentId);
  assert.equal((await send(answer)).error, "request");
  assert.equal((await send(answer, { ...next, url: "https://other.test/", origin: "https://other.test" })).error, "request");
  await send(answer, next);
  assert.equal((await send(answer, next)).error, "request");
  assert.deepEqual(requests[1], { host: "fastwarden", ...submitted, type: "save", ...login });
  assert.equal(requests.length, 2);
});

test("leaving the origin without a content script invalidates the offer even on return", async () => {
  for (const destination of ["https://other.test/", "about:blank", undefined]) {
    const { events, sent, send } = start(() => ({ status: "new", name: "Fixture" }));
    await send(submitted);
    const change = destination ? { url: destination } : { status: "loading" };
    events.updated(tab.id, change, { id: tab.id, url: destination });
    events.updated(tab.id, { url }, tab);
    await send({ type: "pending" });
    assert.equal(sent.length, 1);
    assert.equal((await send({ type: "answer", id: sent[0].id, save: true })).error, "request");
  }
});

test("a navigation during the native check cannot revive an offer", async () => {
  const { events, sent, send } = start(() => ({ status: "new", name: "Fixture" }));
  const check = send(submitted);
  events.updated(tab.id, { status: "loading" }, { id: tab.id });
  await check;
  assert.equal(sent.length, 0);
});

test("the shared content script coalesces one submission but allows an identical retry", () => {
  const events = {}, messages = [], timers = [];
  const form = {};
  const password = { form, value: submitted.password, getBoundingClientRect: () => ({ width: 10, height: 10 }) };
  const window = {};
  window.top = window;
  runInNewContext(content, {
    window, location: { href: url }, getComputedStyle: () => ({ visibility: "visible" }),
    document: {
      addEventListener(name, handler) { events[name] = handler; },
      querySelectorAll: (selector) => selector === "input[type=password]" ? [password] : [],
    },
    browser: { runtime: { onMessage: { addListener() {} }, sendMessage: (message) => messages.push(message.type) } },
    setTimeout: (callback) => timers.push(callback),
  });
  events.click({ target: { closest: () => ({ type: "submit", form }) } });
  events.submit({ target: form });
  assert.deepEqual(messages, ["pending", "submitted"]);
  timers.forEach((callback) => callback());
  events.submit({ target: form });
  assert.deepEqual(messages, ["pending", "submitted", "submitted"]);
});

test("tab closure and worker restart discard pending offers", async () => {
  const { events, sent, send } = start(() => ({ status: "new", name: "Fixture" }));
  await send(submitted);
  const answer = { type: "answer", id: sent[0].id, save: true };
  events.removed(tab.id);
  assert.equal((await send(answer)).error, "request");
  assert.equal((await start(() => ({})).send(answer)).error, "request");
});

test("unavailable host is reported without leaking raw errors", async () => {
  const { send } = start(() => { throw new Error("fixture"); });
  const result = await send({ type: "logins" }, popup);
  assert.equal(result.error, "no-app");
  assert.equal(result.message, undefined);
});
