// A non-invoice end-to-end check with the real configured model: 个税住房租金专项附加扣除.
// Record last year's filing, let the model compile and classify the fields, let it read a
// new contract (PDF, 2 pages, with distractor amounts) and a photographed receipt, answer
// its questions, render the pre-submit review, and replay. Needs network for the model:
//   FAIRY_TEST_BINARY=<app_lib test binary> RENT_DOCS=<dir with 租房合同.pdf, 租金收据.jpg> \
//   FAIRY_CONFIG_DIR=<app config dir> node tests/e2e/rent.mjs
import { execFileSync } from "node:child_process";
import { mkdirSync, readFileSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { fileURLToPath } from "node:url";
import { launchChrome, pairExtension, pause, record, replay, startBridge } from "./lib.mjs";
import { startSites } from "./sites.mjs";

const extensionSource = fileURLToPath(new URL("../../../browser-extension/", import.meta.url));
const work = process.env.E2E_WORK || join(tmpdir(), "fairy-workflow-e2e-rent");
const docs = process.env.RENT_DOCS;
mkdirSync(join(work, "files"), { recursive: true });

const css = find => `document.querySelector(${JSON.stringify(find)})`;
const show = (title, value) => console.log(`\n===== ${title}\n${typeof value === "string" ? value : JSON.stringify(value, null, 2)}`);

function stage(name, input) {
  const inPath = join(work, `${name}-in.json`);
  const outPath = join(work, `${name}-out.json`);
  writeFileSync(inPath, JSON.stringify(input));
  execFileSync(process.env.FAIRY_TEST_BINARY, ["workflows::tests::e2e_real_pipeline", "--ignored", "--exact", "--quiet", "--nocapture"], {
    env: { ...process.env, FAIRY_STAGE: name, FAIRY_E2E_IN: inPath, FAIRY_E2E_OUT: outPath }, stdio: "inherit",
  });
  return JSON.parse(readFileSync(outPath, "utf8"));
}

function oldFile(name, marker) {
  const path = join(work, "files", name);
  mkdirSync(join(work, "files"), { recursive: true });
  writeFileSync(path, `%PDF-1.4\n% ${marker}\n%%EOF\n`);
  return path;
}

const chrome = await launchChrome(work, extensionSource);
const bridge = await startBridge();
const site = await startSites();
try {
  await pairExtension(chrome.cdp, bridge);
  const env = { cdp: chrome.cdp, bridge, site, work };
  site.reset("A");

  // Last year's filing, as the user demonstrated it.
  const messages = await record(env, site.url("/tax/rent"), async page => {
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
  });
  show("demonstration reached the server", site.log.filter(e => e.kind === "rent").at(-1));

  const compiled = stage("compile", { messages, goal: "填报个税的住房租金专项附加扣除（每年换了租房合同就要重新报一次）" });
  show("compile plan (model)", compiled.plan);
  show("fields", compiled.fields.map(f => `${f.label}: ${f.kind}${f.from ? ` ← ${f.from}` : ""}  (${JSON.stringify(f.value)})`).join("\n"));

  const read = stage("read", {
    workflow: compiled.workflow,
    docs: [join(docs, "租房合同.pdf"), join(docs, "租金收据.jpg")],
    request: `帮我把今年的住房租金扣除报了，新合同在 ${join(docs, "租房合同.pdf")}，最近一张租金收据 ${join(docs, "租金收据.jpg")}`,
    answer: "工作城市是北京，联系电话 13912345678",
  });
  show("model reads the documents — first turn", read.first);
  show("after the user answers", read.second);

  const final = read.second?.params ? read.second : read.first;
  const rendered = stage("render", { workflow: compiled.workflow, params: final.params, sources: final.sources });
  if (rendered.error) throw new Error(`render: ${rendered.error}`);
  show("review shown before submitting", rendered.review);

  const start = site.log.length;
  const report = await replay(env, { workflow: compiled.workflow, steps: rendered.steps });
  await pause(500);
  const got = site.log.slice(start).filter(e => e.kind === "rent").at(-1);
  show("replay approvals", report.approvals);
  show("server received", got);

  const expect = {
    lessor: "李明华", address: /张杨路\s*1588\s*弄\s*12\s*号\s*803/, start: "2026-03-01", end: "2027-02-28",
    rent: /^(6500|6,500)(\.0+)?$/, contractNo: "HT-2026-0301-0457", city: "北京", phone: "13912345678",
    contract: "租房合同.pdf", proof: "租金收据.jpg", lessorType: "个人",
  };
  const verdict = Object.entries(expect).map(([key, want]) => {
    const value = got?.[key];
    const ok = want instanceof RegExp ? want.test(value ?? "") : value === want;
    return `${ok ? "✓" : "✗"} ${key}: ${JSON.stringify(value)}`;
  });
  show("verdict", verdict.join("\n"));
} catch (error) {
  console.error("FAILED:", error);
} finally {
  await chrome.close?.();
  site.close?.();
  bridge.close?.();
  process.exit(0);
}
