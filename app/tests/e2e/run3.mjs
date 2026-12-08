// Probes: patterns real sites use that recording and replay may not handle yet. Each
// passes only if replay ends where the demonstration did. Same setup as run2.mjs;
// V6 compiles with the real configured model (needs FAIRY_CONFIG_DIR and network):
//   FAIRY_TEST_BINARY=<app_lib test binary> FAIRY_CONFIG_DIR=<dir> node tests/e2e/run3.mjs [filter]
import assert from "node:assert/strict";
import { execFileSync } from "node:child_process";
import { readFileSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { fileURLToPath } from "node:url";
import { compile, launchChrome, Page, pageForUrl, pairExtension, pause, record, replay, startBridge, until } from "./lib.mjs";
import { startSites } from "./sites.mjs";

const extensionSource = fileURLToPath(new URL("../../../browser-extension/", import.meta.url));
const work = process.env.E2E_WORK || join(tmpdir(), "fairy-workflow-e2e-3");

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

const scenarios = [
  {
    name: "V1 只认真实点击的按钮（检查 event.isTrusted）",
    async run({ env, site }) {
      const messages = await record(env, site.url("/trusted"), async page => {
        await page.click(css("#apply"));
        await until(() => site.find("trusted").length, 5000, 100, "demonstrated apply");
        await pause(300);
      });
      const compiled = compileWith(messages);
      const log = since(site);
      const report = await replay(env, compiled);
      assert.equal(log("trusted").length, 1, "the site ignored the replayed click (not a trusted event)");
      return { compiled, report };
    },
  },
  {
    name: "V2 只在鼠标悬停（CSS :hover）时出现的菜单",
    async run({ env, site }) {
      const messages = await record(env, site.url("/hover"), async page => {
        const { x, y } = await page.point(byText("span", "业务办理"));
        await page.send("Input.dispatchMouseEvent", { type: "mouseMoved", x, y });
        await pause(300);
        await page.click(byText("a", "成绩查询"));
        await until(() => site.find("grades").length, 5000, 100, "demonstrated menu");
        await pause(300);
      });
      const compiled = compileWith(messages);
      const log = since(site);
      const report = await replay(env, compiled);
      assert.equal(log("grades").length, 1, "the hover-only menu item was not reached");
      return { compiled, report };
    },
  },
  {
    name: "V3 输入后从联想列表里选（防抖 + 异步加载的建议）",
    async run({ env, site }) {
      const messages = await record(env, site.url("/suggest"), async page => {
        await page.type(css("#city"), "北京");
        await page.waitFor(`document.querySelectorAll("#list li").length > 0`);
        await page.click(byText("li", "北京市"));
        await page.click(css("#send"));
        await until(() => site.find("city").length, 5000, 100, "demonstrated city");
        await pause(300);
      });
      const compiled = compileWith(messages);
      const log = since(site);
      const report = await replay(env, compiled);
      assert.deepEqual(log("city").map(e => e.code), ["110000"], `steps: ${recorded(messages)}`);
      return { compiled, report };
    },
  },
  {
    name: "V4 日期选择器：示范点的是「16 号」，重放时日历已经翻到下个月",
    async run({ env, site }) {
      const messages = await record(env, site.url("/datepick"), async page => {
        await page.click(css("#date"));
        await page.click(byText("button.day", "16"));
        await page.click(css("#send"));
        await until(() => site.find("book").length, 5000, 100, "demonstrated booking");
        await pause(300);
      });
      const compiled = compileWith(messages);
      assert.ok(compiled.steps.some(s => s.op === "wait_for" && s.value === "2026-12-16"), `picked value not recorded: ${ops(compiled)}`);
      // Same month: books the same date.
      const same = since(site);
      const report = await replay(env, compiled);
      assert.deepEqual(same("book").map(e => e.date), ["2026-12-16"]);
      // A month later the calendar would pick 2027-01-16: stop before booking it.
      site.reset("B");
      const later = since(site);
      await assert.rejects(replay(env, { ...compiled, steps: compiled.steps.map(s => ({ ...s, timeoutMs: 2000 })) }), /不是要求的「2026-12-16」/);
      assert.deepEqual(later("book"), [], "booked another date without asking");
      return { compiled, report };
    },
  },
  {
    name: "V5 发票在新标签页以 PDF 打开，看完回原页面「确认收票」",
    async run({ env, site }) {
      // Let the browser show the PDF in its viewer (the suite otherwise downloads files).
      await env.cdp.send("Browser.setDownloadBehavior", { behavior: "default" });
      try { return await this.probe({ env, site }); } finally {
        await env.cdp.send("Browser.setDownloadBehavior", { behavior: "allow", downloadPath: join(work, "downloads"), eventsEnabled: true });
      }
    },
    async probe({ env, site }) {
      const messages = await record(env, site.url("/invoices"), async page => {
        await page.click(css("#view"));
        await pause(2500);
        const pdf = (await env.cdp.send("Target.getTargets")).targetInfos.find(t => t.type === "page" && t.url.endsWith("/invoice.pdf"));
        if (pdf) await env.cdp.send("Target.closeTarget", { targetId: pdf.targetId });
        await pause(1200);
        await page.click(css("#ok"));
        await until(() => site.find("received").length, 5000, 100, "demonstrated receipt");
        await pause(300);
      });
      console.log("      recorded:", recorded(messages).join(" | "));
      assert.ok(recorded(messages).includes("click:确认收票"), `recording lost the confirmation: ${recorded(messages)}`);
      const compiled = compileWith(messages);
      const log = since(site);
      const report = await replay(env, compiled);
      assert.equal(log("received").length, 1, "replay did not get back to confirm the invoice");
      return { compiled, report };
    },
  },
  {
    name: "V6 扫码登录页（没有密码框）：录制时没登录，重放时已登录（真实模型整理）",
    async run({ env, site }) {
      // Signed out for the demonstration.
      const reset = await Page.open(env.cdp, site.url("/qr-home"));
      await reset.eval(`document.cookie = "qr=; path=/; max-age=0"`);
      await reset.close();
      const messages = await record(env, site.url("/qr-home"), async page => {
        await page.waitFor(`location.pathname === "/qr" && document.readyState === "complete"`);
        await pause(600);
        await page.click(css("#scanned"));
        await page.waitFor(`location.pathname === "/qr-home" && document.readyState === "complete"`);
        await pause(600);
        await page.click(css("#cert"));
        await until(() => site.find("cert").length, 5000, 100, "demonstrated certificate");
        await pause(300);
      });
      const compiled = stage("compile", { messages, goal: "开具在读证明" });
      const rendered = stage("render", { workflow: compiled.workflow, params: {}, sources: {} });
      if (rendered.error) throw new Error(`render: ${rendered.error}`);
      const steps = rendered.steps;
      // Signed in now (the demonstration's cookie): the sign-in page moves on by itself.
      const log = since(site);
      const report = await replay(env, { workflow: compiled.workflow, steps });
      assert.equal(log("cert").length, 1, `steps: ${JSON.stringify(steps.map(s => [s.op, s.locator?.name ?? s.url]))}`);
      return { compiled: { steps }, report, note: `模型标的登录步骤：${JSON.stringify(compiled.plan?.login)}` };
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
