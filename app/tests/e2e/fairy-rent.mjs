// The rent-deduction example through the real Fairy app: a running Fairy (debug build)
// started with RIKKA_EVAL_DIR=<drive> is driven by chat messages (evaldrive.rs), and a
// test Chrome with the extension is paired to it like the user's browser.
//   FAIRY_DRIVE=<drive> RENT_DOCS=<dir> node tests/e2e/fairy-rent.mjs
import { existsSync, readFileSync, renameSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { fileURLToPath } from "node:url";
import { launchChrome, Page, pause, until } from "./lib.mjs";
import { startSites } from "./sites.mjs";

const extensionSource = fileURLToPath(new URL("../../../browser-extension/", import.meta.url));
const work = process.env.E2E_WORK || join(tmpdir(), "fairy-real-rent");
const drive = process.env.FAIRY_DRIVE;
const docs = process.env.RENT_DOCS;
const css = find => `document.querySelector(${JSON.stringify(find)})`;
const show = (title, value) => console.log(`\n===== ${title}\n${typeof value === "string" ? value : JSON.stringify(value, null, 2)}`);

let seq = Date.now();
function send(cmd) {
  const name = `${seq++}.json`;
  writeFileSync(join(drive, "in", name + ".tmp"), JSON.stringify(cmd));
  renameSync(join(drive, "in", name + ".tmp"), join(drive, "in", name));
  return join(drive, "out", name);
}
const result = path => existsSync(path) ? JSON.parse(readFileSync(path, "utf8")) : null;
async function op(cmd, timeout = 900000) {
  const out = send(cmd);
  return until(() => result(out), timeout, 300, `op ${cmd.op}`);
}
async function say(text) {
  show(`用户`, text);
  const reply = await op({ op: "say", text });
  show("Fairy", reply.reply);
  return reply;
}
// A turn that may stop at workflow confirmations: show each one and allow it.
async function sayAndApprove(text) {
  show("用户", text);
  const out = send({ op: "say", text, background: true });
  while (!result(out)) {
    const pending = await op({ op: "checkpoint", max: 1, allow: true });
    if (pending.pending) show("确认卡片（测试里点了允许）", pending.text);
    await pause(500);
  }
  show("Fairy", result(out).reply);
  return result(out);
}

const chrome = await launchChrome(work, extensionSource);
const site = await startSites();
try {
  // Pair the test Chrome like the user does from the extension popup.
  const { bridge } = await op({ op: "bridge", renew: true });
  const worker = await until(async () => {
    const { targetInfos } = await chrome.cdp.send("Target.getTargets");
    return targetInfos.find(t => t.type === "service_worker" && t.url.endsWith("/background.js"));
  }, 15000, 200, "extension worker");
  const { sessionId } = await chrome.cdp.send("Target.attachToTarget", { targetId: worker.targetId, flatten: true });
  const sw = new Page(chrome.cdp, worker.targetId, sessionId);
  await until(() => sw.eval(`typeof local === "function"`).catch(() => false), 15000, 200, "extension APIs");
  await sw.eval(`local({ type: "pair", port: ${bridge.port}, code: ${JSON.stringify(bridge.pairCode)} }, {}).then(() => true)`);
  await until(async () => (await op({ op: "bridge" })).bridge.connected, 15000, 500, "Fairy to see the extension");
  show("配对", "测试 Chrome 已连上 Fairy");

  // 1. Ask Fairy to learn, demonstrate last year's filing, say it's done.
  const page = await Page.open(chrome.cdp, site.url("/tax/rent"));
  await chrome.cdp.send("Target.activateTarget", { targetId: page.targetId });
  await say("我示范一遍怎么报个税的住房租金专项附加扣除，你学一下，以后每年换合同了让你来报");
  await pause(800);
  const oldFile = (name, marker) => { const path = join(work, name); writeFileSync(path, `%PDF-1.4\n% ${marker}\n%%EOF\n`); return path; };
  await page.type(css("[name=lessor]"), "王建国");
  await page.type(css("[name=address]"), "上海市徐汇区漕溪北路 88 号 1203 室");
  await page.type(css("[name=start]"), "2025-03-01");
  await page.type(css("[name=end]"), "2026-02-28");
  await page.type(css("[name=rent]"), "5800");
  await page.type(css("[name=contractNo]"), "HT-2025-0215-0031");
  await page.eval(`document.querySelector("[name=city]").focus()`);
  await page.keys("上");
  await page.type(css("[name=phone]"), "13800001111");
  await page.chooseFile(css("[name=contract]"), oldFile("租房合同-2025.pdf", "OLD-CONTRACT"));
  await page.chooseFile(css("[name=proof]"), oldFile("租金收据-2025.pdf", "OLD-PROOF"));
  await page.click(css("#send"));
  await page.waitFor(`document.getElementById("out").textContent === "已提交"`);
  await pause(800);
  await page.close();
  await say("好了，录完了");

  // 2. Fairy should confirm which fields are fixed, given each run, or read from a file.
  await say(process.env.FIELDS_ANSWER || "分类没问题，就按这个来");
  show("保存的工作流", (await op({ op: "workflows" })).workflows.map(w => ({ name: w.name, fieldsConfirmed: w.fieldsConfirmed ?? w.fields_confirmed, fields: w.fields })));

  // 3. The real request, with the new contract and receipt; answer its questions.
  const start = site.log.length;
  let turn = await sayAndApprove(`今年换了房子，帮我把住房租金扣除报一下。新合同在 ${join(docs, "租房合同.pdf")}，最近一张租金收据 ${join(docs, "租金收据.jpg")}`);
  for (let round = 0; round < 3 && !site.log.slice(start).some(e => e.kind === "rent"); round++) {
    turn = await sayAndApprove(round === 0 ? "工作城市就是上海，联系电话换成 13912345678，其他没问题" : "对，没问题，提交吧");
  }
  const got = site.log.slice(start).filter(e => e.kind === "rent").at(-1);
  show("服务器收到", got);
  const expect = { lessor: "李明华", start: "2026-03-01", end: "2027-02-28", rent: /^6,?500(\.0+)?$/, contractNo: "HT-2026-0301-0457",
    city: "上海", phone: "13912345678", contract: "租房合同.pdf", proof: "租金收据.jpg", address: /张杨路\s*1588\s*弄\s*12\s*号\s*803/ };
  show("结果", Object.entries(expect).map(([k, want]) => {
    const value = got?.[k];
    return `${(want instanceof RegExp ? want.test(value ?? "") : value === want) ? "✓" : "✗"} ${k}: ${JSON.stringify(value)}`;
  }).join("\n"));
} catch (error) {
  console.error("FAILED:", error);
} finally {
  chrome.close();
  site.close();
  process.exit(0);
}
