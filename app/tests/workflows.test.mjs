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
  const state = { url: "https://corp.example/reports", status: "complete" };
  const response = { value: { ok: true }, failure: null };
  const chrome = {
    storage: { local: { setAccessLevel: async () => {}, get: async () => ({}) } },
    alarms: { create: async () => {}, onAlarm: listener() },
    runtime: { onStartup: listener(), onInstalled: listener(), onMessage: listener() },
    permissions: { contains: async () => true },
    downloads: { onCreated: listener() },
    scripting: { executeScript: async options => {
      actions.push(options.files ? "inject" : "guard");
      return [{ result: true, documentId: "document" }];
    } },
    tabs: {
      onUpdated: listener(), onRemoved: listener(),
      create: async options => { actions.push({ ...options }); return { id: 42 }; },
      get: async () => ({ id: 42, ...state }),
      sendMessage: async (_id, message) => {
        actions.push(message.type);
        if (response.failure) throw response.failure;
        return response.value;
      },
      remove: async () => { actions.push("remove"); },
    },
  };
  const context = vm.createContext({ chrome, URL, navigator: { userAgent: "Chromium" }, setTimeout });
  vm.runInContext(background, context);
  vm.runInContext("socket = {}; connected = true;", context);
  const command = message => {
    context.input = message;
    return vm.runInContext("command(input, socket)", context);
  };
  return { actions, state, response, command };
}

test("replay owns a background tab and refuses disallowed redirects before script injection", async () => {
  const { actions, state, command } = bridgeFixture();
  await assert.rejects(command({
    type: "open_tab", runId: "run", url: "https://evil-corp.example/", allowedDomains: ["corp.example"],
  }), /授权/);
  assert.equal(actions.length, 0);
  await command({
    type: "open_tab", runId: "run", url: "https://corp.example/reports", allowedDomains: ["corp.example"],
  });
  assert.deepEqual(actions[0], { url: "https://corp.example/reports", active: false });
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
  assert.deepEqual(actions.slice(1), ["guard", "inject", "run_step"]);
});
