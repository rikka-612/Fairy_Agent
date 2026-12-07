// Whole flows that combine several patterns real sites use (fixtures in sites3.mjs).
// Each passes only if replay ends where the demonstration did. Same setup as run2.mjs:
//   FAIRY_TEST_BINARY=<app_lib test binary> node tests/e2e/run4.mjs [filter]
import assert from "node:assert/strict";
import { execFileSync } from "node:child_process";
import { readFileSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { fileURLToPath } from "node:url";
import { compile, launchChrome, Page, pageForUrl, pairExtension, pause, record, replay, startBridge, until } from "./lib.mjs";
import { startSites } from "./sites.mjs";

const extensionSource = fileURLToPath(new URL("../../../browser-extension/", import.meta.url));
const work = process.env.E2E_WORK || join(tmpdir(), "fairy-workflow-e2e-4");

const ops = compiled => (compiled.steps || compiled.workflow?.steps || []).map(s => s.op + (s.optional ? "?" : ""));
const css = find => `document.querySelector(${JSON.stringify(find)})`;
const byText = (selector, text, root = "document") => `[...${root}.querySelectorAll(${JSON.stringify(selector)})].find(e => e.textContent.trim() === ${JSON.stringify(text)})`;
const since = site => { const start = site.log.length; return kind => site.log.slice(start).filter(e => !kind || e.kind === kind); };
function compileWith(messages) {
  const compiled = compile(work, messages);
  if (compiled.error && !compiled.workflow) throw new Error(`compile failed: ${compiled.error}`);
  return compiled;
}
const recorded = messages => messages.filter(m => m.type === "record_event").map(m => `${m.step.op}:${m.step.locator?.name ?? m.step.url ?? ""}`);

// Organize a recording with the real model, as Fairy does (e2e_real_pipeline).
function stage(name, input) {
  const inPath = join(work, `${name}-in.json`), outPath = join(work, `${name}-out.json`);
  writeFileSync(inPath, JSON.stringify(input));
  execFileSync(process.env.FAIRY_TEST_BINARY, ["workflows::tests::e2e_real_pipeline", "--ignored", "--exact", "--quiet"], {
    env: { ...process.env, FAIRY_STAGE: name, FAIRY_E2E_IN: inPath, FAIRY_E2E_OUT: outPath }, stdio: "ignore",
  });
  return JSON.parse(readFileSync(outPath, "utf8"));
}

// Act inside a cross-origin iframe as a person does: real mouse input at the element's
// place on screen. The frame is its own target; its dialogs are answered OK there.
async function frameOf(env, urlPart) {
  const frame = await until(async () => (await env.cdp.send("Target.getTargets")).targetInfos
    .find(t => t.type === "iframe" && t.url.includes(urlPart)), 10000, 100, "iframe target");
  const { sessionId } = await env.cdp.send("Target.attachToTarget", { targetId: frame.targetId, flatten: true });
  const inner = new Page(env.cdp, frame.targetId, sessionId);
  env.cdp.on(message => {
    if (message.sessionId === sessionId && message.method === "Page.javascriptDialogOpening") {
      void env.cdp.send("Page.handleJavaScriptDialog", { accept: true }, sessionId).catch(() => {});
    }
  });
  await inner.send("Page.enable");
  return inner;
}
async function clickInFrame(page, inner, frameSelector, selector) {
  await inner.waitFor(`document.readyState === "complete" && !!document.querySelector(${JSON.stringify(selector)})`);
  const r = await inner.eval(`(() => { const b = document.querySelector(${JSON.stringify(selector)}).getBoundingClientRect(); return { x: b.left + b.width / 2, y: b.top + b.height / 2 }; })()`);
  const f = await page.eval(`(() => { const e = document.querySelector(${JSON.stringify(frameSelector)}), b = e.getBoundingClientRect(); return { x: b.left + e.clientLeft, y: b.top + e.clientTop }; })()`);
  for (const type of ["mouseMoved", "mousePressed", "mouseReleased"]) {
    await page.send("Input.dispatchMouseEvent", { type, x: f.x + r.x, y: f.y + r.y, button: "left", clickCount: 1 });
  }
  await pause(300);
}
async function hover(page, find) {
  const { x, y } = await page.point(find);
  await page.send("Input.dispatchMouseEvent", { type: "mouseMoved", x, y });
  await pause(300);
}
async function signOut(env, path, name) {
  const page = await Page.open(env.cdp, env.site.url(path));
  await page.eval(`document.cookie = "${name}=; path=/; max-age=0"`);
  await page.close();
}

const scenarios = [
  {
    name: "C1 悬停菜单 → 新标签页打开办事页 → 跨域内嵌表单 → 原生确认框",
    async run({ env, site }) {
      const messages = await record(env, site.url("/p1/portal"), async page => {
        await hover(page, byText("span", "办事大厅"));
        await page.click(byText("a", "出差申请"));
        const apply = await pageForUrl(env.cdp, url => url.endsWith("/p1/apply"));
        await apply.waitFor(`document.readyState === "complete"`);
        await pause(800);
        const form = await frameOf(env, "/p1/form");
        await clickInFrame(apply, form, "#form", "#city");
        await apply.send("Input.insertText", { text: "上海" });
        await pause(300);
        await clickInFrame(apply, form, "#form", "#go");
        await until(() => site.find("p1").length, 5000, 100, "demonstrated application");
        await pause(500);
      });
      const compiled = compileWith(messages);
      const log = since(site);
      const report = await replay(env, compiled);
      assert.deepEqual(log("p1").map(e => e.city), ["上海"], `steps: ${JSON.stringify(compiled.steps.map(s => [s.op, s.locator?.name ?? s.url, s.dialog]))}`);
      return { compiled, report };
    },
  },
  {
    name: "C2 扫码登录（录制时未登录）→ 服务大厅 → 联想选城市 → 日期选择器 → 只认真实点击的提交",
    async run({ env, site }) {
      await signOut(env, "/p2/login", "p2");
      const messages = await record(env, site.url("/p2/hall"), async page => {
        await page.waitFor(`location.pathname === "/p2/login" && document.readyState === "complete"`);
        await pause(600);
        await page.click(css("#done"));
        await page.waitFor(`location.pathname === "/p2/hall" && document.readyState === "complete"`);
        await pause(600);
        await page.click(byText("a", "场地预约"));
        await page.waitFor(`location.pathname === "/p2/book" && document.readyState === "complete"`);
        await pause(600);
        await page.type(css("#city"), "北京");
        await page.waitFor(`document.querySelectorAll("#list li").length > 0`);
        await page.click(byText("li", "北京市"));
        await page.click(css("#date"));
        await page.click(byText("button.day", "16"));
        await page.click(css("#send"));
        await until(() => site.find("p2").length, 5000, 100, "demonstrated booking");
        await pause(400);
      });
      const compiled = compileWith(messages);
      // Signed in now: the sign-in page moves on by itself.
      const log = since(site);
      const report = await replay(env, compiled);
      assert.deepEqual(log("p2").map(e => [e.code, e.date]), [["110000", "2026-12-16"]],
        `steps: ${JSON.stringify(compiled.steps.map(s => [s.op, s.locator?.name ?? s.url]))}`);
      return { compiled, report };
    },
  },
  {
    name: "C3 单页应用（#/ 路由）：在「订单 1033」那一行点处理，重放时列表多了新订单且顺序反了",
    async run({ env, site }) {
      const messages = await record(env, site.url("/p3/app"), async page => {
        await page.waitFor(`!!document.querySelector('button[data-id="1033"]')`);
        await pause(500);
        await page.click(css('button[data-id="1033"]'));
        await page.waitFor(`location.hash === "#/orders/1033" && !!document.getElementById("memo")`);
        await pause(600);
        await page.type(css("#memo"), "已电话联系");
        await page.click(css("#save"));
        await until(() => site.find("p3").length, 5000, 100, "demonstrated memo");
        await pause(400);
      });
      const compiled = compileWith(messages);
      site.reset("B");
      const log = since(site);
      const report = await replay(env, compiled);
      assert.deepEqual(log("p3").map(e => [e.id, e.memo]), [["1033", "已电话联系"]],
        `steps: ${JSON.stringify(compiled.steps.map(s => [s.op, s.locator?.name ?? s.url, s.locator?.row]))}`);
      return { compiled, report };
    },
  },
  {
    name: "C4 自定义弹窗选格式 → 网页生成的下载 → 新标签页打印预览 PDF → 回来点只认真实点击的归档",
    async run({ env, site }) {
      const messages = await record(env, site.url("/p4/reports"), async page => {
        await page.click(css("#export"));
        await page.click(byText("label", "Excel"));
        await page.click(css("#confirm"));
        await until(() => site.find("p4-export").length, 5000, 100, "demonstrated export");
        await pause(1200);
        await page.click(css("#print"));
        await pause(2000);
        const preview = (await env.cdp.send("Target.getTargets")).targetInfos.find(t => t.type === "page" && t.url.endsWith("/p4/print.pdf"));
        if (preview) await env.cdp.send("Target.closeTarget", { targetId: preview.targetId });
        await pause(1200);
        await page.click(css("#archive"));
        await until(() => site.find("p4-archive").length, 5000, 100, "demonstrated archive");
        await pause(400);
      });
      const compiled = compileWith(messages);
      const log = since(site);
      const report = await replay(env, compiled);
      assert.deepEqual(log("p4-export").map(e => e.fmt), ["xlsx"]);
      assert.equal(log("p4-archive").length, 1, "archive click was not accepted");
      const files = report.downloads.map(path => readFileSync(path, "utf8"));
      assert.ok(files.some(text => text.includes("format=xlsx")), `downloads: ${report.downloads}`);
      return { compiled, report };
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
      outcome = { ok: true, steps: ops(compiled), approvals: report.approvals.length, note };
    } catch (error) {
      outcome = { ok: false, error: error.message.split("\n")[0].slice(0, 600) };
    }
    outcome.seconds = ((Date.now() - started) / 1000).toFixed(1);
    results.push({ name: scenario.name, ...outcome });
    console.log(`${outcome.ok ? "PASS" : "FAIL"}  ${scenario.name}  (${outcome.seconds}s)`);
    if (outcome.ok) console.log(`      步骤（${outcome.steps.length}）：${outcome.steps.join(" → ")}${outcome.note ? `  ${outcome.note}` : ""}`);
    else console.log(`      ${outcome.error}`);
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
