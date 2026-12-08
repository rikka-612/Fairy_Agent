import assert from "node:assert/strict";
import { readFileSync } from "node:fs";
import { test } from "node:test";
import vm from "node:vm";

const extension = new URL("../../browser-extension/", import.meta.url);
const content = readFileSync(new URL("content.js", extension), "utf8");
const background = readFileSync(new URL("background.js", extension), "utf8");

function listener() {
  return { addListener(callback) { this.callback = callback; } };
}

test("the recorder never reads protected input values, including during a buffered fill", () => {
  class Element {
    style = {};
    localName = "input";
    tagName = "INPUT";
    type = "text";
    get value() { throw new Error("protected input value was read"); }
    matches(selector) {
      if (selector.startsWith("input:not(")) return true;
      if (!selector.includes('input[type="password" i]')) return false;
      return this.type === "password"
        || /password|cc-/.test(this.autocomplete ?? "")
        || this.autocomplete === "one-time-code";
    }
    attachShadow() { return new Element(); }
    setAttribute() {}
    append() {}
    addEventListener() {}
    remove() {}
  }
  const events = new Map();
  const onMessage = listener();
  const sent = [];
  const document = {
    documentElement: new Element(),
    createElement: () => new Element(),
    querySelectorAll: () => [],
    addEventListener: (type, callback) => events.set(type, callback),
  };
  vm.runInNewContext(content, {
    Element, document, CSS: { escape: String },
    window: { addEventListener() {} },
    chrome: { runtime: { id: "test", onMessage, sendMessage: async message => { sent.push(message); } } },
  });
  const start = id => onMessage.callback({ type: "start_record", recordingId: id, count: 0 }, { id: "test" }, () => {});
  const type = field => events.get("input")({ type: "input", isTrusted: true, composedPath: () => [field] });
  for (const attributes of [
    { type: "password" },
    { autocomplete: "section-account current-password" },
    { autocomplete: "cc-number" },
    { autocomplete: "one-time-code" },
  ]) {
    start(String(sent.length));
    type(Object.assign(new Element(), attributes));
    assert.equal(sent.at(-1).step.op, "wait_for_login");
    assert.deepEqual(Object.keys(sent.at(-1).step), ["op"]);
  }
  start("buffered");
  const changingField = new Element();
  type(changingField);
  changingField.type = "password";
  events.get("focusout")();
  assert.equal(sent.at(-1).step.op, "wait_for_login");
  assert.deepEqual(Object.keys(sent.at(-1).step), ["op"]);
  assert.equal(sent.length, 5);
});

function bridgeFixture() {
  const actions = [];
  const state = { url: "https://corp.example/reports", status: "complete", document: "document" };
  const response = { value: { ok: true }, failure: null };
  const chrome = {
    storage: { local: { setAccessLevel: async () => {}, get: async () => ({}) } },
    alarms: { create: async () => {}, onAlarm: listener() },
    runtime: { onStartup: listener(), onInstalled: listener(), onMessage: listener() },
    permissions: { contains: async () => true, onAdded: { addListener() {} } },
    downloads: { onCreated: listener() },
    webNavigation: { onCompleted: listener(), getAllFrames: async () => [] },
    debugger: { attach: async () => {}, detach: async () => {}, sendCommand: async () => ({}), onDetach: listener(), onEvent: listener() },
    scripting: { executeScript: async options => {
      actions.push(options.files ? "inject" : options.world === "MAIN" ? "shim" : "guard");
      return [{ result: true, documentId: state.document }];
    } },
    windows: { get: async () => ({ id: 1, state: "normal" }), update: async () => {} },
    tabs: {
      onUpdated: listener(), onRemoved: listener(), onCreated: listener(), onActivated: listener(),
      create: async options => { actions.push({ ...options }); return { id: 42 }; },
      get: async () => ({ id: 42, windowId: 1, url: state.url, status: state.status }),
      update: async (_id, options) => {
        if (options.url) {
          actions.push({ navigate: options.url });
          state.url = options.url;
        }
      },
      sendMessage: async (_id, message, options) => {
        // Like Chrome: a message bound to a document that is gone cannot be delivered.
        if (options?.documentId !== state.document) throw new Error("No document with this id");
        actions.push(message.type);
        if (response.failure) throw response.failure;
        return typeof response.value === "function" ? response.value(message) : response.value;
      },
      remove: async () => { actions.push("remove"); },
    },
  };
  const context = vm.createContext({ chrome, URL, URLSearchParams, navigator: { userAgent: "Chromium" }, setTimeout });
  vm.runInContext(background, context);
  vm.runInContext("socket = {}; connected = true;", context);
  const command = message => {
    context.input = message;
    return vm.runInContext("command(input, socket)", context);
  };
  return { actions, state, response, command };
}

test("replay owns its tab and refuses disallowed redirects before script injection", async () => {
  const { actions, state, command } = bridgeFixture();
  await assert.rejects(command({
    type: "open_tab", runId: "run", url: "https://evil-corp.example/", allowedDomains: ["corp.example"],
  }), /授权/);
  assert.equal(actions.length, 0);
  await command({
    type: "open_tab", runId: "run", url: "https://corp.example/reports", allowedDomains: ["corp.example"],
  });
  assert.deepEqual(actions[0], { url: "https://corp.example/reports", active: true });
  state.url = "https://corp.example.attacker.test/";
  await assert.rejects(command({ type: "dom_snapshot", runId: "run", tabId: 42 }), /授权/);
  await assert.rejects(command({ type: "run_step", runId: "run", tabId: 99, step: { op: "click" } }), /关闭/);
  assert.equal(actions.length, 1);
  await command({ type: "close_tab", runId: "run", tabId: 42 });
  assert.equal(actions[1], "remove");
});

test("an unacknowledged click is never retried after a document transition", async () => {
  const { actions, response, command } = bridgeFixture();
  await command({
    type: "open_tab", runId: "run", url: "https://corp.example/reports", allowedDomains: ["corp.example"],
  });
  response.failure = new Error("document unloaded");
  const result = await command({ type: "run_step", runId: "run", tabId: 42, step: { op: "click" } });
  assert.match(result.error, /无法确认操作结果/);
  assert.deepEqual(actions.slice(1), ["guard", "shim", "inject", "run_step"]);
});

test("a reload back to the same URL rebinds the next step to the new document", async () => {
  const { actions, state, command } = bridgeFixture();
  await command({
    type: "open_tab", runId: "run", url: "https://corp.example/reports", allowedDomains: ["corp.example"],
  });
  assert.equal((await command({ type: "run_step", runId: "run", tabId: 42, step: { op: "click" } })).ok, true);
  // The click posted a form that reloaded the same address: same URL, new document.
  state.document = "document-after-post";
  const result = await command({ type: "run_step", runId: "run", tabId: 42, step: { op: "click" } });
  assert.equal(result.ok, true, result.error);
  const count = name => actions.filter(action => action === name).length;
  assert.equal(count("inject"), 2, JSON.stringify(actions));
  assert.equal(count("run_step"), 2);
  // A step on an unchanged document does not inject again.
  await command({ type: "run_step", runId: "run", tabId: 42, step: { op: "click" } });
  assert.equal(count("inject"), 2, JSON.stringify(actions));
  assert.equal(count("run_step"), 3);
});

test("a login wait opens the signed-in landing page instead of the recorded login page", async () => {
  const { actions, state, response, command } = bridgeFixture();
  await command({
    type: "open_tab", runId: "run", url: "https://corp.example/reports", allowedDomains: ["corp.example"],
  });
  // Already signed in: no login form anywhere, and the landing page has the marker.
  response.value = message => (message.step?.locator ? (state.url.endsWith("/home") ? { ok: true } : { code: "locator_missing" }) : { ok: true });
  const result = await command({ type: "run_step", runId: "run", tabId: 42, step: {
    op: "wait_for_login", readyUrl: "https://corp.example/home", loginUrl: "https://corp.example/login",
    readySelector: { id: "dashboard" }, autoWaitMs: 4000, timeoutMs: 8000,
  } });
  assert.equal(result.ok, true, result.error);
  const navigations = actions.filter(action => action.navigate).map(action => action.navigate);
  assert.deepEqual(navigations, ["https://corp.example/home"]);
});

test("a control covered for the whole timeout stays untouched", async () => {
  const { actions, response, command } = bridgeFixture();
  await command({
    type: "open_tab", runId: "run", url: "https://corp.example/reports", allowedDomains: ["corp.example"],
  });
  const attempts = [];
  response.value = message => {
    attempts.push(message.step);
    return message.step.force ? { ok: true } : { code: "not_ready", error: "目标元素被其他内容遮挡" };
  };
  const result = await command({ type: "run_step", runId: "run", tabId: 42, step: { op: "click", timeoutMs: 500 } });
  assert.equal(result.code, "not_ready");
  assert.match(result.error, /遮挡/);
  assert.ok(actions.filter(action => action === "run_step").length >= 2);
  assert.ok(attempts.every(step => !step.force));
});
