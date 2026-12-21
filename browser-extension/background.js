const DEFAULT_PORT = 17923;
const STEP_TIMEOUT_MS = 15000;
const browser = navigator.userAgent.includes("Edg/") ? "edge" : "chrome";
const runs = new Map();
const opening = new Map();
let socket;
let connected = false;
let pairing;
let recording;
let retryTimer;
let retryDelay = 500;
let heartbeat;
let lastMessage = 0;
let error = "";
// What the popup asked for just before requesting a site permission: the permission
// bubble can close the popup, so the step after the grant happens here.
let pendingGrant;
const pause = ms => new Promise(resolve => setTimeout(resolve, ms));

function send(message, ws = socket) {
  if (ws?.readyState !== WebSocket.OPEN) return false;
  ws.send(JSON.stringify(message));
  return true;
}

async function connect() {
  if (socket) return;
  const { token, port = DEFAULT_PORT } = await chrome.storage.local.get(["token", "port"]);
  if (socket || !token && !pairing) return;
  const ws = new WebSocket(`ws://127.0.0.1:${port}/ws`);
  socket = ws;
  ws.onopen = () => {
    lastMessage = Date.now();
    send(pairing ? { type: "pair", code: pairing, browser } : { type: "hello", token, browser }, ws);
    heartbeat = setInterval(() => {
      if (Date.now() - lastMessage > 35000) ws.close();
      else send({ type: "ping" }, ws);
    }, 10000);
  };
  ws.onmessage = async ({ data }) => {
    if (socket !== ws) return;
    lastMessage = Date.now();
    let message;
    try { message = JSON.parse(data); } catch { ws.close(); return; }
    if (message.type === "paired" || message.type === "ready") {
      if (message.type === "paired") {
        await chrome.storage.local.set({ token: message.token });
        pairing = null;
      }
      if (socket !== ws) return;
      connected = true;
      error = "";
      retryDelay = 500;
    } else if (message.type === "auth_error") {
      if (!pairing) await chrome.storage.local.remove("token");
      pairing = null;
      error = message.error;
      ws.close();
    } else if (connected && message.type !== "pong") {
      try {
        const result = await command(message, ws);
        if (message.requestId !== undefined) send({ type: "response", requestId: message.requestId, ...result }, ws);
      } catch (err) {
        if (message.requestId !== undefined) send({ type: "response", requestId: message.requestId, error: err.message }, ws);
      }
    }
  };
  ws.onerror = () => ws.close();
  ws.onclose = () => {
    if (socket !== ws) return;
    socket = undefined;
    connected = false;
    clearInterval(heartbeat);
    if (pairing) {
      pairing = null;
      error = "无法连接 Fairy，请检查端口后重新配对";
    }
    void stopRecording(false);
    for (const pending of opening.values()) pending.cancelled = true;
    for (const run of runs.values()) void closeRun(run);
    clearTimeout(retryTimer);
    retryTimer = setTimeout(connect, retryDelay);
    retryDelay = Math.min(retryDelay * 2, 15000);
  };
}

function scheduleConnection() {
  // Keep the pairing token away from content scripts where the browser supports it.
  // Older Chrome only offers this on storage.session; a missing API must not stop
  // the connection below from starting.
  try {
    chrome.storage.local.setAccessLevel?.({ accessLevel: "TRUSTED_CONTEXTS" })?.catch?.(() => {});
  } catch {}
  void chrome.alarms.create("fairy-reconnect", { periodInMinutes: 0.5 });
  void connect();
}
chrome.alarms.onAlarm.addListener(alarm => { if (alarm.name === "fairy-reconnect") void connect(); });
chrome.runtime.onStartup.addListener(scheduleConnection);
chrome.runtime.onInstalled.addListener(scheduleConnection);

function webUrl(value) {
  try {
    const url = new URL(value);
    if (["http:", "https:"].includes(url.protocol) && !url.username && !url.password) return url;
  } catch {}
  return null;
}

function allowed(value, domains) {
  const url = webUrl(value);
  if (!url) return false;
  const host = url.hostname.toLowerCase().replace(/\.$/, "");
  return domains.some(domain => host === domain || !/^[\d.:]+$/.test(domain) && host.endsWith("." + domain));
}

const permissionFor = url => `${url.protocol}//${url.hostname}/*`;
const hasAccess = url => chrome.permissions.contains({ origins: [permissionFor(url)] });
// A page address as workflows store it: the query is kept (filters, pages, ids
// decide which page it is) but parameters that look like credentials are dropped,
// and so is the fragment.
const SECRET_PARAM = /(token|secret|password|passwd|session|sid|auth|code|ticket|signature|sig|key|nonce|state|credential)/i;
function recordedUrl(url) {
  const query = new URLSearchParams();
  for (const [name, value] of url.searchParams) if (!SECRET_PARAM.test(name)) query.append(name, value);
  const search = query.toString();
  return url.origin + url.pathname + (search ? "?" + search : "");
}

// The page's own world, where native dialogs live. Replay uses the recorded
// confirmation answer and reports prompts that need manual input.
function installDialogShim() {
  if (window.__fairyDialogShim) return;
  window.__fairyDialogShim = true;
  const root = () => document.documentElement;
  const original = { confirm: window.confirm, alert: window.alert, prompt: window.prompt };
  const answer = (type, message, fallback) => {
    const mode = root()?.dataset.fairyDialogs;
    const text = String(message ?? "").slice(0, 200);
    if (mode === "replay") {
      if (type === "alert") return;
      if (type === "prompt" || !root().dataset.fairySeen) {
        root().dataset.fairySeen = JSON.stringify({ type, message: text });
      }
      if (type === "prompt") return null;
      return root().dataset.fairyAnswer === "accept";
    }
    const result = original[type].call(window, message, fallback);
    if (mode === "record" && type === "confirm") {
      window.postMessage({ fairyDialog: { type, accept: result } }, "*");
    }
    return result;
  };
  window.confirm = message => answer("confirm", message);
  window.alert = message => answer("alert", message);
  window.prompt = (message, fallback) => answer("prompt", message, fallback);
  window.addEventListener("beforeunload", event => {
    if (root()?.dataset.fairyDialogs === "replay") event.stopImmediatePropagation();
  }, true);
}

// Resolve the document the tab's main frame shows right now, and make sure the
// content script runs in it. Comparing document IDs (not URLs) catches reloads and
// form posts that come back to the same address with a brand-new document.
async function inject(tabId, expectedUrl, knownDocumentId) {
  // Bind subsequent calls to this document even if a redirect races with injection.
  const [guard] = await chrome.scripting.executeScript({
    target: { tabId },
    func: url => location.href === url,
    args: [expectedUrl],
    injectImmediately: true,
  });
  if (!guard?.result || !guard.documentId) throw new Error("标签页已离开目标网页");
  if (guard.documentId !== knownDocumentId) {
    const target = { tabId, documentIds: [guard.documentId] };
    await chrome.scripting.executeScript({ target, func: installDialogShim, world: "MAIN", injectImmediately: true }).catch(() => {});
    await chrome.scripting.executeScript({ target, files: ["content.js"], injectImmediately: true });
  }
  return guard.documentId;
}

function trace(rec, step) {
  if (rec !== recording || !send({ type: "record_event", recordingId: rec.id, step })) return;
  rec.count++;
}

// While a page is still loading, keep trying to attach: users often act on a page
// long before every image and tracker has finished, and those actions must count.
function retryAttach(rec, tab) {
  if (tab?.status !== "loading" || rec.retry || rec !== recording || rec.stopping) return;
  rec.retry = setTimeout(() => {
    rec.retry = undefined;
    if (rec === recording && !rec.stopping) void queueRecorder(rec);
  }, 250);
}

async function attachRecorder(rec) {
  const tab = await chrome.tabs.get(rec.tabId);
  if (rec !== recording) return;
  if (tab.pendingUrl && tab.pendingUrl !== tab.url) return retryAttach(rec, tab);
  const url = webUrl(tab.url);
  // No web page yet (a new blank tab, a page making a download, a browser page): not
  // a login, just not there yet.
  if (!url) return retryAttach(rec, tab);
  if (!await hasAccess(url)) {
    // A site the extension may not read: usually a sign-in page on another domain.
    // Recording resumes on the next site it may read; tell the user why it paused.
    if (!rec.unavailable) {
      trace(rec, { op: "wait_for_login" });
      send({ type: "record_paused", recordingId: rec.id, host: url.hostname });
      await chrome.action.setBadgeText({ text: "||" });
    }
    rec.unavailable = true;
    return;
  }
  if (rec !== recording) return;
  if (rec.unavailable) await chrome.action.setBadgeText({ text: "REC" });
  rec.unavailable = false;
  const path = recordedUrl(url);
  if (rec.path !== path) {
    // Navigation shortly after an action was caused by it (links, buttons wired to
    // location.href, selects that reload): replay waits for it instead of forcing it.
    // The site moved on by itself right after the last page loaded, with nothing done
    // in between (a redirect, an app routing to its start page).
    const redirect = !!rec.navigatedAt && Date.now() - rec.navigatedAt < 3000
      && !(rec.lastEvent > rec.navigatedAt);
    trace(rec, { op: "navigate", url: path, title: (tab.title || "").slice(0, 120), redirect,
      follow: rec.openedByAction || !!rec.lastAction && Date.now() - rec.lastAction.at < 2500 });
    rec.path = path;
    rec.navigatedAt = Date.now();
    rec.openedByAction = false;
  }
  let documentId;
  try {
    documentId = await inject(rec.tabId, tab.url, rec.documentId);
  } catch (error) {
    retryAttach(rec, tab);
    throw error;
  }
  if (rec !== recording) return;
  rec.documentUrl = tab.url;
  if (documentId !== rec.documentId) {
    rec.documentId = documentId;
    rec.frames = new Set();
    await chrome.tabs.sendMessage(rec.tabId, { type: "start_record", recordingId: rec.id, count: rec.count }, { documentId });
  }
  await attachFrames(rec);
  // A reload to the same address may not have replaced the old document yet.
  retryAttach(rec, tab);
}

// The address that names an iframe in a workflow step: no query or fragment, which
// often carry per-session tokens.
const frameKey = url => { const u = webUrl(url); return u ? u.origin + u.pathname : ""; };

// Cross-origin iframes (embedded forms, editors, sign-in or payment widgets) are out
// of the page recorder's reach: give each its own recorder. Same-origin frames are
// already covered by the page's recorder.
async function attachFrames(rec) {
  const top = webUrl(rec.documentUrl)?.origin;
  const frames = await chrome.webNavigation.getAllFrames({ tabId: rec.tabId }).catch(() => null) || [];
  for (const frame of frames) {
    const url = webUrl(frame.url);
    if (rec !== recording || frame.frameId === 0 || !frame.documentId || rec.frames.has(frame.documentId)) continue;
    if (!url || url.origin === top || !await hasAccess(url)) continue;
    try {
      const target = { tabId: rec.tabId, documentIds: [frame.documentId] };
      await chrome.scripting.executeScript({ target, func: installDialogShim, world: "MAIN", injectImmediately: true }).catch(() => {});
      await chrome.scripting.executeScript({ target, files: ["content.js"], injectImmediately: true });
      await chrome.tabs.sendMessage(rec.tabId, { type: "start_record", recordingId: rec.id, count: rec.count, frame: true },
        { documentId: frame.documentId });
      rec.frames.add(frame.documentId);
    } catch {}
  }
}

// An iframe that loads later (a dialog with an embedded form).
chrome.webNavigation.onCompleted.addListener(({ tabId, frameId }) => {
  const rec = recording;
  if (rec && !rec.armed && !rec.stopping && rec.tabId === tabId && frameId !== 0 && rec.documentId) void attachFrames(rec);
});

function queueRecorder(rec) {
  rec.queue = rec.queue.then(() => attachRecorder(rec)).catch(() => {});
  return rec.queue;
}

async function startRecording(id, selectedTabId) {
  if (runs.size) throw new Error("工作流正在执行，请等它完成");
  if (recording && (!recording.armed || selectedTabId === undefined)) throw new Error("已有录制正在进行");
  const tab = selectedTabId === undefined
    ? (await chrome.tabs.query({ active: true, lastFocusedWindow: true }))[0]
    : await chrome.tabs.get(selectedTabId);
  const url = webUrl(tab?.url);
  // Validate before consuming an armed recording, so a failed attempt keeps it armed
  // and Fairy's state stays in step with ours.
  if (selectedTabId !== undefined && (!url || !tab.active || !await hasAccess(url))) throw new Error("请在当前网页授权录制");
  if (recording?.armed) {
    id = recording.id;
    recording = undefined;
  }
  if (selectedTabId === undefined && (!url || !await hasAccess(url))) {
    recording = { id, armed: true };
    await chrome.action.setBadgeText({ text: "!" });
    return { armed: true };
  }
  const rec = { id, tabId: tab.id, count: 0, queue: Promise.resolve(), openers: [], frames: new Set() };
  recording = rec;
  await chrome.action.setBadgeText({ text: "REC" });
  send({ type: "record_started", recordingId: id });
  await queueRecorder(rec);
  if (!rec.documentId && tab.status !== "loading") {
    await stopRecording(false);
    send({ type: "record_aborted", recordingId: id });
    throw new Error("无法在此网页录制，请打开要示范的网站");
  }
  return { ok: true };
}

// The site permission the popup asked for was granted: finish what it was asked to do,
// in case the permission bubble closed the popup before it could.
chrome.permissions.onAdded.addListener(async ({ origins = [] }) => {
  const grant = pendingGrant;
  if (!grant || !origins.length || Date.now() - grant.at > 120000) return;
  if (!await chrome.permissions.contains({ origins: [grant.origin] })) return;
  pendingGrant = undefined;
  try {
    error = "";
    if (grant.type === "start_record") {
      if (!connected) throw new Error("请先连接 Fairy");
      if (!(recording && !recording.armed && recording.tabId === grant.tabId)) await startRecording(crypto.randomUUID(), grant.tabId);
    } else if (recording?.tabId === grant.tabId) {
      await queueRecorder(recording);
    }
  } catch (err) {
    error = err.message;
  }
});

async function stopRecording(save) {
  const rec = recording;
  if (!rec || rec.stopping) return;
  rec.stopping = true;
  clearTimeout(rec.retry);
  if (rec.documentId) {
    // The recorded document may be gone (navigated away, kept in the back/forward
    // cache): such a message never gets an answer, and stopping must not hang on it.
    await Promise.race([
      chrome.tabs.sendMessage(rec.tabId, { type: "stop_record" }, { documentId: rec.documentId }).catch(() => {}),
      pause(1000),
    ]);
  }
  for (const documentId of rec.frames || []) {
    chrome.tabs.sendMessage(rec.tabId, { type: "stop_record" }, { documentId }).catch(() => {});
  }
  if (recording === rec) recording = undefined;
  await chrome.action.setBadgeText({ text: "" });
  if (save) send({ type: rec.armed ? "record_aborted" : "record_finished", recordingId: rec.id });
}

chrome.tabs.onUpdated.addListener((id, change) => {
  const rec = recording;
  if (rec?.tabId === id && !rec.stopping && (change.status || change.url)) void queueRecorder(rec);
  // A new document invalidates the one a replay run was bound to.
  for (const run of runs.values()) {
    if (run.tabId === id && change.status === "loading") run.documentId = undefined;
  }
});

// A link or button in the recorded tab opened a new tab (target=_blank, window.open):
// the demonstration goes on there, so the recording follows it. Replay opens such
// links in its own tab, so the recorded steps stay in one tab.
// A tab opened in the background (Ctrl/middle-click) is followed only once the user
// switches to it: the demonstration goes on where the user is.
chrome.tabs.onCreated.addListener(tab => {
  const rec = recording;
  if (!rec || rec.armed || rec.stopping || tab.openerTabId !== rec.tabId) return;
  if (!rec.lastAction || Date.now() - rec.lastAction.at > 5000) return;
  if (tab.active) moveRecording(rec, tab.id, true);
  else rec.candidate = { tabId: tab.id, at: Date.now() };
});

chrome.tabs.onActivated.addListener(({ tabId }) => {
  const rec = recording;
  if (!rec || rec.armed || rec.stopping || rec.tabId === tabId) return;
  if (rec.candidate?.tabId === tabId && Date.now() - rec.candidate.at < 10000) {
    rec.candidate = undefined;
    moveRecording(rec, tabId, true);
  } else if (rec.openers.includes(tabId)) {
    // Back to the tab the demonstration came from (the other one may stay open).
    rec.openers = rec.openers.slice(0, rec.openers.indexOf(tabId));
    moveRecording(rec, tabId, false);
  }
});

function moveRecording(rec, tabId, opened) {
  const previous = { tabId: rec.tabId, documentId: rec.documentId };
  if (opened) rec.openers.push(rec.tabId);
  rec.tabId = tabId;
  rec.documentId = undefined;
  rec.documentUrl = undefined;
  rec.frames = new Set();
  rec.openedByAction = opened;
  // The next page this tab shows is not a redirect of the previous tab's page.
  rec.navigatedAt = undefined;
  if (previous.documentId) {
    chrome.tabs.sendMessage(previous.tabId, { type: "stop_record" }, { documentId: previous.documentId }).catch(() => {});
  }
  void queueRecorder(rec);
}

chrome.tabs.onRemoved.addListener(async id => {
  const rec = recording;
  if (rec?.tabId === id && !rec.stopping) {
    // A followed tab closed (a sign-in popup, a page that only made a download, or
    // the user): go on in the tab it came from, if that is still open.
    while (rec.openers.length) {
      const opener = rec.openers.pop();
      if (await chrome.tabs.get(opener).catch(() => null)) return moveRecording(rec, opener, false);
    }
    void stopRecording(true);
  }
  for (const run of runs.values()) {
    if (run.tabId === id) {
      run.closed = true;
      runs.delete(run.id);
    }
  }
});

function owned(message) {
  const run = runs.get(message.runId);
  if (!run || run.closed || run.tabId !== message.tabId) throw new Error("工作流标签页已关闭");
  return run;
}

// Real mouse input for a run (chrome.debugger): sites that ignore script-made clicks
// (event.isTrusted) and menus that open only on hover need it. Attached at the first
// click of a run and kept until the run ends; the browser shows a bar meanwhile. If it
// cannot attach (DevTools open) or the user cancels the bar, clicks fall back to
// script-made ones.
async function useDebugger(run) {
  if (run.debug) return run.debug === "attached";
  try {
    await chrome.debugger.attach({ tabId: run.tabId }, "1.3");
    run.debug = "attached";
    // A real click is a user action, so the browser may show its own dialogs (leave
    // this page? on unsaved changes): answer them as replay does (below).
    await chrome.debugger.sendCommand({ tabId: run.tabId }, "Page.enable").catch(() => {});
    await pause(250); // the bar may shift the page; let it settle before measuring
  } catch {
    run.debug = "unavailable";
  }
  return run.debug === "attached";
}

function releaseDebugger(run) {
  if (run.debug === "attached") chrome.debugger.detach({ tabId: run.tabId }).catch(() => {});
  run.debug = "released";
}

chrome.debugger.onDetach.addListener((source, reason) => {
  for (const run of runs.values()) {
    if (run.tabId === source.tabId && run.debug === "attached") run.debug = reason === "canceled_by_user" ? "canceled" : "unavailable";
  }
});

// Native dialogs raised by a real click: leaving the page is never held up, alerts are
// acknowledged, a confirm gets the demonstration's answer, anything else is declined.
chrome.debugger.onEvent.addListener((source, method, params) => {
  if (method !== "Page.javascriptDialogOpening") return;
  const run = [...runs.values()].find(r => r.tabId === source.tabId && r.debug === "attached");
  if (!run) return;
  const accept = params.type === "beforeunload" || params.type === "alert" || (params.type === "confirm" && run.dialogAnswer === true);
  chrome.debugger.sendCommand(source, "Page.handleJavaScriptDialog", { accept }).catch(() => {});
});

const mouse = (run, type, { x, y }, extra = {}) =>
  chrome.debugger.sendCommand({ tabId: run.tabId }, "Input.dispatchMouseEvent", { type, x, y, ...extra });

async function realClick(run, point) {
  await mouse(run, "mouseMoved", point);
  await mouse(run, "mousePressed", point, { button: "left", buttons: 1, clickCount: 1 });
  await mouse(run, "mouseReleased", point, { button: "left", buttons: 0, clickCount: 1 });
}

async function closeRun(run) {
  releaseDebugger(run);
  run.closed = true;
  runs.delete(run.id);
  await chrome.tabs.remove(run.tabId).catch(() => {});
}

async function tabFor(run, strict = true) {
  if (run.closed) throw new Error("工作流标签页已关闭");
  const tab = await chrome.tabs.get(run.tabId);
  const loadingInitialPage = (!tab.url || tab.url === "about:blank") && allowed(tab.pendingUrl, run.domains);
  if (strict && !loadingInitialPage && (!allowed(tab.url, run.domains) || tab.pendingUrl && !allowed(tab.pendingUrl, run.domains))) {
    throw new Error("标签页已离开工作流授权的网站");
  }
  return tab;
}

async function page(run, tab, message) {
  if (!allowed(tab.url, run.domains) || tab.pendingUrl && tab.pendingUrl !== tab.url) {
    return { code: "page_changed", error: "目标网页正在切换" };
  }
  const frameUrl = (message.step?.locator || message.locator)?.frameUrl;
  if (frameUrl) return framePage(run, tab, message, frameUrl);
  if (!await hasAccess(webUrl(tab.url))) {
    throw new Error("扩展没有此网站的权限。请在该网站通过扩展弹窗授权后重试");
  }
  // Always confirm which document is live: the one used by the previous step may have
  // been replaced by a reload or a form post back to the same URL.
  try {
    run.documentId = await inject(run.tabId, tab.url, run.documentId);
    run.documentUrl = tab.url;
  } catch {
    run.documentId = undefined;
    return { code: "page_changed", error: "目标网页正在切换或禁止扩展访问" };
  }
  if (run.closed) throw new Error("工作流标签页已关闭");
  try {
    return await chrome.tabs.sendMessage(run.tabId, { ...message, expectedUrl: tab.url }, { documentId: run.documentId });
  } catch {
    run.documentId = undefined;
    const action = message.type === "run_step" && ["click", "fill", "select", "submit", "press", "upload"].includes(message.step.op);
    if (action) return { error: "网页在操作期间切换，无法确认操作结果" };
    return { code: "page_changed", error: "目标网页正在切换" };
  }
}

// A step demonstrated inside a cross-origin iframe: find that frame on the page (by
// its address) and act inside it.
async function framePage(run, tab, message, frameUrl) {
  try {
    run.documentId = await inject(run.tabId, tab.url, run.documentId);
    run.documentUrl = tab.url;
  } catch {
    run.documentId = undefined;
    return { code: "page_changed", error: "目标网页正在切换或禁止扩展访问" };
  }
  const frames = await chrome.webNavigation.getAllFrames({ tabId: run.tabId }).catch(() => null) || [];
  const frame = frames.find(f => f.frameId !== 0 && f.documentId && frameKey(f.url) === frameUrl);
  if (!frame) return { code: "not_ready", error: "页面里还没有示范时操作过的内嵌框" };
  if (!await hasAccess(webUrl(frame.url))) throw new Error("扩展没有内嵌框所在网站的权限，请在扩展弹窗里授权所有网站");
  const target = { tabId: run.tabId, documentIds: [frame.documentId] };
  try {
    await chrome.scripting.executeScript({ target, func: installDialogShim, world: "MAIN", injectImmediately: true }).catch(() => {});
    await chrome.scripting.executeScript({ target, files: ["content.js"], injectImmediately: true });
    // Script-made input here: the frame's own coordinates are not the tab's.
    return await chrome.tabs.sendMessage(run.tabId, { ...message, trusted: false, expectedUrl: frame.url }, { documentId: frame.documentId });
  } catch {
    const action = message.type === "run_step" && ["click", "fill", "select", "submit", "press", "upload"].includes(message.step.op);
    if (action) return { error: "内嵌框在操作期间切换，无法确认操作结果" };
    return { code: "page_changed", error: "内嵌框正在切换" };
  }
}

async function surface(run) {
  const tab = await tabFor(run, false);
  if (tab.active) return null;
  const [previous] = await chrome.tabs.query({ active: true, windowId: tab.windowId });
  await chrome.tabs.update(run.tabId, { active: true });
  return { previous: previous?.id };
}

// Give the window back to the tab the user had, unless they have moved on.
async function unsurface(run, surfaced) {
  try {
    const tab = await chrome.tabs.get(run.tabId);
    if (tab.active && surfaced.previous !== undefined) await chrome.tabs.update(surfaced.previous, { active: true });
  } catch {}
}

async function focusTab(run, tab) {
  if (run.closed) throw new Error("工作流标签页已关闭");
  await chrome.tabs.update(tab.id, { active: true });
  const window = await chrome.windows.get(tab.windowId);
  await chrome.windows.update(window.id, window.state === "minimized" ? { state: "normal" } : { focused: true });
  if (window.state === "minimized") await chrome.windows.update(window.id, { focused: true });
}

// A path segment naming one record (an id, a long number, a hash) rather than a page.
const idLike = s => /^[\w-]+$/.test(s) && (/^\d+$/.test(s) || (s.length >= 8 && /^[0-9a-f-]+$/i.test(s))
  || (s.length >= 8 && /\d/.test(s) && /[a-z]/i.test(s)));
const pageParts = url => [...url.pathname.split("/"),
  ...(url.hash.startsWith("#/") ? url.hash.slice(1).split("?")[0].split("/") : [])];
// Same site and the same page shape, record ids aside.
function samePageKind(a, b) {
  if (a.origin !== b.origin) return false;
  const x = pageParts(a), y = pageParts(b);
  return x.length === y.length && x.every((s, i) => s === y[i] || (idLike(s) && idLike(y[i])));
}

function matchPage(target, actual) {
  const url = webUrl(actual);
  if (!url) return false;
  // Workflows saved before queries were kept name the path alone.
  const bare = webUrl(target);
  return target === url.href || target === recordedUrl(url) || (!!bare && !bare.search && target === url.origin + url.pathname);
}

async function waitForLogin(run, step, ws) {
  for (const url of [step.readyUrl, step.loginUrl]) {
    if (url && !allowed(url, run.domains)) throw new Error("登录相关地址不在授权范围内");
  }
  const started = Date.now();
  const autoWait = Math.min(step.autoWaitMs ?? 4000, 30000);
  const timeout = Math.max(autoWait, Math.min(step.timeoutMs ?? 180000, 600000));
  const target = typeof step.readySelector === "string" ? { css: step.readySelector } : step.readySelector;
  let notified = false;
  let triedReady = false;
  let triedLogin = false;
  let calmSince = 0;
  do {
    const tab = await tabFor(run, false);
    const settled = tab.status === "complete" && allowed(tab.url, run.domains) && !(tab.pendingUrl && tab.pendingUrl !== tab.url);
    let loginVisible = false;
    let atReady = false;
    if (settled) {
      atReady = !step.readyUrl || matchPage(step.readyUrl, tab.url);
      // A page the extension cannot read yet (no host permission, mid-navigation)
      // is simply "not ready"; keep waiting instead of failing the run.
      const probe = await page(run, tab, {
        type: "run_step", step: { op: "wait_for", locator: atReady ? target : undefined, loginReady: true },
      }).catch(() => null);
      loginVisible = !!probe?.login;
      if (atReady && probe?.ok) return probe;
      const calm = !!probe && !probe.login && probe.code !== "page_changed";
      calmSince = calm ? calmSince || Date.now() : 0;
      // Already signed in but on another page: give the redirect a moment, then
      // open the page the demonstration reached after logging in.
      if (!atReady && !triedReady && calmSince && Date.now() - calmSince >= 1500) {
        triedReady = true;
        await chrome.tabs.update(run.tabId, { url: step.readyUrl });
        await pause(300);
        continue;
      }
      // On the right page with no login form for a good while, but the marker the
      // demonstration expected is missing (the site may have been redesigned). Go on
      // and let the next step's own lookup and repair decide.
      if (atReady && calmSince && Date.now() - calmSince >= autoWait + 8000) return { ok: true, assumed: true };
    } else calmSince = 0;
    if (!notified && Date.now() - started >= autoWait && !(atReady && calmSince)) {
      // Not signed in and no login form in sight: show the login page from the
      // demonstration so the user has somewhere to sign in.
      if (settled && !atReady && !loginVisible && step.loginUrl && !triedLogin && !matchPage(step.loginUrl, tab.url)) {
        triedLogin = true;
        await chrome.tabs.update(run.tabId, { url: step.loginUrl });
      }
      // A login redirect can be on an identity provider outside the allowlist.
      // Surface the owned tab for the user without injecting there.
      await focusTab(run, tab);
      send({ type: "login_needed", runId: run.id }, ws);
      notified = true;
    }
    await pause(300);
  } while (Date.now() - started < timeout);
  return { error: "等待登录超时" };
}

function sameDownloadPage(referrer, pageUrl) {
  const source = webUrl(referrer);
  const page = webUrl(pageUrl);
  if (!source || !page) return false;
  source.hash = "";
  page.hash = "";
  return source.href === page.href;
}

// A file the page made itself (blob:https://site/…) names the site that made it; such
// downloads carry no referrer.
const blobOrigin = url => url?.startsWith("blob:") ? webUrl(url.slice(5))?.origin : undefined;

chrome.downloads.onCreated.addListener(item => {
  const rec = recording;
  const fromPage = sameDownloadPage(item.referrer, rec?.documentUrl)
    || (!!blobOrigin(item.url) && blobOrigin(item.url) === webUrl(rec?.documentUrl)?.origin);
  if (rec?.lastAction?.id && Date.now() - rec.lastAction.at < 8000 && fromPage) {
    send({ type: "mark_download", recordingId: rec.id, eventId: rec.lastAction.id });
  }
  for (const run of runs.values()) {
    const capture = run.download;
    if (!capture) continue;
    // DownloadItem has no tab ID. Match an exact link when available and otherwise
    // require the full document referrer. Refuse ambiguous matches.
    const sameLink = capture.link === item.url;
    const samePage = sameDownloadPage(item.referrer, capture.page);
    if ((sameLink && (!item.referrer || samePage || item.referrer === new URL(capture.page).origin + "/"))
        || (!capture.link && (samePage || (!!blobOrigin(item.url) && blobOrigin(item.url) === webUrl(capture.page)?.origin)))) capture.ids.add(item.id);
  }
});

async function downloadResult(run, capture) {
  const deadline = Date.now() + 45000;
  do {
    if (run.closed) throw new Error("工作流标签页已关闭");
    if (capture.ids.size > 1) throw new Error("检测到多个匹配的下载，无法确定结果文件");
    if (capture.ids.size) {
      const [item] = await chrome.downloads.search({ id: capture.ids.values().next().value });
      if (item?.state === "complete" && item.filename && item.exists) return { ok: true, download: item.filename };
      if (item?.state === "interrupted") throw new Error("浏览器下载已中断");
    }
    await pause(300);
  } while (Date.now() < deadline);
  throw new Error("未能确认下载完成；请检查浏览器下载列表");
}

async function runStep(run, step, approved, ws) {
  if (step.op === "wait_for_login") return waitForLogin(run, step, ws);
  // Generous by default: a slow page is far more common than a broken one.
  const deadline = Date.now() + Math.min(step.timeoutMs ?? STEP_TIMEOUT_MS, 30000);
  if (step.op === "navigate" || step.op === "wait_navigation") {
    if (!allowed(step.url, run.domains)) throw new Error("导航地址不在授权范围内");
    const tab = await tabFor(run);
    if (step.op === "navigate" && !matchPage(step.url, tab.url) && !matchPage(step.url, tab.pendingUrl)) {
      await chrome.tabs.update(run.tabId, { url: step.url });
      return { ok: true };
    }
    // A navigation an action causes is the right one when it reached the same page
    // (path) and the address changed: the exact query may carry the run's own
    // parameters (a search term), not the demonstration's.
    // The same kind of page also counts when only its record ids differ: "新建" leads
    // to /reports/9020 this time, not the demonstration's /reports/8812.
    const caused = url => {
      const target = webUrl(step.url), actual = webUrl(url);
      return step.op === "wait_navigation" && !!target && !!actual && run.beforeAction !== undefined
        && samePageKind(target, actual) && url !== run.beforeAction;
    };
    const arrived = async until => {
      do {
        const current = await tabFor(run, false);
        if (current.status === "complete" && (matchPage(step.url, current.url) || caused(current.url))) return true;
        await pause(200);
      } while (Date.now() < until);
      return false;
    };
    if (await arrived(deadline)) {
      run.lastGoodUrl = step.url;
      return { ok: true };
    }
    if (await loginWall(run)) return { code: "login_required", error: "网站要求重新登录" };
    // The action that should have led here did not. When it was harmless to reach
    // the page directly (not the result of a form post or a confirmed action), do so.
    // Never open an address naming one record (/reports/8812) directly: on this run
    // it is the demonstration's record, not the one the action made or chose.
    const target = webUrl(step.url);
    if (step.op === "wait_navigation" && target && pageParts(target).some(idLike)) {
      const now = webUrl((await tabFor(run, false)).url);
      return { error: now && now.href !== run.beforeAction
        ? `操作后打开了 ${now.host}${now.pathname}，和示范时的页面（${target.pathname}）对不上，为避免操作错误的记录已停止`
        : `操作后没有打开示范时的那类页面（${target.pathname}），为避免操作错误的记录已停止` };
    }
    if (step.op === "wait_navigation" && step.openDirectly) {
      await chrome.tabs.update(run.tabId, { url: step.url });
      if (await arrived(Date.now() + STEP_TIMEOUT_MS)) {
        run.lastGoodUrl = step.url;
        return { ok: true, openedDirectly: true };
      }
      if (await loginWall(run)) return { code: "login_required", error: "网站要求重新登录" };
    }
    return { error: "等待页面导航超时" };
  }
  let result;
  let scrolledOnce = false;
  let misses = 0;
  let surfaced = null;
  let hovers = 0;
  const real = step.op === "click" && await useDebugger(run);
  try {
  while (Date.now() < deadline) {
    const tab = await tabFor(run);
    if (tab.status !== "complete" || !allowed(tab.url, run.domains)) {
      await pause(200);
      continue;
    }
    let capture;
    try {
      if (step.expectDownload) {
        const intent = await page(run, tab, { type: "download_intent", locator: step.locator });
        capture = { page: tab.url, link: intent.url, ids: new Set() };
        run.download = capture;
      }
      // Read a page only once it has stopped changing (a table re-rendering after
      // the previous step's request, say).
      if (step.op === "extract") await page(run, tab, { type: "settle", ms: 600, max: 6000 }).catch(() => {});
      if (["click", "press", "submit", "select", "fill", "upload"].includes(step.op)) run.beforeAction = tab.url;
      result = await page(run, tab, { type: "run_step", step, approved, trusted: real && run.debug === "attached" });
      // The target is in a menu that opens on hover: move the real mouse over the
      // part of the menu that shows, then look again (menus can nest).
      if (result?.code === "hover_needed") {
        if (hovers++ < 4 && run.debug === "attached") {
          await mouse(run, "mouseMoved", result.point).catch(() => {});
          await pause(350);
          continue;
        }
        result = { error: "找不到可用的目标元素", code: "locator_missing" };
      }
      if (result?.realClick) {
        try {
          run.dialogAnswer = step.dialog;
          await realClick(run, result.realClick);
        } catch {
          result = { error: "无法点击目标（浏览器调试连接已断开）", code: "not_ready" };
          continue;
        }
        // Did the click raise a dialog the page answered? A new document means the
        // click navigated, which is fine.
        const after = await tabFor(run, false);
        const dialogs = after.status === "complete" ? await page(run, after, { type: "dialog_result", step }).catch(() => null) : null;
        result = dialogs?.error && dialogs.code !== "page_changed" ? dialogs : { ok: true };
      }
      if (result?.navigateInTab) {
        if (!allowed(result.navigateInTab, run.domains)) throw new Error("链接地址不在工作流授权的网站内");
        await tabFor(run);
        await chrome.tabs.update(run.tabId, { url: result.navigateInTab });
        result = { ok: true };
      }
      if (result?.ok) {
        run.lastGoodUrl = tab.url;
        if (["click", "press", "submit", "select"].includes(step.op) && !capture) {
          // Let the page react before the next step looks at it.
          const after = await tabFor(run, false);
          if (after.status === "complete" && after.url === tab.url) {
            await page(run, after, { type: "settle", ms: 400, max: 3000 }).catch(() => {});
          }
        }
        return capture ? await downloadResult(run, capture) : result;
      }
      if (!["locator_missing", "page_changed", "not_ready"].includes(result?.code)) return result;
      // Scrolling to load more does nothing in a background tab: Chrome stops
      // rendering it, and lazy lists load on render (IntersectionObserver). Show the
      // run's tab in its window for a moment, without focusing the window.
      if (result?.scrolled) scrolledOnce = true;
      if (scrolledOnce && result?.code === "locator_missing" && ++misses >= 2 && !surfaced) surfaced = await surface(run);
    } finally {
      run.download = undefined;
    }
    await pause(200);
  }
  return result || { error: "等待目标网页加载超时" };
  } finally {
    if (surfaced) await unsurface(run, surfaced);
  }
}

// Is the tab showing a login (a form with a password, or a sign-in site outside the
// workflow's own domains)?
async function loginWall(run) {
  const tab = await tabFor(run, false);
  if (!allowed(tab.url, run.domains)) return !!webUrl(tab.url);
  if (tab.status !== "complete") return false;
  const probe = await page(run, tab, { type: "probe" }).catch(() => null);
  return !!probe?.login;
}

// The session ran out mid-run: show the tab, let the user sign in, then go back to
// where the run was so the interrupted step can be tried again.
async function recoverLogin(run, url, ws) {
  const back = url && allowed(url, run.domains) ? url : run.lastGoodUrl;
  await focusTab(run, await tabFor(run, false));
  send({ type: "login_needed", runId: run.id }, ws);
  const deadline = Date.now() + 600000;
  let calmSince = 0;
  for (;;) {
    if (Date.now() > deadline) return { error: "等待重新登录超时" };
    const tab = await tabFor(run, false);
    const settled = tab.status === "complete" && allowed(tab.url, run.domains) && !(tab.pendingUrl && tab.pendingUrl !== tab.url);
    const probe = settled ? await page(run, tab, { type: "probe" }).catch(() => null) : null;
    calmSince = probe && !probe.login && probe.code !== "page_changed" ? calmSince || Date.now() : 0;
    if (calmSince && Date.now() - calmSince >= 1500) break;
    await pause(300);
  }
  const tab = await tabFor(run, false);
  if (back && !matchPage(back, tab.url)) {
    await chrome.tabs.update(run.tabId, { url: back });
    const until = Date.now() + STEP_TIMEOUT_MS;
    while (Date.now() < until) {
      const current = await tabFor(run, false);
      if (current.status === "complete" && matchPage(back, current.url)) break;
      await pause(200);
    }
  }
  return { ok: true };
}

// What the user is looking at, for Fairy's `browser_tab` tool: the open tabs, or the
// text of the active one. Sites the user granted are read with a content script;
// others through a short debugger attach (the browser shows its debugging bar briefly).
async function readTab(message) {
  if (message.list) {
    const tabs = await chrome.tabs.query({});
    return { tabs: tabs.filter(t => webUrl(t.url)).slice(0, 80).map(t => ({ title: t.title, url: t.url, active: t.active })) };
  }
  const [tab] = await chrome.tabs.query({ active: true, lastFocusedWindow: true });
  const url = webUrl(tab?.url);
  if (!url) throw new Error("当前标签页不是网页");
  const read = () => ({
    text: (document.body?.innerText || "").slice(0, 60000),
    selection: String(getSelection() || "").slice(0, 20000),
  });
  if (await hasAccess(url)) {
    const [result] = await chrome.scripting.executeScript({ target: { tabId: tab.id }, func: read });
    return { title: tab.title, url: tab.url, via: "content", ...result.result };
  }
  if ([...runs.values()].some(run => run.tabId === tab.id)) throw new Error("这个标签页正在运行工作流");
  const target = { tabId: tab.id };
  await chrome.debugger.attach(target, "1.3");
  try {
    const expression = `(${read.toString()})()`;
    const { result } = await chrome.debugger.sendCommand(target, "Runtime.evaluate", { expression, returnByValue: true });
    return { title: tab.title, url: tab.url, via: "debugger", ...(result?.value || {}) };
  } finally {
    await chrome.debugger.detach(target).catch(() => {});
  }
}

async function readObservedTab(message) {
  const activeTab = async () => {
    const win = await chrome.windows.getLastFocused({ populate: true });
    if (message.foreground && !win.focused) throw new Error("浏览器已失去焦点");
    return win.tabs.find(t => t.active);
  };
  const tab = await activeTab();
  const url = webUrl(tab?.url);
  if (!url) throw new Error("当前标签页不是 HTTP(S) 网页");
  if (tab.pendingUrl && tab.pendingUrl !== tab.url) throw new Error("标签页正在跳转");
  if (!message.foreground && tab.title?.trim() !== message.title) throw new Error("预读窗口标题已变化");
  if (!await hasAccess(url)) throw new Error("扩展无法读取该网站");

  const [result] = await chrome.scripting.executeScript({
    target: { tabId: tab.id },
    args: [message.preview === true],
    func: preview => {
      const clean = (value, max) => (value || "").replace(/\s+/g, " ").trim().slice(0, max);
      const webAddress = value => {
        if (!value || value.length > 2048) return null;
        try {
          const url = new URL(value, document.baseURI);
          if (["http:", "https:"].includes(url.protocol) && !url.username && !url.password) return url.href;
        } catch {}
        return null;
      };
      const links = [];
      const seenLinks = new Set();
      for (const link of document.querySelectorAll("a[href]")) {
        const url = webAddress(link.href);
        const label = clean(link.innerText || link.getAttribute("aria-label") || link.title, 180);
        if (!url || !label || seenLinks.has(url)) continue;
        seenLinks.add(url);
        links.push({ label, url });
        if (links.length >= (preview ? 10 : 50)) break;
      }
      const images = [];
      const seenImages = new Map();
      // A reference lives only in this tab's isolated extension world. Reuse
      // it while the element still displays the same resource. Never put data
      // URLs or blob contents into page text, tool parameters or history.
      const refs = globalThis.fairyImageRefs ||= new WeakMap();
      const visible = [];
      const add = (element, src, alt, kind) => {
        if (!src) return;
        const r = element.getBoundingClientRect();
        const left = Math.max(0, r.left), top = Math.max(0, r.top);
        const width = Math.min(innerWidth, r.right) - left;
        const height = Math.min(innerHeight, r.bottom) - top;
        const area = width > 0 && height > 0 && element.checkVisibility({checkOpacity: true, checkVisibilityCSS: true})
          ? width * height : 0;
        const loaded = kind === "image" && element.complete && element.naturalWidth > 0;
        let url = webAddress(src);
        if (!url && loaded && /^(data:image\/|blob:)/i.test(src)) {
          let ref = refs.get(element);
          if (ref?.src !== src) {
            ref = { src, key: "inline-image:" + crypto.getRandomValues(new Uint32Array(4)).join("-") };
            refs.set(element, ref);
          }
          url = ref.key;
        }
        if (!url) return;
        let entry = seenImages.get(url);
        if (!entry) {
          const item = { alt, url, width: loaded ? element.naturalWidth : 0,
            height: loaded ? element.naturalHeight : 0, kind };
          entry = { item, area: 0 };
          seenImages.set(url, entry);
          if (images.length < 30) images.push(item);
        }
        if (!entry.item.alt && alt) entry.item.alt = alt;
        if (area > entry.area) {
          if (!entry.area) visible.push(entry);
          entry.area = area;
          entry.item.view = [left / innerWidth, top / innerHeight, width / innerWidth, height / innerHeight]
            .map(n => Math.round(n * 1000));
        }
      };
      for (const image of document.images) {
        const alt = clean(image.alt || image.title || image.getAttribute("aria-label"), 180);
        add(image, image.currentSrc || image.src, alt, "image");
        if (!image.naturalWidth || image.naturalWidth < 32) {
          add(image, image.dataset.original || image.dataset.src || image.dataset.lazySrc, alt, "lazy");
        }
      }
      for (const video of document.querySelectorAll("video[poster]")) {
        add(video, video.poster, clean(video.title, 180), "poster");
      }
      // Sample painted layers rather than walking every node of a long page.
      const layers = new Set(document.querySelectorAll('[role="img"],[style*="background"]'));
      for (let y = 0.05; y < 1; y += 0.2) {
        for (let x = 0.05; x < 1; x += 0.15) {
          for (const el of document.elementsFromPoint(x * innerWidth, y * innerHeight)) layers.add(el);
        }
      }
      for (const el of layers) {
        const r = el.getBoundingClientRect();
        if (r.right <= 0 || r.bottom <= 0 || r.left >= innerWidth || r.top >= innerHeight) continue;
        const alt = clean(el.getAttribute("aria-label") || el.title, 180);
        for (const match of getComputedStyle(el).backgroundImage.matchAll(/url\("([^"]+)"\)/g)) {
          add(el, match[1], alt, "background");
        }
      }
      visible.sort((a, b) => b.area - a.area);
      const featured = visible.slice(0, 12).map(entry => entry.item);
      const ordered = [...new Set([...featured.slice(0, 5), ...images.slice(0, 3), ...featured, ...images])];
      return {
        url: location.href,
        title: document.title,
        text: (document.body?.innerText || "").slice(0, preview ? 4000 : 20000),
        links,
        // Keep the same indices available after an observation. The app shortens the preview.
        images: ordered.slice(0, 30)
      };
    }
  });
  const page = result?.result;
  const current = await activeTab();
  if (!page || page.url !== tab.url || current?.id !== tab.id || current.windowId !== tab.windowId ||
      current.url !== tab.url || (current.pendingUrl && current.pendingUrl !== tab.url)) {
    throw new Error("读取过程中标签页已变化");
  }
  return page;
}

// Read the bytes Chrome already loaded. A CDN may require this browser's
// session or reject a second request from the desktop HTTP stack.
let imageTransfer;
async function readObservedImage(message) {
  const [tab] = await chrome.tabs.query({ active: true, lastFocusedWindow: true });
  const matches = t => t && t.id === tab.id && t.windowId === tab.windowId &&
    t.url === message.page && (!t.pendingUrl || t.pendingUrl === t.url);
  if (!matches(tab) || !webUrl(tab.url) || !await hasAccess(webUrl(tab.url))) throw new Error("当前网页已变化");
  if (!message.transfer) {
    // The page read already selected this source. Resolve its live DOM reference
    // or cached resource directly, without re-enumerating a changing gallery.
    const src = message.src;
    const inline = src.startsWith("inline-image:");
    if (!inline && (!webUrl(src) || !await hasAccess(webUrl(src)))) throw new Error("扩展无法读取该图片地址");
    if ([...runs.values()].some(run => run.tabId === tab.id)) throw new Error("标签页正在运行工作流");
    const target = { tabId: tab.id };
    let data;
    if (inline) {
      const [pixels] = await chrome.scripting.executeScript({
        target: { tabId: tab.id }, args: [src],
        func: key => {
          const refs = globalThis.fairyImageRefs;
          const img = [...document.images].find(el => {
            const ref = refs?.get(el);
            return ref?.key === key && ref.src === (el.currentSrc || el.src);
          });
          if (!img?.complete || !img.naturalWidth || img.naturalWidth * img.naturalHeight > 16000000) return;
          const canvas = document.createElement("canvas");
          canvas.width = img.naturalWidth;
          canvas.height = img.naturalHeight;
          canvas.getContext("2d").drawImage(img, 0, 0);
          return canvas.toDataURL("image/png").split(",")[1];
        }
      });
      data = pixels?.result;
    } else {
      await chrome.debugger.attach(target, "1.3");
      try {
        const { frameTree } = await chrome.debugger.sendCommand(target, "Page.getResourceTree");
        const resource = frameTree.resources?.find(r => r.type === "Image" && r.url === src);
        if (!resource || frameTree.frame.url !== tab.url || resource.contentSize > 32 * 1024 * 1024) {
          throw new Error("当前页面没有缓存该图片");
        }
        const result = await chrome.debugger.sendCommand(target, "Page.getResourceContent",
          { frameId: frameTree.frame.id, url: resource.url });
        if (result.base64Encoded) {
          data = result.content;
        } else {
          const bytes = new TextEncoder().encode(result.content);
          let binary = "";
          for (let i = 0; i < bytes.length; i += 32768) {
            binary += String.fromCharCode(...bytes.subarray(i, i + 32768));
          }
          data = btoa(binary);
        }
      } finally {
        await chrome.debugger.detach(target).catch(() => {});
      }
    }
    if (!data || data.length > 45 * 1024 * 1024 ||
        !matches((await chrome.tabs.query({ active: true, lastFocusedWindow: true }))[0])) {
      throw new Error("图片过大或当前网页已变化");
    }
    const id = crypto.randomUUID();
    imageTransfer = { id, tab: tab.id, page: tab.url, data, offset: 0 };
    setTimeout(() => { if (imageTransfer?.id === id) imageTransfer = undefined; }, 20000);
  }
  const item = imageTransfer;
  if (!item || item.tab !== tab.id || item.page !== tab.url ||
      message.transfer && message.transfer !== item.id || message.offset !== item.offset) {
    throw new Error("图片传输已过期");
  }
  // A bridge frame is at most 512 KiB. Split at a base64 quartet boundary.
  const part = item.data.slice(item.offset, item.offset + 384 * 1024);
  item.offset += part.length;
  const done = item.offset === item.data.length;
  if (done) imageTransfer = undefined;
  return { transfer: item.id, part, done };
}

async function command(message, ws) {
  switch (message.type) {
    case "read_tab":
      return readTab(message);
    case "read_observed_image":
      return readObservedImage(message);
    case "read_observed_tab":
      return readObservedTab(message);
    case "start_record":
      return startRecording(message.recordingId);
    case "stop_record": {
      const saved = recording?.id === message.recordingId && !recording.armed;
      if (recording?.id === message.recordingId) await stopRecording(true);
      return { ok: true, saved };
    }
    case "open_tab": {
      if (recording) throw new Error("正在录制工作流");
      if (runs.has(message.runId) || opening.has(message.runId)
          || !Array.isArray(message.allowedDomains) || !allowed(message.url, message.allowedDomains)) {
        throw new Error("工作流地址不在授权范围内");
      }
      const pending = { cancelled: false };
      opening.set(message.runId, pending);
      try {
        if (!await hasAccess(webUrl(message.url))) throw new Error("请先在此网站打开 Fairy 扩展并授权当前网站");
        if (pending.cancelled) throw new Error("工作流已取消");
        // The run works in front of the user (Fairy shows that it is using the computer).
        // With no browser window open (running in the background), open one.
        const tab = await chrome.tabs.create({ url: message.url, active: true })
          .catch(async () => (await chrome.windows.create({ url: message.url, focused: true })).tabs[0]);
        await chrome.windows.update(tab.windowId, { focused: true }).catch(() => {});
        const run = { id: message.runId, tabId: tab.id, domains: message.allowedDomains };
        if (pending.cancelled || ws !== socket || !connected) {
          await chrome.tabs.remove(tab.id).catch(() => {});
          throw new Error("工作流已取消或 Fairy 已断开连接");
        }
        runs.set(run.id, run);
        return { tabId: tab.id };
      } finally {
        opening.delete(message.runId);
      }
    }
    case "close_tab": {
      const pending = opening.get(message.runId);
      if (pending) pending.cancelled = true;
      const run = runs.get(message.runId);
      if (run && (message.tabId === undefined || run.tabId === message.tabId)) await closeRun(run);
      return { ok: true };
    }
    case "release_tab": {
      // A failed run leaves its tab open where it stopped, no longer owned by Fairy.
      const pending = opening.get(message.runId);
      if (pending) pending.cancelled = true;
      const run = runs.get(message.runId);
      if (run && run.tabId === message.tabId) {
        releaseDebugger(run);
        run.closed = true;
        runs.delete(run.id);
        if (run.documentId) {
          await chrome.tabs.sendMessage(run.tabId, { type: "end_run", expectedUrl: run.documentUrl }, {
            documentId: run.documentId,
          }).catch(() => {});
        }
      }
      return { ok: true };
    }
    case "run_step":
      return runStep(owned(message), message.step, message.approved === true, ws);
    case "recover_login":
      return recoverLogin(owned(message), message.url, ws);
    case "bring_to_front": {
      const run = owned(message);
      await focusTab(run, await tabFor(run));
      return { ok: true };
    }
    case "dom_snapshot": {
      const run = owned(message);
      return page(run, await tabFor(run), { type: "dom_snapshot" });
    }
    default:
      throw new Error("未知的 Fairy 指令");
  }
}

async function local(message, sender) {
  if (sender.tab) {
    const rec = recording;
    if (!rec || rec.tabId !== sender.tab.id || rec.id !== message.recordingId) return {};
    const inFrame = sender.frameId !== 0;
    if (inFrame ? !rec.frames.has(sender.documentId)
        : sender.documentId !== rec.documentId || webUrl(sender.url)?.origin !== webUrl(rec.documentUrl)?.origin) return {};
    // Steps inside a cross-origin iframe say which frame they belong to.
    if (inFrame && message.type === "record_event" && message.step?.locator) message.step.locator.frameUrl = frameKey(sender.url);
    if (message.type === "record_event") {
      rec.lastEvent = Date.now();
      if (["click", "submit", "select", "press"].includes(message.step.op)) rec.lastAction = { ...message.step, at: Date.now() };
      trace(rec, message.step);
    } else if (message.type === "mark_parameter") {
      send(message);
    } else if (message.type === "stop_record") await stopRecording(true);
    return {};
  }
  switch (message.type) {
    case "status": {
      const { token, port = DEFAULT_PORT } = await chrome.storage.local.get(["token", "port"]);
      void connect();
      return { connected, paired: !!token, pairing: !!pairing, port, recording: !!recording && !recording.armed,
        armed: !!recording?.armed, unavailable: !!recording?.unavailable, error };
    }
    case "pair": {
      if (!/^\d{6}$/.test(message.code) || !Number.isInteger(message.port) || message.port < 1 || message.port > 65535) {
        throw new Error("请输入 6 位配对码和有效端口");
      }
      clearTimeout(retryTimer);
      if (socket) {
        socket.close();
        await stopRecording(false);
        for (const run of runs.values()) await closeRun(run);
        socket = undefined;
        connected = false;
        clearInterval(heartbeat);
      }
      await chrome.storage.local.set({ port: message.port });
      pairing = message.code;
      error = "";
      await connect();
      return {};
    }
    case "pending_grant":
      pendingGrant = { type: message.kind, tabId: message.tabId, origin: message.origin, at: Date.now() };
      return {};
    case "start_record":
      if (pendingGrant?.tabId === message.tabId) pendingGrant = undefined;
      if (!connected) throw new Error("请先连接 Fairy");
      // Already started after the grant, while the popup was waiting.
      if (recording && !recording.armed && recording.tabId === message.tabId) return { ok: true };
      return startRecording(crypto.randomUUID(), message.tabId);
    case "authorize":
      if (pendingGrant?.tabId === message.tabId) pendingGrant = undefined;
      if (recording?.tabId === message.tabId) await queueRecorder(recording);
      return {};
    case "stop_record":
      await stopRecording(true);
      return {};
    default:
      return {};
  }
}

chrome.runtime.onMessage.addListener((message, sender, reply) => {
  if (sender.id !== chrome.runtime.id) return;
  void local(message, sender).then(reply, err => reply({ error: err.message }));
  return true;
});

scheduleConnection();
