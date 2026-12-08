// Batch 2: long, multi-step record → compile → replay flows. Same setup as run.mjs:
//   FAIRY_TEST_BINARY=<app_lib test binary> node tests/e2e/run2.mjs [name-filter]
import assert from "node:assert/strict";
import { mkdirSync, readFileSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { fileURLToPath } from "node:url";
import { compile, launchChrome, Page, pageForUrl, pairExtension, pause, record, replay, startBridge, until } from "./lib.mjs";
import { startSites } from "./sites.mjs";

const extensionSource = fileURLToPath(new URL("../../../browser-extension/", import.meta.url));
const work = process.env.E2E_WORK || join(tmpdir(), "fairy-workflow-e2e-2");

const fills = messages => messages.filter(m => m.type === "record_event" && ["fill", "select"].includes(m.step.op));
// Mark recorded fields as parameters, as the user does with 「标为参数」.
function mark(messages, pick) {
  const chosen = fills(messages).filter(m => pick(m.step));
  return [...messages, ...chosen.map(m => ({ type: "mark_parameter", recordingId: m.recordingId, eventId: m.step.id }))];
}
function compileWith(messages, values = [], options = {}) {
  const first = compile(work, messages, options);
  if (first.error && !first.workflow) throw new Error(`compile failed: ${first.error}`);
  if (!values.length) return first;
  const params = Object.fromEntries(first.workflow.params.map((p, i) => [p.name, values[i] ?? p.default]));
  return compile(work, messages, { ...options, params });
}
const ops = compiled => (compiled.steps || compiled.workflow?.steps || []).map(s => s.op + (s.optional ? "?" : ""));
const css = find => `document.querySelector(${JSON.stringify(find)})`;
const byText = (selector, text, root = "document") => `[...${root}.querySelectorAll(${JSON.stringify(selector)})].find(e => e.textContent.trim() === ${JSON.stringify(text)})`;
const since = site => { const start = site.log.length; return kind => site.log.slice(start).filter(e => !kind || e.kind === kind); };

async function signIn(env) {
  const page = await Page.open(env.cdp, env.site.url("/login"));
  if (new URL(await page.url()).pathname === "/login") {
    await page.type(css("[name=user]"), "rikka");
    await page.type(css("[name=password]"), "fixture-pass");
    await page.click(byText("button", "登录"));
    await page.waitFor(`location.pathname === "/app/home"`);
  }
  await page.close();
}

// A small file with a recognizable marker inside.
function fixtureFile(name, marker) {
  const path = join(work, "files", name);
  mkdirSync(join(work, "files"), { recursive: true });
  writeFileSync(path, `%PDF-1.4\n% ${marker}\n%%EOF\n`);
  return path;
}

const scenarios = [
  {
    name: "L1 报销向导：弹窗两步表单（文本/数字/下拉/日期/单选/复选/多行）+ 提交 + 提取表格；重放时改版",
    async run({ env, site }) {
      const messages = await record(env, site.url("/expense"), async page => {
        await page.click(css("#new"));
        await page.waitFor(`document.querySelector("[role=dialog]")`);
        await page.type(css("[name=title]"), "出差打车");
        await page.type(css("[name=amount]"), "128.5");
        await page.eval(`document.querySelector("[name=category]").focus()`);
        await page.keys("交");
        await page.type(css("[name=date]"), "2026-12-07");
        await page.click(byText("label span", "公司卡"));
        await page.click(css("#next"));
        await page.click(byText("label", "我确认以上信息真实"));
        await page.type(css("[name=note]"), "机场到酒店");
        await page.click(css("#submit"));
        await page.waitFor(`document.getElementById("toast").textContent === "提交成功"`);
      });
      const demo = site.find("claim2").at(-1);
      assert.deepEqual([demo?.category, demo?.date, demo?.pay], ["交通", "2026-12-07", "公司卡"], `demonstration itself: ${JSON.stringify(demo)}`);
      const compiled = compileWith(mark(messages, s => ["标题", "金额"].includes(s.locator?.name)), ["客户招待", "356"], { plan: { extract: "table" } });
      site.reset("B");
      const log = since(site);
      const report = await replay(env, compiled);
      const claim = log("claim2").at(-1);
      assert.deepEqual(claim, { title: "客户招待", amount: "356", category: "交通", date: "2026-12-07", pay: "公司卡", confirm: true, note: "机场到酒店", kind: "claim2", version: "B", at: claim?.at }, JSON.stringify(claim));
      assert.ok(JSON.stringify(report.outputs.at(-1)).includes("客户招待"), `extracted: ${JSON.stringify(report.outputs.at(-1))}`);
      return { compiled, report };
    },
  },
  {
    name: "L2 订单：自定义筛选 → 翻页 → 勾选两行 → 批量发货（原生 confirm 确认框）",
    async run({ env, site }) {
      const messages = await record(env, site.url("/orders"), async page => {
        await page.click(css("#status"));
        await page.click(byText("[role=option]", "待发货"));
        await page.waitFor(`location.search.includes("page=1") && document.readyState === "complete"`);
        await page.click(byText("a", "下一页"));
        await page.waitFor(`location.search.includes("page=2") && document.readyState === "complete"`);
        await page.click(css(`[aria-label="选择订单 #1039"]`));
        await page.click(css(`[aria-label="选择订单 #1042"]`));
        await page.click(css("#ship"));
        await page.waitFor(`document.getElementById("out").textContent.startsWith("已发货")`);
        assert.equal(page.dialogs.length, 1, "demonstration should have shown one confirm");
      });
      const compiled = compileWith(messages);
      const log = since(site);
      await assert.rejects(replay(env, {
        ...compiled,
        steps: compiled.steps.map(step => ({ ...step, timeoutMs: 1500 })),
      }), /click.*needs model repair/);
      assert.deepEqual(log("ship"), [], "already shipped orders must not be shipped again");
      for (const order of site.orders) order.shipped = false;
      const report = await replay(env, compiled);
      assert.deepEqual(log("ship").map(e => e.ids), ["1039,1042"]);
      return { compiled, report };
    },
  },
  {
    name: "L3 门户页里的同源 iframe 表单",
    async run({ env, site }) {
      const frame = `document.querySelector("iframe").contentDocument`;
      const messages = await record(env, site.url("/portal"), async page => {
        await page.waitFor(`${frame}?.getElementById("days")`);
        await page.type(`${frame}.getElementById("days")`, "3");
        await page.type(`${frame}.getElementById("reason")`, "家事");
        await page.click(`${frame}.getElementById("send")`);
        await page.waitFor(`${frame}.getElementById("out").textContent === "已提交"`);
      });
      const compiled = compileWith(mark(messages, s => s.locator?.name === "原因"), ["看病"]);
      const log = since(site);
      const report = await replay(env, compiled);
      assert.deepEqual(log("leave").map(e => [e.days, e.reason]), [["3", "看病"]]);
      site.reset("C");
      const blocked = since(site);
      await assert.rejects(replay(env, {
        ...compiled,
        steps: compiled.steps.map(step => ({ ...step, timeoutMs: 1500 })),
      }), /目标元素被其他内容遮挡/);
      assert.deepEqual(blocked("leave"), []);
      return { compiled, report };
    },
  },
  {
    name: "L4 长表单（9 种控件 + 自动保存）→ 保存 → 再改一处未保存就离开（beforeunload）→ 下一页操作",
    async run({ env, site }) {
      const messages = await record(env, site.url("/profile"), async page => {
        await page.type(css("[name=name]"), "林檎");
        await page.type(css("[name=email]"), "ringo@example.test");
        await page.type(css("[name=age]"), "28");
        await page.type(css("[name=birthday]"), "1998-03-14");
        await page.eval(`document.querySelector("[name=city]").focus()`);
        await page.keys("上");
        await page.click(byText("label", "女"));
        await page.click(byText("label", "阅读"));
        await page.click(byText("label", "摄影"));
        await page.type(css("[name=bio]"), "喜欢安静地写代码");
        await page.type(css("#sig"), "—— 林檎");
        await page.click(css("#save"));
        await page.waitFor(`document.getElementById("state").textContent === "已保存"`);
        await page.type(css("[name=bio]"), "，也喜欢跑步");
        await page.click(byText("a", "去笔记"));
        await page.waitFor(`location.pathname === "/notes" && document.readyState === "complete"`);
        await page.click(css("#export"));
        await page.waitFor(`document.getElementById("status").textContent.startsWith("已导出")`);
      });
      const compiled = compileWith(messages);
      const log = since(site);
      const report = await replay(env, compiled);
      const saved = log("profile").at(-1);
      assert.deepEqual(saved && [saved.name, saved.email, saved.age, saved.birthday, saved.city, saved.gender, saved.hobby, saved.bio, saved.sig],
        ["林檎", "ringo@example.test", "28", "1998-03-14", "上海", "女", "阅读,摄影", "喜欢安静地写代码", "—— 林檎"], JSON.stringify(saved));
      assert.equal(log("export").length, 1, "never reached the next page's action");
      return { compiled, report };
    },
  },
  {
    name: "L5 无限滚动：滚到第 35 条再点它的「收藏」（每条都有同名按钮）",
    async run({ env, site }) {
      const messages = await record(env, site.url("/feed"), async page => {
        for (let i = 0; i < 12 && !(await page.eval(`!!document.querySelector('button[data-id="35"]')`)); i++) await page.scrollBy(900);
        await page.click(css(`button[data-id="35"]`));
        await pause(300);
      });
      const compiled = compileWith(messages);
      const log = since(site);
      const report = await replay(env, compiled);
      assert.deepEqual(log("star").map(e => e.id), ["35"]);
      return { compiled, report };
    },
  },
  {
    name: "L6 哈希路由向导：选择 → 下一步 → 返回改选 → 改席位 → 填公司名完成（换参数）",
    async run({ env, site }) {
      const messages = await record(env, site.url("/wizard"), async page => {
        await page.waitFor(`document.getElementById("plan")`);
        await page.eval(`document.getElementById("plan").focus()`);
        await page.keys("基");
        await page.click(css("#go2"));
        await page.type(css("#seats"), "5");
        await page.click(css("#back"));
        await page.eval(`document.getElementById("plan").focus()`);
        await page.keys("专");
        await page.click(css("#go2"));
        await page.retype(css("#seats"), "8");
        await page.click(css("#go3"));
        await page.type(css("#company"), "Fairy 科技");
        await page.click(css("#done"));
        await pause(300);
      });
      assert.deepEqual(site.find("account").at(-1) && [site.find("account").at(-1).plan, site.find("account").at(-1).seats], ["专业版", "8"], "demonstration itself");
      const compiled = compileWith(mark(messages, s => s.locator?.name === "公司名称"), ["Rikka 工作室"]);
      const log = since(site);
      const report = await replay(env, compiled);
      const account = log("account").at(-1);
      assert.deepEqual(account && [account.plan, account.seats, account.company], ["专业版", "8", "Rikka 工作室"], JSON.stringify(account));
      return { compiled, report };
    },
  },
  {
    name: "L8 已登录邮箱：重放途中会话过期，用户重新登录后应回到原处继续",
    async run({ env, site }) {
      await signIn(env);
      const messages = await record(env, site.url("/secure/inbox"), async page => {
        await page.click(byText("a", "季度预算"));
        await page.waitFor(`location.pathname === "/secure/msg/1" && document.readyState === "complete"`);
        await page.click(css("#reply"));
        await page.type(css("#text"), "预算已确认");
        await page.click(css("#send"));
        await pause(300);
      });
      const compiled = compileWith(messages);
      site.expireOnMessage = true;
      const log = since(site);
      const report = await replay(env, compiled, {
        onLoginNeeded: async () => {
          const page = await pageForUrl(env.cdp, url => url.includes("/login"));
          await page.type(css("[name=user]"), "rikka");
          await page.type(css("[name=password]"), "fixture-pass");
          await page.click(byText("button", "登录"));
        },
      });
      assert.deepEqual(log("reply").map(e => [e.text, e.signedIn]), [["预算已确认", true]]);
      return { compiled, report, note: `提示登录 ${report.loginPrompts} 次` };
    },
  },
  {
    name: "L10 报销上传三种方式：上传框、按钮打开的隐藏上传框、拖拽区；换一批发票重放",
    async run({ env, site }) {
      const demo = { invoice: fixtureFile("发票-A.pdf", "INVOICE-A"), trip: fixtureFile("行程单-A.pdf", "TRIP-A"), hotel: fixtureFile("水单-A.pdf", "HOTEL-A") };
      const messages = await record(env, site.url("/claims/new"), async page => {
        await page.type(css("#amount"), "320");
        await page.chooseFile(css("#invoice"), demo.invoice);
        await page.chooseVia(css("#pick"), demo.trip);
        await page.dropFile(css("#drop"), demo.hotel);
        await page.waitFor(`document.getElementById("picked").textContent && document.getElementById("dropped").textContent`);
        await page.click(css("#send"));
        await page.waitFor(`document.getElementById("out").textContent === "已提交"`);
      });
      const shown = site.find("upload").at(-1);
      assert.deepEqual([shown?.invoice?.name, shown?.itinerary?.name, shown?.hotel?.name], ["发票-A.pdf", "行程单-A.pdf", "水单-A.pdf"], `demonstration itself: ${JSON.stringify(shown)}`);
      const next = { invoice: fixtureFile("发票-B.pdf", "INVOICE-B"), trip: fixtureFile("行程单-B.pdf", "TRIP-B"), hotel: fixtureFile("水单-B.pdf", "HOTEL-B") };
      const compiled = compileWith(mark(messages, s => s.locator?.name === "金额"), ["588", next.invoice, next.trip, next.hotel]);
      const steps = ops(compiled);
      assert.deepEqual(steps.filter(op => op === "upload").length, 3, `steps: ${steps}`);
      assert.ok(!compiled.steps.some(step => step.locator?.name === "添加行程单"), "the click that only opened the file chooser was replayed");
      assert.ok(compiled.workflow.params.filter(p => p.kind === "file").length === 3, JSON.stringify(compiled.workflow.params));
      const log = since(site);
      const report = await replay(env, compiled);
      const got = log("upload").at(-1);
      assert.deepEqual(got && [got.amount, got.invoice?.name, got.itinerary?.name, got.hotel?.name], ["588", "发票-B.pdf", "行程单-B.pdf", "水单-B.pdf"], JSON.stringify(got));
      assert.ok(got.invoice.text.includes("INVOICE-B") && got.itinerary.text.includes("TRIP-B") && got.hotel.text.includes("HOTEL-B"), "file contents did not arrive intact");
      // One approval covers all the files of the run; one more reviews every field before submitting.
      assert.equal(report.approvals.length, 2, `approvals: ${JSON.stringify(report.approvals)}`);
      assert.ok(compiled.steps.some(step => step.review), "no field review before submitting");
      assert.equal(compiled.workflow.params.find(p => p.from)?.from, compiled.workflow.params.find(p => p.kind === "file")?.name, "金额 should be read from the invoice");
      return { compiled, report };
    },
  },
  {
    name: "L12 官网点开控制台（新标签页）→ 账单 → 两次导出：录制跟到新标签页，重放在同一个标签页里完成",
    async run({ env, site }) {
      let consoleTab;
      const messages = await record(env, site.url("/site-home"), async page => {
        await page.click(byText("a", "进入控制台"));
        consoleTab = await pageForUrl(env.cdp, url => /\/console(\/overview)?$/.test(url));
        await consoleTab.waitFor(`document.readyState === "complete"`);
        await pause(600);
        await consoleTab.click(byText("a", "账单"));
        await consoleTab.waitFor(`location.pathname === "/console/bills" && document.readyState === "complete"`);
        await pause(600);
        await consoleTab.click(byText("button", "导出充值账单"));
        await until(() => site.find("bill").length >= 1, 5000, 100, "first export");
        await pause(800);
        await consoleTab.click(byText("a", "导出赠送账单"));
        await until(() => site.find("bill").length >= 2, 5000, 100, "second export");
        await pause(800);
      });
      await consoleTab?.close();
      const compiled = compileWith(messages);
      const steps = compiled.steps;
      assert.ok(steps.some(s => s.locator?.name === "账单"), `the console tab was not recorded: ${ops(compiled)}`);
      // The console's own redirect is folded into the navigation the click caused.
      assert.ok(!steps.some(s => /\/console$/.test(s.url || "")), `redirect kept: ${JSON.stringify(steps.map(s => [s.op, s.url]))}`);
      assert.equal(steps.filter(s => s.expectDownload || s.expect_download).length, 2, `downloads: ${JSON.stringify(steps.map(s => [s.op, s.locator?.name, s.expectDownload ?? s.expect_download]))}`);
      const log = since(site);
      const report = await replay(env, compiled);
      assert.deepEqual(log("bill").map(e => e.which), ["topup", "gift"]);
      assert.equal(report.downloads.length, 2, JSON.stringify(report.downloads));
      assert.ok(readFileSync(report.downloads[0], "utf8").startsWith("topup") && readFileSync(report.downloads[1], "utf8").startsWith("gift"));
      return { compiled, report };
    },
  },
  {
    name: "L13 跳到没授权的网站（像统一身份认证）：录制暂停并告诉 Fairy，之前录到的照样保存",
    async run({ env, site }) {
      const messages = await record(env, site.url("/sso-start"), async page => {
        await page.type(css("#sid"), "2023311317");
        await page.click(css("#out"));
        await page.waitFor(`location.hostname === "[::1]" && document.readyState === "complete"`);
        await pause(800);
      });
      const paused = messages.find(m => m.type === "record_paused");
      assert.equal(paused?.host, "[::1]", `no pause notice: ${JSON.stringify(messages.map(m => m.type))}`);
      const compiled = compileWith(messages);
      assert.ok(!compiled.error, `not saved: ${compiled.error}`);
      assert.ok(compiled.steps.some(s => s.op === "fill") && compiled.steps.some(s => s.op === "click"), `steps: ${ops(compiled)}`);
      assert.ok(!compiled.steps.some(s => s.op === "wait_for_login"), `a login wait with nothing after it was kept: ${ops(compiled)}`);
      return { compiled, report: { approvals: [], skipped: [] } };
    },
  },
  {
    name: "L14 跨域内嵌框里的表单（如内嵌支付 / 登录小窗）：录得到，重放也在框里完成",
    async run({ env, site }) {
      // Click inside the cross-origin frame the way a person does: real mouse input at
      // the element's position on screen (its frame's own target knows where it is).
      const inFrame = async (page, selector) => {
        const frame = await until(async () => (await env.cdp.send("Target.getTargets")).targetInfos
          .find(t => t.type === "iframe" && t.url.includes("/frame-form")), 10000, 100, "iframe target");
        const { sessionId } = await env.cdp.send("Target.attachToTarget", { targetId: frame.targetId, flatten: true });
        const inner = new Page(env.cdp, frame.targetId, sessionId);
        await inner.waitFor(`document.readyState === "complete" && !!document.querySelector(${JSON.stringify(selector)})`);
        const r = await inner.eval(`(() => { const b = document.querySelector(${JSON.stringify(selector)}).getBoundingClientRect(); return { x: b.left + b.width / 2, y: b.top + b.height / 2 }; })()`);
        const f = await page.eval(`(() => { const e = document.getElementById("pay"), b = e.getBoundingClientRect(); return { x: b.left + e.clientLeft, y: b.top + e.clientTop }; })()`);
        const x = f.x + r.x, y = f.y + r.y;
        for (const type of ["mouseMoved", "mousePressed", "mouseReleased"]) {
          await page.send("Input.dispatchMouseEvent", { type, x, y, button: "left", clickCount: 1 });
        }
        await pause(250);
      };
      const messages = await record(env, site.url("/frame-host"), async page => {
        await pause(800);
        await inFrame(page, "#amt");
        await page.send("Input.insertText", { text: "88" });
        await pause(200);
        await inFrame(page, "#go");
        await until(() => site.find("frame").length, 5000, 100, "demonstrated payment");
        await pause(500);
      });
      const compiled = compileWith(messages);
      const framed = compiled.steps.filter(s => s.locator?.frameUrl);
      assert.ok(framed.some(s => s.op === "fill") && framed.some(s => s.op === "click"),
        `steps in the frame were not recorded: ${JSON.stringify(compiled.steps.map(s => [s.op, s.locator?.name, s.locator?.frameUrl]))}`);
      const log = since(site);
      const report = await replay(env, compiled);
      assert.deepEqual(log("frame").map(e => e.amount), ["88"]);
      return { compiled, report };
    },
  },
  {
    name: "L15 授权弹窗自己关掉后，录制回到原页面接着录",
    async run({ env, site }) {
      const messages = await record(env, site.url("/popup-start"), async page => {
        await page.click(css("#auth"));
        const popup = await pageForUrl(env.cdp, url => url.endsWith("/popup-auth"));
        await popup.waitFor(`document.readyState === "complete"`);
        await pause(600);
        await popup.click(css("#ok"));
        await until(() => site.find("popup-ok").length, 5000, 100, "popup authorized");
        await pause(1200);
        await page.type(css("#memo"), "已授权");
        await page.click(css("#save"));
        await until(() => site.find("popup-save").length, 5000, 100, "saved");
        await pause(500);
      });
      const recorded = messages.filter(m => m.type === "record_event").map(m => [m.step.op, m.step.locator?.name]);
      assert.ok(recorded.some(([op, name]) => op === "click" && name === "同意授权"), `popup not followed: ${JSON.stringify(recorded)}`);
      assert.ok(recorded.some(([op, name]) => op === "click" && name === "保存"), `recording did not come back: ${JSON.stringify(recorded)}`);
      return { compiled: { steps: [] }, report: { approvals: [], skipped: [] } };
    },
  },
  {
    name: "L16 Cmd+点击在后台打开链接，人还在原页面操作：录制不能被后台标签页拐走",
    async run({ env, site }) {
      const messages = await record(env, site.url("/bg-start"), async page => {
        await page.click(css("#doc"), 4 /* ⌘: open in a background tab */);
        await pause(800);
        await page.click(css("#save"));
        await until(() => site.find("bg-save").length, 5000, 100, "saved");
        await pause(400);
      });
      const extra = (await env.cdp.send("Target.getTargets")).targetInfos.find(t => t.type === "page" && t.url.endsWith("/console/overview"));
      if (extra) await env.cdp.send("Target.closeTarget", { targetId: extra.targetId });
      const recorded = messages.filter(m => m.type === "record_event").map(m => [m.step.op, m.step.locator?.name]);
      assert.ok(recorded.some(([op, name]) => op === "click" && name === "保存设置"), `recording went to the background tab: ${JSON.stringify(recorded)}`);
      return { compiled: { steps: [] }, report: { approvals: [], skipped: [] } };
    },
  },
  {
    name: "L17 「新建」每次生成新编号：重放必须编辑这次新建的那条，不能回到示范时那条",
    async run({ env, site }) {
      const messages = await record(env, site.url("/reports"), async page => {
        await page.click(css("#new"));
        await page.waitFor(`/^\\/reports\\/\\d+\\/edit$/.test(location.pathname) && document.readyState === "complete"`);
        await pause(600);
        await page.type(css("#title"), "周报");
        await page.click(css("#save"));
        await until(() => site.find("report").length, 5000, 100, "demonstrated save");
        await pause(400);
      });
      const demo = site.find("report").at(-1).id;
      const compiled = compileWith(messages);
      const wait = compiled.steps.find(s => s.op === "wait_navigation");
      assert.ok(wait && !wait.openDirectly, `the record's own page may be opened directly: ${JSON.stringify(wait)}`);
      const log = since(site);
      const report = await replay(env, compiled);
      const saved = log("report");
      assert.equal(saved.length, 1, JSON.stringify(saved));
      assert.notEqual(saved[0].id, demo, "replay edited the demonstration's record");
      assert.equal(saved[0].title, "周报");
      return { compiled, report };
    },
  },
  {
    name: "L9 每行都有「编辑」：重放时表格重新排序并多出一行，必须改到同一个人",
    async run({ env, site }) {
      const messages = await record(env, site.url("/team"), async page => {
        await page.click(`document.querySelector('button[data-id="2"]')`);
        await page.retype(css("#role"), "高级设计师");
        await page.click(css("#ok"));
        await pause(300);
      });
      const compiled = compileWith(messages);
      site.reset("B");
      const log = since(site);
      const report = await replay(env, compiled);
      assert.deepEqual(log("team").map(e => [e.id, e.role]), [["2", "高级设计师"]]);
      // The run changed this row's text (the new title). The same record must still be
      // found on the next run.
      const again = since(site);
      await replay(env, compiled);
      assert.deepEqual(again("team").map(e => [e.id, e.role]), [["2", "高级设计师"]]);
      site.reset("C");
      const missing = since(site);
      await assert.rejects(replay(env, {
        ...compiled,
        steps: compiled.steps.map(step => ({ ...step, timeoutMs: 1000 })),
      }), /click.*needs model repair/);
      assert.deepEqual(missing("team"), []);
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
      outcome = { ok: true, steps: ops(compiled), approvals: report.approvals.length, skipped: report.skipped, note };
    } catch (error) {
      outcome = { ok: false, error: error.message.split("\n")[0].slice(0, 500) };
    }
    outcome.seconds = ((Date.now() - started) / 1000).toFixed(1);
    results.push({ name: scenario.name, ...outcome });
    console.log(`${outcome.ok ? "PASS" : "FAIL"}  ${scenario.name}  (${outcome.seconds}s)`);
    if (outcome.ok) console.log(`      步骤（${outcome.steps.length}）：${outcome.steps.join(" → ")}  确认 ${outcome.approvals} 次${outcome.skipped.length ? `  跳过 ${outcome.skipped}` : ""}${outcome.note ? `  ${outcome.note}` : ""}`);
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
