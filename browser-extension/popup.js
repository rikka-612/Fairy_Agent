const el = id => document.getElementById(id);
let tab;
let origin;
let state;
let initialized = false;
let localError = "";

const ask = (type, args = {}) => chrome.runtime.sendMessage({ type, ...args });
// Asked for once, at the first recording: a demonstration often crosses sites (a
// single sign-on page, a portal's sub-sites), and each new site would pause it.
const ALL_SITES = ["https://*/*", "http://*/*"];
let allSites = false;

async function refresh() {
  state = await ask("status");
  const status = el("status");
  status.textContent = state.connected ? "已连接 Fairy" : state.pairing ? "正在连接 Fairy…" : "未连接";
  status.dataset.online = state.connected;
  el("pair").hidden = state.connected;
  if (!initialized) {
    el("port").value = state.port;
    initialized = true;
  }
  const site = el("site");
  site.textContent = origin ? `当前网站 · ${new URL(tab.url).hostname}` : "请先打开要示范的网页";
  el("actions").hidden = !state.connected;
  el("start").hidden = state.recording;
  el("start").disabled = !origin;
  el("start").textContent = state.armed ? "授权并开始录制" : "开始示范录制";
  el("authorize").disabled = !origin;
  allSites = await chrome.permissions.contains({ origins: ALL_SITES }).catch(() => false);
  el("authorize").hidden = allSites;
  el("stop").hidden = !state.recording && !state.armed;
  const message = localError || state.error || (state.unavailable ? "录制已暂停。登录后会继续，也可授权当前网站。" : "");
  el("notice").textContent = message;
  el("notice").hidden = !message;
}

el("pair").addEventListener("submit", async event => {
  event.preventDefault();
  localError = "";
  const result = await ask("pair", { port: Number(el("port").value), code: el("code").value });
  localError = result.error || "";
  el("code").value = "";
  await refresh();
});

async function grant(type) {
  if (!origin) return;
  try {
    // If the permission bubble closes this popup, the background finishes the job.
    // Not awaited: the request below must run in the popup's user gesture.
    void ask("pending_grant", { kind: type, tabId: tab.id, origin });
    // This call must run in the popup's user gesture.
    if (!await chrome.permissions.request({ origins: ALL_SITES })) localError = "请允许扩展访问网站，录制才能进行";
    else localError = (await ask(type, { tabId: tab.id })).error || "";
  } catch {
    localError = "无法授权当前网站";
  }
  await refresh();
}

el("start").onclick = () => grant("start_record");
el("authorize").onclick = () => grant("authorize");
el("stop").onclick = async () => {
  localError = (await ask("stop_record")).error || "";
  await refresh();
};

(async () => {
  [tab] = await chrome.tabs.query({ active: true, currentWindow: true });
  try {
    const url = new URL(tab.url);
    if (["http:", "https:"].includes(url.protocol)) origin = `${url.protocol}//${url.hostname}/*`;
  } catch {}
  await refresh();
  setInterval(refresh, 800);
})();
