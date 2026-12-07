// End-to-end harness for browser workflows: real Chrome with the Fairy extension,
// a stand-in for Fairy's bridge, trusted user input through DevTools, and the real
// Rust compiler. See run.mjs.
import { spawn, execFileSync } from "node:child_process";
import { createHash, randomUUID } from "node:crypto";
import { cpSync, existsSync, mkdirSync, readFileSync, rmSync, writeFileSync } from "node:fs";
import http from "node:http";
import { basename, join } from "node:path";

export const pause = ms => new Promise(resolve => setTimeout(resolve, ms));

export async function until(check, timeout = 10000, every = 100, what = "condition") {
  const deadline = Date.now() + timeout;
  for (;;) {
    const value = await check();
    if (value) return value;
    if (Date.now() > deadline) throw new Error(`timed out waiting for ${what}`);
    await pause(every);
  }
}

// ---------------------------------------------------------------- Chrome

const CHROME = process.env.CHROME_PATH || "/Applications/Google Chrome.app/Contents/MacOS/Google Chrome";

export async function launchChrome(work, extensionSource) {
  const ext = join(work, "extension");
  const profile = join(work, "profile");
  rmSync(work, { recursive: true, force: true });
  mkdirSync(work, { recursive: true });
  cpSync(extensionSource, ext, { recursive: true });
  // Pre-grant the fixture origin; in real use the user grants it from the popup.
  const manifest = JSON.parse(readFileSync(join(ext, "manifest.json"), "utf8"));
  // localhost is another site (cross-origin iframes); [::1] stays unauthorized.
  manifest.host_permissions = ["http://127.0.0.1/*", "http://localhost/*"];
  writeFileSync(join(ext, "manifest.json"), JSON.stringify(manifest, null, 2));
  const proc = spawn(CHROME, [
    process.env.HEADFUL ? "--no-startup-window" : "--headless=new",
    "--remote-debugging-port=0", `--user-data-dir=${profile}`,
    `--load-extension=${ext}`, `--disable-extensions-except=${ext}`,
    "--no-first-run", "--no-default-browser-check", "--window-size=1280,900", "about:blank",
  ], { stdio: "ignore" });
  const portFile = join(profile, "DevToolsActivePort");
  const [port, path] = await until(() => existsSync(portFile)
    && readFileSync(portFile, "utf8").split("\n").filter(Boolean).length >= 2
    && readFileSync(portFile, "utf8").split("\n"), 15000, 100, "Chrome DevTools port");
  const cdp = await Cdp.connect(`ws://127.0.0.1:${port.trim()}${path.trim()}`);
  return { proc, cdp, close: () => { try { proc.kill("SIGKILL"); } catch {} } };
}

export class Cdp {
  static async connect(url) {
    const cdp = new Cdp();
    cdp.ws = new WebSocket(url);
    cdp.next = 1;
    cdp.pending = new Map();
    cdp.listeners = [];
    cdp.ws.onmessage = ({ data }) => {
      const message = JSON.parse(data);
      if (message.id && cdp.pending.has(message.id)) {
        const { resolve, reject, method } = cdp.pending.get(message.id);
        cdp.pending.delete(message.id);
        if (message.error) reject(new Error(`${method}: ${message.error.message}`));
        else resolve(message.result);
      } else if (message.method) {
        for (const listener of cdp.listeners) listener(message);
      }
    };
    await new Promise((resolve, reject) => { cdp.ws.onopen = resolve; cdp.ws.onerror = reject; });
    return cdp;
  }

  send(method, params = {}, sessionId) {
    const id = this.next++;
    this.ws.send(JSON.stringify({ id, method, params, sessionId }));
    return new Promise((resolve, reject) => this.pending.set(id, { resolve, reject, method }));
  }

  on(listener) { this.listeners.push(listener); }
}

// A page as the user sees it: trusted mouse and keyboard input via DevTools.
export class Page {
  constructor(cdp, targetId, sessionId) { Object.assign(this, { cdp, targetId, sessionId }); }

  static async attach(cdp, targetId) {
    const { sessionId } = await cdp.send("Target.attachToTarget", { targetId, flatten: true });
    const page = new Page(cdp, targetId, sessionId);
    // The demonstrating user answers native dialogs with OK.
    page.dialogs = [];
    cdp.on(message => {
      if (message.sessionId !== sessionId || message.method !== "Page.javascriptDialogOpening") return;
      page.dialogs.push(message.params);
      void cdp.send("Page.handleJavaScriptDialog", { accept: true, promptText: page.promptText }, sessionId).catch(() => {});
    });
    await page.send("Page.enable");
    await page.send("Runtime.enable");
    return page;
  }

  static async open(cdp, url) {
    const { targetId } = await cdp.send("Target.createTarget", { url });
    await cdp.send("Target.activateTarget", { targetId });
    const page = await Page.attach(cdp, targetId);
    await page.waitLoaded();
    return page;
  }

  send(method, params) { return this.cdp.send(method, params, this.sessionId); }

  async eval(expression) {
    const result = await this.send("Runtime.evaluate", { expression, returnByValue: true, awaitPromise: true });
    if (result.exceptionDetails) throw new Error(`page script failed: ${result.exceptionDetails.exception?.description || result.exceptionDetails.text}`);
    return result.result.value;
  }

  url() { return this.eval("location.href"); }

  waitLoaded(timeout = 15000) {
    // A new tab starts on about:blank, which is already "complete".
    return until(() => this.eval("location.href !== 'about:blank' && document.readyState === 'complete'").catch(() => false), timeout, 100, "page load");
  }

  waitFor(expression, timeout = 10000) {
    return until(() => this.eval(expression).catch(() => false), timeout, 100, expression);
  }

  // `find` is a JS expression yielding the element; it may reach into shadow roots.
  async point(find) {
    const box = await until(() => this.eval(`(() => {
      const el = ${find};
      if (!el) return null;
      el.scrollIntoView({ block: "center", inline: "center" });
      const r = el.getBoundingClientRect();
      if (!r.width || !r.height) return null;
      let x = r.left + r.width / 2, y = r.top + r.height / 2;
      // Inside an iframe: add each frame's position in its parent.
      for (let w = el.ownerDocument.defaultView; w.frameElement; w = w.parent) {
        const f = w.frameElement.getBoundingClientRect();
        x += f.left + w.frameElement.clientLeft; y += f.top + w.frameElement.clientTop;
      }
      return { x, y };
    })()`).catch(() => null), 10000, 100, find);
    return box;
  }

  async click(find, modifiers = 0) {
    const { x, y } = await this.point(find);
    await this.send("Input.dispatchMouseEvent", { type: "mouseMoved", x, y, modifiers });
    await this.send("Input.dispatchMouseEvent", { type: "mousePressed", x, y, button: "left", clickCount: 1, modifiers });
    await this.send("Input.dispatchMouseEvent", { type: "mouseReleased", x, y, button: "left", clickCount: 1, modifiers });
    await pause(250);
  }

  // Replace a field's content the way a person does: select it, then type.
  async retype(find, text) {
    await this.click(find);
    await this.eval(`(${find}).select()`);
    await this.send("Input.insertText", { text });
    await pause(150);
  }

  async type(find, text) {
    await this.click(find);
    for (const chunk of text.match(/.{1,3}/gs) || []) {
      await this.send("Input.insertText", { text: chunk });
      await pause(30);
    }
    await pause(150);
  }

  async scrollBy(dy) {
    await this.send("Input.dispatchMouseEvent", { type: "mouseWheel", x: 400, y: 400, deltaX: 0, deltaY: dy });
    await pause(400);
  }

  async press(key = "Enter") {
    const text = key === "Enter" ? "\r" : undefined;
    const codes = { Enter: 13, ArrowDown: 40, ArrowUp: 38, Tab: 9, Escape: 27 };
    const base = { key, code: key, windowsVirtualKeyCode: codes[key] ?? 0, nativeVirtualKeyCode: codes[key] ?? 0 };
    await this.send("Input.dispatchKeyEvent", { type: text ? "keyDown" : "rawKeyDown", ...base, text });
    await this.send("Input.dispatchKeyEvent", { type: "keyUp", ...base });
    await pause(300);
  }

  // Choose a file in a file input, as the system file dialog would.
  async chooseFile(find, path) {
    const { result } = await this.send("Runtime.evaluate", { expression: find });
    await this.send("DOM.setFileInputFiles", { files: [path], objectId: result.objectId });
    await pause(300);
  }

  // Click something that opens the system file chooser, and pick `path` in it.
  async chooseVia(find, path) {
    await this.send("Page.setInterceptFileChooserDialog", { enabled: true });
    const opened = new Promise(resolve => this.cdp.on(message => {
      if (message.sessionId === this.sessionId && message.method === "Page.fileChooserOpened") resolve(message.params);
    }));
    await this.click(find);
    const { backendNodeId } = await opened;
    await this.send("DOM.setFileInputFiles", { files: [path], backendNodeId });
    await this.send("Page.setInterceptFileChooserDialog", { enabled: false });
    await pause(300);
  }

  // Drag a file from the desktop onto an element.
  async dropFile(find, path) {
    const { x, y } = await this.point(find);
    const data = { items: [], files: [path], dragOperationsMask: 1 };
    for (const type of ["dragEnter", "dragOver", "drop"]) await this.send("Input.dispatchDragEvent", { type, x, y, data });
    await pause(300);
  }

  // Character keys one by one (type-ahead in a focused <select>, for example).
  async keys(text) {
    for (const ch of text) {
      const digit = /\d/.test(ch);
      const code = digit ? 48 + Number(ch) : /[a-z]/i.test(ch) ? ch.toUpperCase().charCodeAt(0) : 0;
      const ids = { windowsVirtualKeyCode: code, nativeVirtualKeyCode: code, code: digit ? `Digit${ch}` : undefined };
      await this.send("Input.dispatchKeyEvent", { type: "keyDown", key: ch, text: ch, unmodifiedText: ch, ...ids });
      await this.send("Input.dispatchKeyEvent", { type: "keyUp", key: ch, ...ids });
      await pause(40);
    }
    await pause(200);
  }

  close() { return this.cdp.send("Target.closeTarget", { targetId: this.targetId }).catch(() => {}); }
}

// ---------------------------------------------------------------- Fake Fairy bridge

// Speaks the extension's side of Fairy's loopback WebSocket protocol.
export async function startBridge() {
  const server = http.createServer();
  const bridge = { socket: null, next: 1, pending: new Map(), messages: [], handlers: new Map() };
  server.on("upgrade", (request, socket) => {
    const accept = createHash("sha1").update(request.headers["sec-websocket-key"] + "258EAFA5-E914-47DA-95CA-C5AB0DC85B11").digest("base64");
    socket.write(`HTTP/1.1 101 Switching Protocols\r\nUpgrade: websocket\r\nConnection: Upgrade\r\nSec-WebSocket-Accept: ${accept}\r\n\r\n`);
    let buffer = Buffer.alloc(0);
    socket.on("data", chunk => {
      buffer = Buffer.concat([buffer, chunk]);
      for (;;) {
        if (buffer.length < 2) return;
        let length = buffer[1] & 0x7f;
        let offset = 2;
        if (length === 126) { if (buffer.length < 4) return; length = buffer.readUInt16BE(2); offset = 4; }
        else if (length === 127) { if (buffer.length < 10) return; length = Number(buffer.readBigUInt64BE(2)); offset = 10; }
        if (buffer.length < offset + 4 + length) return;
        const mask = buffer.subarray(offset, offset + 4);
        const payload = Buffer.from(buffer.subarray(offset + 4, offset + 4 + length));
        for (let i = 0; i < payload.length; i++) payload[i] ^= mask[i % 4];
        const opcode = buffer[0] & 0x0f;
        buffer = buffer.subarray(offset + 4 + length);
        if (opcode === 8) { socket.end(); return; }
        if (opcode === 1) receive(socket, JSON.parse(payload.toString("utf8")));
      }
    });
    socket.on("close", () => { if (bridge.socket === socket) bridge.socket = null; });
    socket.on("error", () => {});
  });
  const send = (socket, message) => {
    const payload = Buffer.from(JSON.stringify(message));
    const header = payload.length < 126 ? Buffer.from([0x81, payload.length])
      : payload.length < 65536 ? Buffer.from([0x81, 126, payload.length >> 8, payload.length & 0xff])
        : Buffer.concat([Buffer.from([0x81, 127]), (() => { const b = Buffer.alloc(8); b.writeBigUInt64BE(BigInt(payload.length)); return b; })()]);
    socket.write(Buffer.concat([header, payload]));
  };
  function receive(socket, message) {
    if (message.type === "hello" || message.type === "pair") {
      bridge.socket = socket;
      send(socket, message.type === "pair" ? { type: "paired", token: "e2e" } : { type: "ready" });
      return;
    }
    if (message.type === "ping") return send(socket, { type: "pong" });
    if (message.type === "response") {
      const pending = bridge.pending.get(message.requestId);
      if (pending) { bridge.pending.delete(message.requestId); pending(message); }
      return;
    }
    bridge.messages.push(message);
    bridge.handlers.get(message.type)?.(message);
  }
  await new Promise(resolve => server.listen(0, "127.0.0.1", resolve));
  bridge.port = server.address().port;
  bridge.request = (message, timeout = 60000) => new Promise((resolve, reject) => {
    if (!bridge.socket) return reject(new Error("extension not connected"));
    const requestId = bridge.next++;
    const timer = setTimeout(() => { bridge.pending.delete(requestId); reject(new Error(`bridge request ${message.type} timed out`)); }, timeout);
    bridge.pending.set(requestId, response => { clearTimeout(timer); resolve(response); });
    send(bridge.socket, { ...message, requestId });
  });
  bridge.on = (type, handler) => bridge.handlers.set(type, handler);
  bridge.close = () => { bridge.socket?.destroy(); server.close(); };
  return bridge;
}

// Point the loaded extension at the bridge, as pairing would.
export async function pairExtension(cdp, bridge) {
  const worker = await until(async () => {
    const { targetInfos } = await cdp.send("Target.getTargets");
    return targetInfos.find(t => t.type === "service_worker" && t.url.endsWith("/background.js"));
  }, 15000, 200, "extension service worker");
  const sw = await Page.attach(cdp, worker.targetId).catch(async () => {
    const { sessionId } = await cdp.send("Target.attachToTarget", { targetId: worker.targetId, flatten: true });
    return new Page(cdp, worker.targetId, sessionId);
  });
  await until(() => sw.eval(`typeof chrome.storage?.local === "object" && typeof connect === "function"`).catch(() => false), 15000, 200, "extension APIs in the worker");
  await sw.eval(`chrome.storage.local.set({ token: "e2e", port: ${bridge.port} }).then(() => { clearTimeout(retryTimer); connect(); true; })`);
  await until(() => bridge.socket, 15000, 100, "extension to connect");
  return sw;
}

// ---------------------------------------------------------------- Recording

export async function record(env, startUrl, demonstrate, { waitLoad = true } = {}) {
  const { cdp, bridge } = env;
  let page;
  if (waitLoad) page = await Page.open(cdp, startUrl);
  else {
    const { targetId } = await cdp.send("Target.createTarget", { url: startUrl });
    await cdp.send("Target.activateTarget", { targetId });
    page = await Page.attach(cdp, targetId);
    await page.waitFor("document.readyState !== 'loading'");
  }
  const before = bridge.messages.length;
  const started = await bridge.request({ type: "start_record", recordingId: randomUUID().replace(/-/g, "").slice(0, 24) });
  if (started.error) throw new Error(`start_record: ${started.error}`);
  const recordingId = bridge.messages.slice(before).find(m => m.type === "record_started")?.recordingId;
  if (!recordingId) throw new Error("extension did not start recording");
  await pause(400);
  await demonstrate(page);
  await pause(500);
  const stopped = await bridge.request({ type: "stop_record", recordingId });
  if (!stopped.saved) throw new Error("recording was not saved");
  await until(() => bridge.messages.slice(before).some(m => m.type === "record_finished" && m.recordingId === recordingId), 5000, 50, "record_finished");
  await page.close();
  return bridge.messages.slice(before).filter(m => m.recordingId === recordingId);
}

let testBinary;
function runCompiler(work, payload) {
  if (!testBinary) testBinary = process.env.FAIRY_TEST_BINARY;
  const input = join(work, `trace-${randomUUID()}.json`);
  const output = input.replace("trace-", "compiled-");
  writeFileSync(input, JSON.stringify(payload));
  execFileSync(testBinary, ["workflows::tests::e2e_compile_trace", "--ignored", "--exact", "--quiet"], {
    env: { ...process.env, FAIRY_E2E_TRACE: input, FAIRY_E2E_OUT: output }, stdio: "ignore",
  });
  return JSON.parse(readFileSync(output, "utf8"));
}

// Stand-in for the compile model, which the tests do not call: approval before steps
// whose label reads as paying, ordering, deleting or sending, before steps the page
// itself asked to confirm, and before Enter in a multi-line field; clicks labelled
// as signing in are login steps. Rules like these live only here, in test code.
export function standInModel(trace) {
  const acting = event => ["click", "press", "submit"].includes(event.op);
  const outward = /付款|支付|购买|下单|删除|转账|发布|发送|\b(pay|buy|order|delete|transfer|publish|send)\b/i;
  return {
    checkpoints: trace.filter(e => acting(e) && (outward.test(e.label) || e.dialogConfirmed || (e.op === "press" && e.multiline)))
      .map(e => ({ index: e.index, message: `${e.label}` })),
    login: trace.filter(e => acting(e) && /登录|登入|sign ?in|log ?in/i.test(e.label)).map(e => e.index),
    // Amount- and date-like fields come from the first uploaded document.
    fromFile: (() => {
      const upload = trace.find(e => e.op === "upload");
      return upload ? trace.filter(e => ["fill", "select"].includes(e.op) && /金额|日期|发票号|税额/.test(e.label))
        .map(e => ({ index: e.index, file: upload.index })) : [];
    })(),
    submit: trace.filter(e => acting(e) && /提交|submit/i.test(e.label)).at(-1)?.index,
  };
}

export function compile(work, messages, { goal = "", plan = null, params = null } = {}) {
  const payload = { name: "e2e", goal, messages, params };
  const first = runCompiler(work, { ...payload, plan });
  if (!first.trace) return first;
  const model = standInModel(first.trace);
  return runCompiler(work, { ...payload, plan: { ...model, ...(plan || {}), checkpoints: [...model.checkpoints, ...(plan?.checkpoints || [])] } });
}

// ---------------------------------------------------------------- Replay

const healable = new Set(["click", "fill", "select", "press"]);

// Mirrors ActiveRun::execute in workflows.rs, with every confirmation approved and
// without the model-based locator repair (reported instead).
export async function replay(env, compiled, { onLoginNeeded } = {}) {
  const { bridge } = env;
  if (compiled.error && !compiled.steps) throw new Error(`compile failed: ${compiled.error}`);
  const { workflow, steps } = compiled;
  const report = { approvals: [], skipped: [], needsRepair: [], outputs: [], downloads: [], loginPrompts: 0 };
  const runId = randomUUID().replace(/-/g, "").slice(0, 24);
  bridge.on("login_needed", message => {
    if (message.runId !== runId) return;
    report.loginPrompts++;
    void onLoginNeeded?.(report.tabId);
  });
  const opened = await bridge.request({ type: "open_tab", runId, url: steps[0].url, allowedDomains: workflow.allowed_domains }, 10000);
  if (opened.error) throw new Error(`open_tab: ${opened.error}`);
  report.tabId = opened.tabId;
  let approved = false;
  let uploadsApproved = false;
  try {
    for (let index = 1; index < steps.length; index++) {
      const step = steps[index];
      if (step.op === "checkpoint" && steps[index + 1]?.op === "upload" && uploadsApproved) {
        // As ActiveRun::execute does: the first upload approval lists every file.
        approved = true;
        continue;
      }
      if (step.op === "checkpoint") {
        if (steps[index + 1]?.op === "upload") uploadsApproved = true;
        report.approvals.push(step.message);
        approved = true;
        continue;
      }
      // As ActiveRun::step does: an upload carries the files' bytes, not their paths.
      const sent = step.op !== "upload" ? step : {
        ...step, value: undefined,
        files: [].concat(step.value).map(path => ({
          name: basename(path), type: path.endsWith(".pdf") ? "application/pdf" : "application/octet-stream",
          data: readFileSync(path).toString("base64"),
        })),
      };
      const run = ok => bridge.request({ type: "run_step", runId, tabId: opened.tabId, step: sent, approved: ok }, 120000);
      const wasApproved = approved;
      approved = false;
      const stepStart = Date.now();
      let response = await run(wasApproved);
      if (process.env.STEP_TIMING) console.log("STEP", index + 1, step.op, Date.now() - stepStart, JSON.stringify(response).slice(0, 160));
      for (let tries = 0; response.code === "login_required" && tries < 3; tries++) {
        const recovered = await bridge.request({ type: "recover_login", runId, tabId: opened.tabId, url: step.url }, 605000);
        if (!recovered.ok) throw new Error(`login recovery failed: ${recovered.error}`);
        response = await run(wasApproved);
      }
      if (response.code === "approval_required" && !wasApproved) {
        report.approvals.push(`（运行时）${response.label}`);
        response = await run(true);
      }
      if (response.code === "label_changed") {
        // Fairy asks the model here; the tests count it and go on as "same action".
        report.relabelled = (report.relabelled || 0) + 1;
        response = await bridge.request({ type: "run_step", runId, tabId: opened.tabId, step: { ...sent, labelAccepted: true }, approved: true }, 70000);
      }
      if (healable.has(step.op) && response.code === "locator_missing") {
        if (step.optional) { report.skipped.push(index + 1); continue; }
        report.needsRepair.push(index + 1);
        throw new Error(`step ${index + 1} (${step.op}) needs model repair: ${JSON.stringify(step.locator)}`);
      }
      if (response.error || response.ok !== true) throw new Error(`step ${index + 1} (${step.op}) failed: ${response.error || JSON.stringify(response)}`);
      if (response.output) report.outputs.push(response.output);
      if (response.download) report.downloads.push(response.download);
    }
    return report;
  } finally {
    bridge.handlers.delete("login_needed");
    await bridge.request({ type: "close_tab", runId, tabId: opened.tabId }).catch(() => {});
  }
}

// The replay tab as a DevTools page, to look at or act in it as the user.
export async function pageForUrl(cdp, matches) {
  const target = await until(async () => {
    const { targetInfos } = await cdp.send("Target.getTargets");
    return targetInfos.find(t => t.type === "page" && matches(t.url));
  }, 10000, 100, "replay tab");
  return Page.attach(cdp, target.targetId);
}
