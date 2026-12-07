// End-to-end record → compile → replay tests for browser workflows.
//
//   cd app/src-tauri && cargo test --lib --no-run          # builds the compiler hook
//   FAIRY_TEST_BINARY=<path to the app_lib test binary> node tests/e2e/run.mjs [name-filter]
//
// Needs Google Chrome ≤ 136 (later versions ignore --load-extension) or CHROME_PATH
// pointing at Chromium / Chrome for Testing. HEADFUL=1 shows the browser.
import assert from "node:assert/strict";
import { readFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { fileURLToPath } from "node:url";
import { Page, compile, launchChrome, pageForUrl, pairExtension, pause, record, replay, startBridge, until } from "./lib.mjs";
import { startSites } from "./sites.mjs";

const extensionSource = fileURLToPath(new URL("../../../browser-extension/", import.meta.url));
const work = process.env.E2E_WORK || join(tmpdir(), "fairy-workflow-e2e");

// Mark a recorded fill as a parameter, as the user does with 「标为参数」.
function markFills(messages, count = 1) {
  const fills = messages.filter(m => m.type === "record_event" && m.step.op === "fill").slice(0, count);
  return [...messages, ...fills.map(m => ({ type: "mark_parameter", recordingId: m.recordingId, eventId: m.step.id }))];
}

// Compile, then compile again with values for the parameters it found.
function compileWith(messages, values = [], options = {}) {
  const first = compile(work, messages, options);
  if (!values.length || !first.workflow) return first;
  const params = Object.fromEntries(first.workflow.params.map((p, i) => [p.name, values[i] ?? p.default]));
  return compile(work, messages, { ...options, params });
}

const ops = compiled => (compiled.steps || compiled.workflow?.steps || []).map(s => s.op + (s.optional ? "?" : ""));
const css = find => `document.querySelector(${JSON.stringify(find)})`;
const byText = (selector, text) => `[...document.querySelectorAll(${JSON.stringify(selector)})].find(e => e.textContent.trim() === ${JSON.stringify(text)})`;

const scenarios = [
  {
    name: "01 单页搜索：回车触发、无表单、切换筛选、提取链接，换参数重放",
    async run({ env, site }) {
      const messages = await record(env, site.url("/spa"), async page => {
        await page.type(css("#q"), "rust");
        await page.press("Enter");
        await page.waitFor(`document.querySelectorAll("#results li").length === 3`);
        await page.click(byText("[role=tab]", "文档"));
        await page.waitFor(`document.querySelector("#results li")?.textContent.includes("doc")`);
      });
      const compiled = compileWith(markFills(messages), ["tauri"], { plan: { extract: "links" } });
      const since = site.log.length;
      const report = await replay(env, compiled);
      const searches = site.log.slice(since).filter(e => e.kind === "search");
      assert.ok(searches.some(e => e.q === "tauri" && e.type === "doc"), `searches: ${JSON.stringify(searches)}`);
      const links = report.outputs.at(-1);
      assert.ok(Array.isArray(links) && links.some(l => l.text.includes("tauri")), `extracted: ${JSON.stringify(links)}`);
      return { compiled, report };
    },
  },
  {
    name: "02 表单提交后跳回同一网址（PRG），再做下一步操作",
    async run({ env, site }) {
      const messages = await record(env, site.url("/notes"), async page => {
        await page.type(css("#body"), "周报草稿");
        await page.click(byText("button", "保存"));
        await page.waitFor(`[...document.querySelectorAll("li")].some(li => li.textContent === "周报草稿")`);
        await page.click(css("#export"));
        await page.waitFor(`document.querySelector("#status").textContent.startsWith("已导出")`);
      });
      const compiled = compileWith(markFills(messages), ["第二份周报"]);
      const since = site.log.length;
      const report = await replay(env, compiled);
      const log = site.log.slice(since);
      assert.ok(log.some(e => e.kind === "note" && e.text === "第二份周报"), JSON.stringify(log));
      assert.ok(log.some(e => e.kind === "export" && e.last === "第二份周报"), JSON.stringify(log));
      return { compiled, report };
    },
  },
  {
    name: "03 登录墙：录制时登录；重放时已登录应直接继续，未登录应提示并在用户登录后继续",
    async run({ env, site }) {
      const messages = await record(env, site.url("/app/home"), async page => {
        await page.type(css("[name=user]"), "rikka");
        await page.type(css("[name=password]"), "fixture-pass");
        await page.click(byText("button", "登录"));
        await page.waitFor(`location.pathname === "/app/home" && document.readyState === "complete"`);
        await page.click(byText("a", "月度报表"));
        await page.waitFor(`location.pathname === "/app/reports" && document.readyState === "complete"`);
        await page.eval(`document.getElementById("month").focus()`);
        await page.keys("2026-11");
        await page.click(css("#gen"));
        await page.waitFor(`document.querySelector("#out").textContent.startsWith("已生成")`);
      });
      const compiled = compileWith(messages);
      const recordedMonth = site.find("report").at(-1)?.month;
      // a) Still signed in from the demonstration.
      let since = site.log.length;
      const signedIn = await replay(env, compiled);
      assert.equal(signedIn.loginPrompts, 0, "asked to log in although already signed in");
      assert.ok(site.log.slice(since).some(e => e.kind === "report" && e.signedIn && e.month === recordedMonth), JSON.stringify(site.log.slice(since)));
      // b) Signed out: Fairy should ask, the user logs in, the run continues.
      site.sessions.clear();
      since = site.log.length;
      const signedOut = await replay(env, compiled, {
        onLoginNeeded: async () => {
          const page = await pageForUrl(env.cdp, url => url.includes("/login"));
          await page.type(css("[name=user]"), "rikka");
          await page.type(css("[name=password]"), "fixture-pass");
          await page.click(byText("button", "登录"));
        },
      });
      assert.ok(signedOut.loginPrompts >= 1, "never asked the user to log in");
      assert.ok(site.log.slice(since).some(e => e.kind === "report" && e.signedIn), JSON.stringify(site.log.slice(since)));
      return { compiled, report: signedOut, note: `已登录重放提示登录 ${signedIn.loginPrompts} 次；未登录重放提示 ${signedOut.loginPrompts} 次` };
    },
  },
  {
    name: "04 两层 Shadow DOM 里的输入框和按钮，换参数重放",
    async run({ env, site }) {
      const deep = `document.querySelector("app-shell").shadowRoot.querySelector("search-card").shadowRoot`;
      const messages = await record(env, site.url("/shadow"), async page => {
        await page.type(`${deep}.getElementById("city")`, "杭州");
        await page.click(`${deep}.getElementById("go")`);
        await page.waitFor(`document.querySelector("#out").textContent.includes("杭州")`);
      });
      const compiled = compileWith(markFills(messages), ["成都"]);
      const since = site.log.length;
      const report = await replay(env, compiled);
      assert.ok(site.log.slice(since).some(e => e.kind === "weather" && e.city === "成都"), JSON.stringify(site.log.slice(since)));
      return { compiled, report };
    },
  },
  {
    name: "05 只响应 mousedown 的自定义下拉框，重放时选项延迟出现",
    async run({ env, site }) {
      const messages = await record(env, site.url("/dropdown"), async page => {
        await page.click(css("#combo"));
        await page.waitFor(`document.querySelectorAll("[role=option]").length === 3`);
        await page.click(byText("[role=option]", "高"));
        await page.click(css("#save"));
        await pause(300);
      });
      const compiled = compileWith(messages);
      site.reset("B");
      const since = site.log.length;
      const report = await replay(env, compiled);
      assert.ok(site.log.slice(since).some(e => e.kind === "priority" && e.value === "高"), JSON.stringify(site.log.slice(since)));
      return { compiled, report };
    },
  },
  {
    name: "06 改版：生成式 id 变化、计数变化、按钮换序、出现相似按钮、标签变化",
    async run({ env, site }) {
      const messages = await record(env, site.url("/mail"), async page => {
        await page.type(css("input"), "加急");
        await page.click(css("[data-act=archive]"));
        await page.waitFor(`document.querySelector("#out").textContent.includes("archive")`);
      });
      const compiled = compileWith(messages);
      site.reset("B");
      const since = site.log.length;
      const report = await replay(env, compiled);
      const log = site.log.slice(since).filter(e => e.kind === "mail");
      assert.deepEqual(log.map(e => [e.act, e.note]), [["archive", "加急"]]);
      return { compiled, report };
    },
  },
  {
    name: "07 结账按钮被 Cookie 横幅遮住几秒",
    async run({ env, site }) {
      const messages = await record(env, site.url("/shop"), async page => {
        await page.retype(css("#qty"), "2");
        await page.click(css("#buy"));
        await pause(300);
      });
      const compiled = compileWith(messages);
      site.reset("B");
      const since = site.log.length;
      const started = Date.now();
      const report = await replay(env, compiled);
      assert.ok(site.log.slice(since).some(e => e.kind === "order" && e.qty === "2"), JSON.stringify(site.log.slice(since)));
      const seconds = ((Date.now() - started) / 1000).toFixed(1);
      site.reset("C");
      const blocked = site.log.length;
      await assert.rejects(replay(env, {
        ...compiled,
        steps: compiled.steps.map(step => ({ ...step, timeoutMs: 1000 })),
      }), /目标元素被其他内容遮挡/);
      assert.equal(site.log.slice(blocked).filter(e => e.kind === "order").length, 0);
      return { compiled, report, note: `横幅消失后提交（${seconds}s）；一直遮挡时没有下单` };
    },
  },
  {
    name: "08 自带数据模型的富文本编辑器 + 回车发送的聊天框",
    async run({ env, site }) {
      const messages = await record(env, site.url("/compose"), async page => {
        await page.type(css("#editor"), "你好世界");
        await page.click(css("#save"));
        await page.type(css("#chat"), "收到");
        await page.press("Enter");
        await pause(300);
      });
      const compiled = compileWith(messages);
      const since = site.log.length;
      const report = await replay(env, compiled);
      const log = site.log.slice(since);
      assert.ok(log.some(e => e.kind === "draft" && e.text === "你好世界"), JSON.stringify(log));
      assert.ok(log.some(e => e.kind === "chat" && e.text === "收到"), JSON.stringify(log));
      assert.ok(report.approvals.some(a => a.includes("按键") || a.includes("聊天")), `approvals: ${JSON.stringify(report.approvals)}`);
      return { compiled, report };
    },
  },
  {
    name: "09 页面还没加载完就开始操作（慢资源 7 秒）",
    async run({ env, site }) {
      const messages = await record(env, site.url("/slow"), async page => {
        assert.notEqual(await page.eval("document.readyState"), "complete", "fixture page finished loading too early");
        await page.type(css("#amount"), "88.5");
        await page.click(css("#apply"));
        await pause(300);
      }, { waitLoad: false });
      const compiled = compileWith(markFills(messages), ["120"]);
      assert.ok(ops(compiled).includes("fill") && ops(compiled).includes("click"), `recorded: ${ops(compiled)}`);
      const since = site.log.length;
      const report = await replay(env, compiled);
      assert.ok(site.log.slice(since).some(e => e.kind === "claim" && e.amount === "120"), JSON.stringify(site.log.slice(since)));
      return { compiled, report };
    },
  },
  {
    name: "10 样式化复选框 + 多选列表 + 服务器触发的文件下载",
    async run({ env, site }) {
      const messages = await record(env, site.url("/export"), async page => {
        await page.click(byText("span", "我同意导出条款"));
        await page.click(byText("option", "姓名"));
        await page.click(byText("option", "薪资"), 4 /* ⌘ */);
        await page.click(css("#dl"));
        await until(() => site.find("download").length, 5000, 100, "demonstrated download");
        await pause(800);
      });
      const compiled = compileWith(messages);
      const since = site.log.length;
      const report = await replay(env, compiled);
      assert.ok(site.log.slice(since).some(e => e.kind === "download" && e.fields === "name,salary"), JSON.stringify(site.log.slice(since)));
      const file = report.downloads.at(-1);
      assert.ok(file && readFileSync(file, "utf8").startsWith("name,salary"), `download: ${file}`);
      return { compiled, report };
    },
  },
  {
    name: "11 原生输入框：录制自定义名称，重放停下并把标签页交还用户",
    async run({ env, site }) {
      const url = site.url("/folder");
      const messages = await record(env, url, async page => {
        page.promptText = "Quarterly reports";
        await page.click(css("#create"));
        await until(() => site.find("folder").some(entry => entry.name === page.promptText));
      });
      assert.ok(!JSON.stringify(messages).includes("Quarterly reports"));
      const compiled = compileWith(messages);
      const runId = "native-prompt";
      const { tabId } = await env.bridge.request({ type: "open_tab", runId, url, allowedDomains: compiled.workflow.allowed_domains });
      const page = await pageForUrl(env.cdp, current => current === url);
      try {
        const before = site.find("folder").length;
        const [, click] = compiled.steps;
        assert.equal(click.dialog, undefined);
        // Legacy workflows may still have a recorded confirmation on this step.
        const response = await env.bridge.request({ type: "run_step", runId, tabId, approved: true, step: { ...click, dialog: true } });
        assert.match(response.error, /手动输入.*文件夹名称/);
        assert.equal(site.find("folder").length, before);
        await env.bridge.request({ type: "release_tab", runId, tabId });
        await env.cdp.send("Target.activateTarget", { targetId: page.targetId });
        page.promptText = "Monthly reports";
        await page.click(css("#create"));
        await until(() => site.find("folder").length > before);
        assert.deepEqual(site.find("folder").slice(before).map(entry => entry.name), [page.promptText]);
        return { compiled, report: { approvals: [], skipped: [] } };
      } finally {
        await page.close();
      }
    },
  },
];

const filter = process.argv[2];
const chrome = await launchChrome(work, extensionSource);
const bridge = await startBridge();
const site = await startSites();
const results = [];
try {
  await chrome.cdp.send("Browser.setDownloadBehavior", { behavior: "allow", downloadPath: join(work, "downloads"), eventsEnabled: true });
  await pairExtension(chrome.cdp, bridge);
  const env = { cdp: chrome.cdp, bridge, site, work };
  for (const scenario of scenarios) {
    if (filter && !scenario.name.includes(filter)) continue;
    site.reset("A");
    const started = Date.now();
    let outcome;
    try {
      const { compiled, report, note } = await scenario.run({ env, site });
      outcome = { ok: true, steps: ops(compiled), approvals: report.approvals.length, skipped: report.skipped, note };
    } catch (error) {
      outcome = { ok: false, error: error.message.split("\n")[0].slice(0, 400) };
    }
    outcome.seconds = ((Date.now() - started) / 1000).toFixed(1);
    results.push({ name: scenario.name, ...outcome });
    console.log(`${outcome.ok ? "PASS" : "FAIL"}  ${scenario.name}  (${outcome.seconds}s)`);
    if (outcome.ok) console.log(`      步骤：${outcome.steps.join(" → ")}  确认 ${outcome.approvals} 次${outcome.skipped.length ? `  跳过 ${outcome.skipped}` : ""}${outcome.note ? `  ${outcome.note}` : ""}`);
    else console.log(`      ${outcome.error}`);
    // Close anything a scenario left open (released tabs, popups).
    const { targetInfos } = await chrome.cdp.send("Target.getTargets");
    for (const t of targetInfos.filter(t => t.type === "page" && t.url.startsWith("http"))) {
      await chrome.cdp.send("Target.closeTarget", { targetId: t.targetId }).catch(() => {});
    }
  }
} finally {
  bridge.close();
  site.close();
  chrome.close();
}
console.log(`\n${results.filter(r => r.ok).length}/${results.length} passed`);
process.exitCode = results.every(r => r.ok) ? 0 : 1;
export { Page };
