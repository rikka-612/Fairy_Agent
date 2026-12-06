const DEFAULT_PORT = 17923;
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
  void chrome.storage.local.setAccessLevel({ accessLevel: "TRUSTED_CONTEXTS" });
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
const recordedUrl = url => url.origin + url.pathname;

async function inject(tabId, expectedUrl) {
  // Bind subsequent calls to this document even if a redirect races with injection.
  const [guard] = await chrome.scripting.executeScript({
    target: { tabId },
    func: url => location.href === url,
    args: [expectedUrl],
  });
  if (!guard?.result || !guard.documentId) throw new Error("标签页已离开目标网页");
  await chrome.scripting.executeScript({ target: { tabId, documentIds: [guard.documentId] }, files: ["content.js"] });
  return guard.documentId;
}

function trace(rec, step) {
  if (rec !== recording || !send({ type: "record_event", recordingId: rec.id, step })) return;
  rec.count++;
}

async function attachRecorder(rec) {
  const tab = await chrome.tabs.get(rec.tabId);
  if (rec !== recording || tab.status === "loading" || tab.pendingUrl && tab.pendingUrl !== tab.url) return;
  const url = webUrl(tab.url);
  if (!url || !await hasAccess(url)) {
    if (!rec.unavailable) trace(rec, { op: "wait_for_login" });
    rec.unavailable = true;
    return;
  }
  if (rec !== recording) return;
  rec.unavailable = false;
  const path = recordedUrl(url);
  if (rec.path !== path) {
    trace(rec, { op: "navigate", url: path, follow: rec.lastAction?.navigation && Date.now() - rec.lastAction.at < 2500 });
    rec.path = path;
  }
  if (rec.documentUrl === tab.url && rec.documentId && !rec.needsAttach) return;
  const documentId = await inject(rec.tabId, tab.url);
  if (rec !== recording) return;
  rec.documentId = documentId;
  rec.documentUrl = tab.url;
  rec.needsAttach = false;
  await chrome.tabs.sendMessage(rec.tabId, { type: "start_record", recordingId: rec.id, count: rec.count }, { documentId });
}

function queueRecorder(rec) {
  rec.queue = rec.queue.then(() => attachRecorder(rec)).catch(() => {});
  return rec.queue;
}

async function startRecording(id, selectedTabId) {
  if (runs.size) throw new Error("工作流正在执行，请等它完成");
  if (recording) {
    if (!recording.armed || selectedTabId === undefined) throw new Error("已有录制正在进行");
    id = recording.id;
    recording = undefined;
  }
  const tab = selectedTabId === undefined
    ? (await chrome.tabs.query({ active: true, lastFocusedWindow: true }))[0]
    : await chrome.tabs.get(selectedTabId);
  const url = webUrl(tab?.url);
  if (selectedTabId !== undefined && (!url || !tab.active || !await hasAccess(url))) throw new Error("请在当前网页授权录制");
  if (selectedTabId === undefined && (!url || !await hasAccess(url))) {
    recording = { id, armed: true };
    await chrome.action.setBadgeText({ text: "!" });
    return { armed: true };
  }
  const rec = { id, tabId: tab.id, count: 0, queue: Promise.resolve() };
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

async function stopRecording(save) {
  const rec = recording;
  if (!rec || rec.stopping) return;
  rec.stopping = true;
  if (rec.documentId) {
    await chrome.tabs.sendMessage(rec.tabId, { type: "stop_record" }, { documentId: rec.documentId }).catch(() => {});
  }
  if (recording === rec) recording = undefined;
  await chrome.action.setBadgeText({ text: "" });
  if (save) send({ type: rec.armed ? "record_aborted" : "record_finished", recordingId: rec.id });
}

chrome.tabs.onUpdated.addListener((id, change) => {
  const rec = recording;
  if (rec?.tabId !== id || rec.stopping) return;
  if (change.status === "loading") rec.needsAttach = true;
  if (change.status === "complete" || change.url) void queueRecorder(rec);
});

chrome.tabs.onRemoved.addListener(id => {
  if (recording?.tabId === id) void stopRecording(true);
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

async function closeRun(run) {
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
  if (!await hasAccess(webUrl(tab.url))) {
    throw new Error("扩展没有此网站的权限。请在该网站通过扩展弹窗授权后重试");
  }
  if (run.documentUrl !== tab.url || !run.documentId) {
    try {
      run.documentId = await inject(run.tabId, tab.url);
      run.documentUrl = tab.url;
    } catch {
      return { code: "page_changed", error: "目标网页正在切换或禁止扩展访问" };
    }
  }
  if (run.closed) throw new Error("工作流标签页已关闭");
  try {
    return await chrome.tabs.sendMessage(run.tabId, { ...message, expectedUrl: tab.url }, { documentId: run.documentId });
  } catch {
    run.documentId = undefined;
    const action = message.type === "run_step" && ["click", "fill", "select", "submit"].includes(message.step.op);
    if (action) return { error: "网页在操作期间切换，无法确认操作结果" };
    return { code: "page_changed", error: "目标网页正在切换" };
  }
}

async function focusTab(run, tab) {
  if (run.closed) throw new Error("工作流标签页已关闭");
  await chrome.tabs.update(tab.id, { active: true });
  const window = await chrome.windows.get(tab.windowId);
  await chrome.windows.update(window.id, window.state === "minimized" ? { state: "normal" } : { focused: true });
  if (window.state === "minimized") await chrome.windows.update(window.id, { focused: true });
}

function matchPage(target, actual) {
  const url = webUrl(actual);
  return !!url && (target === url.href || target === recordedUrl(url));
}

async function waitForLogin(run, step, ws) {
  if (step.readyUrl && !allowed(step.readyUrl, run.domains)) throw new Error("登录完成地址不在授权范围内");
  const started = Date.now();
  const autoWait = Math.min(step.autoWaitMs ?? 4000, 30000);
  const timeout = Math.max(autoWait, Math.min(step.timeoutMs ?? 180000, 600000));
  let notified = false;
  do {
    const tab = await tabFor(run, false);
    if (allowed(tab.url, run.domains) && (!step.readyUrl || matchPage(step.readyUrl, tab.url)) && tab.status === "complete") {
      const target = typeof step.readySelector === "string" ? { css: step.readySelector } : step.readySelector;
      const result = await page(run, tab, { type: "run_step", step: { op: "wait_for", locator: target, loginReady: true } });
      if (result.ok) return result;
    }
    if (!notified && Date.now() - started >= autoWait) {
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

chrome.downloads.onCreated.addListener(item => {
  const rec = recording;
  if (rec?.lastAction?.id && Date.now() - rec.lastAction.at < 8000 && sameDownloadPage(item.referrer, rec.documentUrl)) {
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
        || (!capture.link && samePage)) capture.ids.add(item.id);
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
  const deadline = Date.now() + Math.min(step.timeoutMs ?? 8000, 30000);
  if (step.op === "navigate" || step.op === "wait_navigation") {
    if (!allowed(step.url, run.domains)) throw new Error("导航地址不在授权范围内");
    const tab = await tabFor(run);
    if (step.op === "navigate" && !matchPage(step.url, tab.url) && !matchPage(step.url, tab.pendingUrl)) {
      await chrome.tabs.update(run.tabId, { url: step.url });
      return { ok: true };
    }
    do {
      const current = await tabFor(run);
      if (current.status === "complete" && matchPage(step.url, current.url)) return { ok: true };
      await pause(200);
    } while (Date.now() < deadline);
    return { error: "等待页面导航超时" };
  }
  let result;
  do {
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
      result = await page(run, tab, { type: "run_step", step, approved });
      if (result?.navigateInTab) {
        if (!allowed(result.navigateInTab, run.domains)) throw new Error("链接地址不在工作流授权的网站内");
        await tabFor(run);
        await chrome.tabs.update(run.tabId, { url: result.navigateInTab });
        result = { ok: true };
      }
      if (result?.ok) return capture ? await downloadResult(run, capture) : result;
      if (result?.code !== "locator_missing" && result?.code !== "page_changed") return result;
    } finally {
      run.download = undefined;
    }
    await pause(200);
  } while (Date.now() < deadline);
  return result || { error: "等待目标网页加载超时" };
}

async function command(message, ws) {
  switch (message.type) {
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
        const tab = await chrome.tabs.create({ url: message.url, active: false });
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
    case "run_step":
      return runStep(owned(message), message.step, message.approved === true, ws);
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
    if (!rec || rec.tabId !== sender.tab.id || sender.frameId !== 0 || rec.id !== message.recordingId
        || sender.documentId !== rec.documentId
        || webUrl(sender.url)?.origin !== webUrl(rec.documentUrl)?.origin) return {};
    if (message.type === "record_event") {
      if (["click", "submit", "select"].includes(message.step.op)) rec.lastAction = { ...message.step, at: Date.now() };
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
    case "start_record":
      if (!connected) throw new Error("请先连接 Fairy");
      return startRecording(crypto.randomUUID(), message.tabId);
    case "authorize":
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
