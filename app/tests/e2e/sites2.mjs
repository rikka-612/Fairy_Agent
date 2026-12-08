// Batch 2 fixture sites: long, multi-step flows. Mounted by sites.mjs.
const PDF_BYTES = "%PDF-1.4\n1 0 obj<</Type/Catalog/Pages 2 0 R>>endobj\n2 0 obj<</Type/Pages/Kids[3 0 R]/Count 1>>endobj\n3 0 obj<</Type/Page/Parent 2 0 R/MediaBox[0 0 300 200]/Contents 4 0 R/Resources<</Font<</F1 5 0 R>>>>>>endobj\n4 0 obj<</Length 44>>stream\nBT /F1 18 Tf 30 100 Td (INVOICE 0457) Tj ET\nendstream endobj\n5 0 obj<</Type/Font/Subtype/Type1/BaseFont/Helvetica>>endobj\ntrailer<</Root 1 0 R>>\n%%EOF\n";

export function extraRoutes({ site, note, page, sessionOf }) {
  site.claims ??= [];
  site.orders ??= Array.from({ length: 14 }, (_, i) => ({ id: 1031 + i, status: i % 3 ? "待发货" : "已发货", shipped: false }));
  site.feed ??= Array.from({ length: 60 }, (_, i) => ({ id: i + 1, title: `第 ${i + 1} 条动态：${["发布会", "版本更新", "社区活动", "招聘"][i % 4]}` }));
  site.team ??= [
    { id: 1, name: "张三", role: "工程师" }, { id: 2, name: "李四", role: "设计师" },
    { id: 3, name: "王五", role: "产品经理" }, { id: 4, name: "赵六", role: "测试" },
  ];
  const signedIn = req => site.sessions.has(sessionOf(req));

  return {
    // L1 / D1: a modal two-step wizard with many field types.
    "GET /expense": () => page("报销", `
      <h1>我的报销</h1><button id="new" type="button">新建报销</button>
      <table id="claims" border="1"><thead><tr><th>标题</th><th>金额</th><th>类别</th><th>日期</th><th>支付</th></tr></thead><tbody></tbody></table>
      <div id="toast" role="status"></div>`, `
      const B = ${site.version === "B"};
      async function load() {
        const rows = await (await fetch("/api/claims")).json();
        document.querySelector("#claims tbody").innerHTML = rows.map(r => "<tr><td>" + r.title + "</td><td>" + r.amount + "</td><td>" + r.category + "</td><td>" + r.date + "</td><td>" + r.pay + "</td></tr>").join("");
      }
      load();
      const radios = B ? ["个人垫付", "公司卡"] : ["公司卡", "个人垫付"];
      document.getElementById("new").addEventListener("click", () => setTimeout(() => {
        const dialog = document.createElement("div");
        dialog.setAttribute("role", "dialog");
        dialog.setAttribute("aria-label", "新建报销");
        dialog.style.cssText = "position:fixed;inset:60px 20%;background:#fff;border:1px solid #333;padding:16px;z-index:5";
        dialog.innerHTML = '<form id="f1"><h2>第 1 步</h2>'
          + '<div><label>标题 <input name="title" required></label></div>'
          + '<div><label>金额 <input name="amount" type="number" step="0.01" required></label></div>'
          + '<div><label>类别 <select name="category"><option value="">请选择</option><option>交通</option><option>餐饮</option><option>住宿</option></select></label></div>'
          + '<div><label>日期 <input name="date" placeholder="YYYY-MM-DD" inputmode="numeric"></label></div>'
          + '<fieldset><legend>支付方式</legend>' + radios.map(v => '<label style="position:relative;margin-right:12px;cursor:pointer"><input type="radio" name="pay" value="' + v + '" style="position:absolute;opacity:0"><span>' + v + '</span></label>').join("") + '</fieldset>'
          + '<button type="button" id="next">' + (B ? "下一步 →" : "下一步") + '</button></form>'
          + '<form id="f2" hidden><h2>第 2 步</h2><label><input type="checkbox" name="confirm"> 我确认以上信息真实</label>'
          + '<div><label>说明 <textarea name="note"></textarea></label></div>'
          + '<button type="button" id="back">上一步</button><button type="button" id="submit">提交报销</button></form>';
        document.body.append(dialog);
        const f1 = dialog.querySelector("#f1"), f2 = dialog.querySelector("#f2");
        dialog.querySelector("#next").addEventListener("click", () => { if (f1.reportValidity()) { f1.hidden = true; f2.hidden = false; } });
        dialog.querySelector("#back").addEventListener("click", () => { f2.hidden = true; f1.hidden = false; });
        dialog.querySelector("#submit").addEventListener("click", async () => {
          const data = Object.fromEntries(new FormData(f1));
          Object.assign(data, { confirm: f2.confirm.checked, note: f2.note.value });
          await fetch("/api/claims", { method: "POST", body: JSON.stringify(data) });
          dialog.remove();
          document.getElementById("toast").textContent = "提交成功";
          load();
        });
      }, B ? 500 : 0));`),
    "GET /api/claims": () => ({ json: site.claims }),
    "POST /api/claims": (req, url, body) => { const c = JSON.parse(body); site.claims.push(c); note("claim2", c); return { json: {} }; },

    // L2 / D2: filter, paginate, pick rows, then a native confirm() before acting.
    "GET /orders": (req, url) => {
      const status = url.searchParams.get("status") || "全部";
      const pageNo = Number(url.searchParams.get("page") || 1);
      // A shipped order is listed as shipped, as a real order system would.
      const rows = site.orders.filter(o => status === "全部" || (o.shipped ? "已发货" : o.status) === status);
      const shown = rows.slice((pageNo - 1) * 4, pageNo * 4);
      const pages = Math.max(1, Math.ceil(rows.length / 4));
      return page("订单", `
        <h1>订单</h1>
        <div class="row">状态 <div id="status" role="combobox" tabindex="0" style="border:1px solid #888;padding:2px 8px;cursor:pointer">${status}</div>
          <div id="opts" role="listbox" hidden>${["全部", "待发货", "已发货"].map(s => `<div role="option" style="cursor:pointer">${s}</div>`).join("")}</div></div>
        <table border="1"><tbody>${shown.map(o => `<tr><td><input type="checkbox" aria-label="选择订单 #${o.id}" data-id="${o.id}"></td><td>订单 #${o.id}</td><td>${o.shipped ? "已发货" : o.status}</td></tr>`).join("")}</tbody></table>
        <nav>第 ${pageNo}/${pages} 页 ${pageNo < pages ? `<a href="/orders?status=${encodeURIComponent(status)}&page=${pageNo + 1}">下一页</a>` : ""}</nav>
        <button id="ship" type="button">批量发货</button><p id="out"></p>`, `
        const box = document.getElementById("status"), opts = document.getElementById("opts");
        box.addEventListener("mousedown", e => { e.preventDefault(); opts.hidden = !opts.hidden; });
        for (const o of opts.children) o.addEventListener("click", () => { location.href = "/orders?status=" + encodeURIComponent(o.textContent) + "&page=1"; });
        document.getElementById("ship").addEventListener("click", async () => {
          const ids = [...document.querySelectorAll("tbody input:checked")].map(i => i.dataset.id);
          if (!ids.length) return;
          if (!confirm("确定发货 " + ids.length + " 个订单？")) return;
          await fetch("/api/ship?ids=" + ids.join(","), { method: "POST" });
          document.getElementById("out").textContent = "已发货 " + ids.join(",");
        });`);
    },
    "POST /api/ship": (req, url) => {
      const ids = (url.searchParams.get("ids") || "").split(",").map(Number);
      for (const o of site.orders) if (ids.includes(o.id)) o.shipped = true;
      note("ship", { ids: ids.join(",") });
      return { json: {} };
    },

    // L3 / D3: the form lives in a same-origin iframe.
    "GET /portal": () => page("门户", `<h1>员工门户</h1><p>请在下方填写请假单</p>
      <iframe src="/portal/leave" title="请假单" style="width:600px;height:260px;border:1px solid #888"></iframe>
      ${site.version === "C" ? '<div style="position:fixed;inset:0;z-index:1;background:white">同步期间暂停提交</div>' : ""}`),
    "GET /portal/leave": () => page("请假单", `
      <form id="leave"><label>天数 <input id="days" type="number"></label>
      <label>原因 <input id="reason"></label><button type="button" id="send">提交请假</button></form><p id="out"></p>`, `
      document.getElementById("send").addEventListener("click", async () => {
        await fetch("/api/leave?days=" + document.getElementById("days").value + "&reason=" + encodeURIComponent(document.getElementById("reason").value), { method: "POST" });
        document.getElementById("out").textContent = "已提交";
      });`),
    "POST /api/leave": (req, url) => { note("leave", { days: url.searchParams.get("days"), reason: url.searchParams.get("reason") }); return { json: {} }; },

    // L4 / D5 / D7: a long profile form with autosave and a leave-page warning.
    "GET /profile": () => page("个人资料", `
      <h1>个人资料</h1><form id="p">
      <div><label>姓名 <input name="name"></label></div>
      <div><label>邮箱 <input name="email" type="email"></label></div>
      <div><label>年龄 <input name="age" type="number"></label></div>
      <div><label>生日 <input name="birthday" placeholder="YYYY-MM-DD" inputmode="numeric"></label></div>
      <div><label>城市 <select name="city"><option>北京</option><option>上海</option><option>深圳</option></select></label></div>
      <fieldset><legend>性别</legend><label><input type="radio" name="gender" value="女">女</label><label><input type="radio" name="gender" value="男">男</label></fieldset>
      <fieldset><legend>兴趣</legend><label><input type="checkbox" name="hobby" value="阅读">阅读</label><label><input type="checkbox" name="hobby" value="跑步">跑步</label><label><input type="checkbox" name="hobby" value="摄影">摄影</label></fieldset>
      <div><label>简介 <textarea name="bio"></textarea></label></div>
      <div id="sig" contenteditable="true" aria-label="签名" style="border:1px solid #888;min-height:30px"></div>
      </form><button id="save" type="button">保存资料</button><a href="/notes">去笔记</a><p id="state"></p>`, `
      let dirty = false, timer;
      const form = document.getElementById("p");
      const data = () => { const d = Object.fromEntries(new FormData(form)); d.hobby = new FormData(form).getAll("hobby").join(","); d.sig = document.getElementById("sig").innerText.trim(); return d; };
      const mark = () => { dirty = true; clearTimeout(timer); timer = setTimeout(() => { if (!dirty) return; fetch("/api/autosave", { method: "POST", body: JSON.stringify(data()) }); document.getElementById("state").textContent = "已自动保存草稿"; }, 400); };
      form.addEventListener("input", mark); form.addEventListener("change", mark); document.getElementById("sig").addEventListener("input", mark);
      window.addEventListener("beforeunload", e => { if (dirty) { e.preventDefault(); e.returnValue = ""; } });
      document.getElementById("save").addEventListener("click", async () => { await fetch("/api/profile", { method: "POST", body: JSON.stringify(data()) }); dirty = false; document.getElementById("state").textContent = "已保存"; });`),
    "POST /api/autosave": () => ({ json: {} }),
    "POST /api/profile": (req, url, body) => { note("profile", JSON.parse(body)); return { json: {} }; },

    // L5 / D4: an infinite feed; the target item exists only after scrolling.
    "GET /feed": () => page("动态", `<h1>动态</h1><ul id="list"></ul><p id="more">加载中…</p>`, `
      let next = 0;
      async function more() {
        const items = await (await fetch("/api/feed?from=" + next)).json();
        next += items.length;
        document.getElementById("list").insertAdjacentHTML("beforeend", items.map(i => '<li style="height:60px"><span>' + i.title + '</span> <button type="button" data-id="' + i.id + '">收藏</button></li>').join(""));
        for (const b of document.querySelectorAll("button[data-id]:not([data-bound])")) {
          b.dataset.bound = 1;
          b.addEventListener("click", () => fetch("/api/star?id=" + b.dataset.id, { method: "POST" }));
        }
      }
      more();
      new IntersectionObserver(entries => { if (entries[0].isIntersecting) more(); }).observe(document.getElementById("more"));`),
    "GET /api/feed": (req, url) => { const from = Number(url.searchParams.get("from")); return { json: site.feed.slice(from, from + 10) }; },
    "POST /api/star": (req, url) => { note("star", { id: url.searchParams.get("id") }); return { json: {} }; },

    // L6: a hash-routed wizard where the user goes back to change an answer.
    "GET /wizard": () => page("开户", `<h1>开户向导</h1><div id="view"></div>`, `
      const state = { plan: "", seats: "", company: "" };
      const views = {
        "#/plan": () => '<label>套餐 <select id="plan"><option value="">请选择</option><option>基础版</option><option>专业版</option></select></label><button id="go2" type="button">继续</button>',
        "#/seats": () => '<label>席位数 <input id="seats" type="number" value="' + state.seats + '"></label><button id="back" type="button">返回</button><button id="go3" type="button">继续</button>',
        "#/company": () => '<label>公司名称 <input id="company" value="' + state.company + '"></label><button id="done" type="button">完成开户</button>',
      };
      function render() {
        const view = document.getElementById("view");
        view.innerHTML = (views[location.hash] || views["#/plan"])();
        const on = (id, fn) => document.getElementById(id)?.addEventListener("click", fn);
        const bind = (id, key) => document.getElementById(id)?.addEventListener("input", e => state[key] = e.target.value);
        document.getElementById("plan")?.addEventListener("change", e => state.plan = e.target.value);
        if (document.getElementById("plan")) document.getElementById("plan").value = state.plan;
        bind("seats", "seats"); bind("company", "company");
        on("go2", () => location.hash = "#/seats"); on("back", () => location.hash = "#/plan");
        on("go3", () => location.hash = "#/company");
        on("done", () => fetch("/api/account", { method: "POST", body: JSON.stringify(state) }));
      }
      addEventListener("hashchange", render);
      if (!location.hash) location.hash = "#/plan"; else render();`),
    "POST /api/account": (req, url, body) => { note("account", JSON.parse(body)); return { json: {} }; },

    // L8: a signed-in mailbox whose session can expire in the middle of a run.
    "GET /secure/inbox": (req) => {
      return !signedIn(req) ? { redirect: "/login" } : page("收件箱", `<h1>收件箱</h1><ul><li><a href="/secure/msg/1">季度预算</a></li><li><a href="/secure/msg/2">团建通知</a></li></ul>`);
    },
    "GET /secure/msg/1": (req) => {
      // The session times out exactly when the run reaches this page.
      if (site.expireOnMessage) { site.expireOnMessage = false; site.sessions.clear(); }
      return !signedIn(req) ? { redirect: "/login" } : page("季度预算", `<h1>季度预算</h1><p>请回复确认。</p>
        <button id="reply" type="button">回复</button><div id="box" hidden><label>回复内容 <textarea id="text"></textarea></label><button id="send" type="button">发送回复</button></div>`, `
        document.getElementById("reply").addEventListener("click", () => document.getElementById("box").hidden = false);
        document.getElementById("send").addEventListener("click", () => fetch("/api/reply", { method: "POST", body: document.getElementById("text").value }));`);
    },
    "POST /api/reply": (req, url, body) => { note("reply", { text: body, signedIn: signedIn(req) }); return { json: {} }; },

    // L10: three ways to attach files: a plain file input, a styled button that opens
    // a hidden input, and a drop area.
    "GET /claims/new": () => page("差旅报销", `
      <h1>差旅报销</h1>
      <div><label>金额 <input id="amount"></label></div>
      <div><label>发票 <input type="file" id="invoice" accept=".pdf,image/*"></label></div>
      <div><button type="button" id="pick">添加行程单</button><input type="file" id="itinerary" accept=".pdf" hidden> <span id="picked"></span></div>
      <div id="drop" style="border:2px dashed #888;padding:24px;margin:8px 0">拖拽酒店水单到这里</div><span id="dropped"></span>
      <button type="button" id="send">提交报销</button><p id="out"></p>`, `
      let hotel = null;
      const $ = id => document.getElementById(id);
      $("pick").addEventListener("click", () => $("itinerary").click());
      $("itinerary").addEventListener("change", () => { $("picked").textContent = $("itinerary").files[0]?.name || ""; });
      $("drop").addEventListener("dragover", e => e.preventDefault());
      $("drop").addEventListener("drop", e => { e.preventDefault(); hotel = e.dataTransfer.files[0]; $("dropped").textContent = hotel?.name || ""; });
      $("send").addEventListener("click", async () => {
        const form = new FormData();
        form.append("amount", $("amount").value);
        if ($("invoice").files[0]) form.append("invoice", $("invoice").files[0]);
        if ($("itinerary").files[0]) form.append("itinerary", $("itinerary").files[0]);
        if (hotel) form.append("hotel", hotel);
        await fetch("/api/claim-upload", { method: "POST", body: form });
        $("out").textContent = "已提交";
      });`),
    "POST /api/claim-upload": (req, url, body) => {
      const parts = {};
      for (const m of body.matchAll(/name="([^"]+)"(?:; filename="([^"]*)")?\r\n(?:Content-Type: [^\r\n]+\r\n)?\r\n([\s\S]*?)\r\n--/g)) {
        parts[m[1]] = m[2] === undefined ? m[3] : { name: m[2], text: m[3] };
      }
      note("upload", parts);
      return { json: {} };
    },

    // ---- Probes (run3.mjs): patterns real sites use that replay may not handle.
    // V1: a button that ignores clicks not made by the user (event.isTrusted).
    "GET /trusted": () => page("申请", `<button id="apply" type="button">提交申请</button><p id="out"></p>`, `
      document.getElementById("apply").addEventListener("click", e => {
        if (!e.isTrusted) { document.getElementById("out").textContent = "非用户操作，已忽略"; return; }
        fetch("/api/trusted");
      });`),
    "GET /api/trusted": () => { note("trusted"); return { json: {} }; },

    // V2: a menu that opens only on CSS :hover.
    "GET /hover": () => page("门户", `<style>.menu{position:relative;display:inline-block;padding:6px;border:1px solid #ccc}
      .menu .sub{display:none;position:absolute;top:100%;left:0;background:#fff;border:1px solid #999;padding:6px;white-space:nowrap}
      .menu:hover .sub{display:block}</style>
      <nav><div class="menu"><span>业务办理</span><div class="sub"><a href="/hover/grades">成绩查询</a></div></div></nav>`),
    "GET /hover/grades": () => { note("grades"); return page("成绩", `<h1>成绩查询</h1>`); },

    // V3: type, then pick from suggestions the page fetches as you type.
    "GET /suggest": () => page("选择城市", `<label>城市 <input id="city" autocomplete="off"></label><ul id="list"></ul>
      <input type="hidden" id="code"><button id="send" type="button">提交</button>`, `
      const city = document.getElementById("city"), list = document.getElementById("list"), code = document.getElementById("code");
      let timer;
      city.addEventListener("input", () => { clearTimeout(timer); timer = setTimeout(async () => {
        const found = await (await fetch("/api/cities?q=" + encodeURIComponent(city.value))).json();
        list.innerHTML = found.map(c => '<li data-code="' + c.code + '" style="cursor:pointer">' + c.name + '</li>').join("");
      }, 300); });
      list.addEventListener("click", e => { const li = e.target.closest("li"); if (!li) return;
        city.value = li.textContent; code.value = li.dataset.code; list.innerHTML = ""; });
      document.getElementById("send").addEventListener("click", () => fetch("/api/city?code=" + code.value));`),
    "GET /api/cities": (req, url) => ({ json: [{ name: "北京市", code: "110000" }, { name: "北京路（广州）", code: "440104" }, { name: "上海市", code: "310000" }]
      .filter(c => c.name.includes(url.searchParams.get("q") || "")) }),
    "GET /api/city": (req, url) => { note("city", { code: url.searchParams.get("code") }); return { json: {} }; },

    // V4: a date picker whose calendar shows the current month (B: a month later).
    "GET /datepick": () => page("预订", `<label>入住日期 <input id="date" readonly placeholder="选择日期"></label><div id="cal" hidden></div>
      <button id="send" type="button">预订</button>`, `
      const month = "${site.version === "B" ? "2027-01" : "2026-12"}";
      const date = document.getElementById("date"), cal = document.getElementById("cal");
      cal.innerHTML = "<b>" + month + "</b><br>" + Array.from({ length: 28 }, (_, i) => '<button type="button" class="day">' + (i + 1) + '</button>').join("");
      date.addEventListener("click", () => { cal.hidden = false; });
      cal.addEventListener("click", e => { const b = e.target.closest(".day"); if (!b) return;
        date.value = month + "-" + String(b.textContent).padStart(2, "0"); cal.hidden = true; });
      document.getElementById("send").addEventListener("click", () => fetch("/api/book?date=" + date.value));`),
    "GET /api/book": (req, url) => { note("book", { date: url.searchParams.get("date") }); return { json: {} }; },

    // V5: an invoice opened as a PDF in a new tab; the demonstration then confirms it.
    "GET /invoices": () => page("发票", `<a id="view" href="/invoice.pdf" target="_blank">查看发票</a> <button id="ok" type="button">确认收票</button>`,
      `document.getElementById("ok").addEventListener("click", () => fetch("/api/received"));`),
    "GET /invoice.pdf": () => ({ pdf: PDF_BYTES, name: "invoice.pdf" }),
    "GET /api/received": () => { note("received"); return { json: {} }; },

    // V6: a QR-code sign-in page (no password field); signed in, it moves on by itself.
    "GET /qr": (req) => /(?:^|;\s*)qr=1/.test(req.headers.cookie || "") ? { redirect: "/qr-home" } : page("统一身份认证 - 扫码登录", `
      <h1>统一身份认证</h1><p>请使用企业微信扫描二维码登录</p><div style="width:120px;height:120px;background:#ddd">二维码</div>
      <button id="scanned" type="button">我已扫码</button>`, `
      document.getElementById("scanned").addEventListener("click", () => { document.cookie = "qr=1; path=/"; location.href = "/qr-home"; });`),
    "GET /qr-home": (req) => !/(?:^|;\s*)qr=1/.test(req.headers.cookie || "") ? { redirect: "/qr" } : page("服务大厅", `
      <h1>服务大厅</h1><button id="cert" type="button">开具在读证明</button>`, `
      document.getElementById("cert").addEventListener("click", () => fetch("/api/cert"));`),
    "GET /api/cert": () => { note("cert"); return { json: {} }; },

    // L13: a form whose next page is on another site the extension may not read
    // (localhost is a different host from 127.0.0.1), like a single sign-on page.
    "GET /sso-start": () => page("门户", `<h1>门户</h1><label>学号 <input id="sid"></label> <a id="out">统一身份认证</a>`,
      `document.getElementById("out").href = "http://[::1]:" + location.port + "/console/overview";`),

    // L14: a form inside a cross-origin iframe (localhost inside 127.0.0.1).
    "GET /frame-host": () => page("报销单", `<h1>报销单</h1><iframe id="pay" style="width:520px;height:180px;border:1px solid #999"></iframe>`,
      `document.getElementById("pay").src = "http://localhost:" + location.port + "/frame-form";`),
    "GET /frame-form": () => page("支付", `<label>金额 <input id="amt"></label> <button id="go" type="button">确认支付</button>`,
      `document.getElementById("go").addEventListener("click", () => fetch("/api/frame?amount=" + encodeURIComponent(document.getElementById("amt").value)));`),
    "GET /api/frame": (req, url) => { note("frame", { amount: url.searchParams.get("amount") }); return { json: {} }; },

    // L15: a sign-in popup that closes itself; the demonstration goes on in the page.
    "GET /popup-start": () => page("设置", `<button id="auth" type="button">授权登录</button>
      <label>备注 <input id="memo"></label> <button id="save" type="button">保存</button>`, `
      document.getElementById("auth").addEventListener("click", () => window.open("/popup-auth", "_blank"));
      document.getElementById("save").addEventListener("click", () => fetch("/api/popup-save?memo=" + encodeURIComponent(document.getElementById("memo").value)));`),
    "GET /popup-auth": () => page("授权", `<button id="ok" type="button">同意授权</button>`,
      `document.getElementById("ok").addEventListener("click", () => fetch("/api/popup-ok").then(() => window.close()));`),
    "GET /api/popup-ok": () => { note("popup-ok"); return { json: {} }; },
    "GET /api/popup-save": (req, url) => { note("popup-save", { memo: url.searchParams.get("memo") }); return { json: {} }; },

    // L16: a link opened in a background tab while the demonstration stays here.
    "GET /bg-start": () => page("偏好", `<a id="doc" href="/console/overview">帮助文档</a> <button id="save" type="button">保存设置</button>`,
      `document.getElementById("save").addEventListener("click", () => fetch("/api/bg-save"));`),
    "GET /api/bg-save": () => { note("bg-save"); return { json: {} }; },

    // L17: "新建" makes a new record (and a new address) every time.
    "GET /reports": () => page("报告", `<button id="new" type="button">新建报告</button>`, `
      document.getElementById("new").addEventListener("click", async () => {
        const { id } = await (await fetch("/api/reports/new", { method: "POST" })).json();
        location.href = "/reports/" + id + "/edit";
      });`),
    "POST /api/reports/new": () => { site.reportSeq = (site.reportSeq || 100) + 1; return { json: { id: site.reportSeq } }; },
    "GET /api/report": (req, url) => { note("report", { id: url.searchParams.get("id"), title: url.searchParams.get("title") }); return { json: {} }; },

    // L12: a portal whose console opens in a new tab; its bills page has two exports.
    "GET /site-home": () => page("官网", `<h1>官网</h1><a href="/console" target="_blank">进入控制台</a>`),
    // Like an app that routes to its start page on load.
    "GET /console": () => page("控制台", `<h1>控制台</h1><nav><a href="/console/bills">账单</a></nav>`,
      `history.replaceState(null, "", "/console/overview");`),
    "GET /console/overview": () => page("控制台", `<h1>控制台</h1><nav><a href="/console/bills">账单</a></nav>`),
    // The top-up export is made by the page (a blob download, no referrer).
    "GET /console/bills": () => page("账单", `<h1>账单</h1>
      <button type="button" id="topup">导出充值账单</button> <a href="/console/bills/gift.csv">导出赠送账单</a>`, `
      document.getElementById("topup").addEventListener("click", async () => {
        const text = await (await fetch("/console/bills/topup.csv")).text();
        const a = document.createElement("a");
        a.href = URL.createObjectURL(new Blob([text], { type: "text/csv" }));
        a.download = "topup.csv";
        a.click();
      });`),
    "GET /console/bills/topup.csv": () => { note("bill", { which: "topup" }); return { file: "topup\n500\n", name: "topup.csv" }; },
    "GET /console/bills/gift.csv": () => { note("bill", { which: "gift" }); return { file: "gift\n10\n", name: "gift.csv" }; },

    // L11: 个税住房租金专项附加扣除 — fields from a contract, a receipt, and the user.
    "GET /tax/rent": () => page("住房租金专项附加扣除", `
      <h1>住房租金专项附加扣除填报</h1><form id="f">
      <div><label>出租方类型 <select name="lessorType"><option>个人</option><option>单位</option></select></label></div>
      <div><label>出租方姓名或名称 <input name="lessor"></label></div>
      <div><label>房屋坐落地址 <input name="address" size="40"></label></div>
      <div><label>租赁期起 <input name="start" placeholder="YYYY-MM-DD"></label> <label>租赁期止 <input name="end" placeholder="YYYY-MM-DD"></label></div>
      <div><label>月租金（元） <input name="rent"></label></div>
      <div><label>租赁合同编号 <input name="contractNo"></label></div>
      <div><label>主要工作城市 <select name="city"><option value="">请选择</option><option>上海</option><option>北京</option><option>深圳</option><option>杭州</option></select></label></div>
      <div><label>联系电话 <input name="phone"></label></div>
      <div><label>租赁合同 <input type="file" name="contract" accept=".pdf"></label></div>
      <div><label>租金支付凭证 <input type="file" name="proof" accept=".jpg,.jpeg,.png,.pdf"></label></div>
      </form><button type="button" id="send">提交填报</button><p id="out"></p>`, `
      document.getElementById("send").addEventListener("click", async () => {
        await fetch("/api/tax-rent", { method: "POST", body: new FormData(document.getElementById("f")) });
        document.getElementById("out").textContent = "已提交";
      });`),
    "POST /api/tax-rent": (req, url, body) => {
      const parts = {};
      for (const m of body.matchAll(/name="([^"]+)"(?:; filename="([^"]*)")?\r\n(?:Content-Type: [^\r\n]+\r\n)?\r\n([\s\S]*?)\r\n--/g)) {
        parts[m[1]] = m[2] === undefined ? m[3] : m[2];
      }
      note("rent", parts);
      return { json: {} };
    },

    // L9: version B re-sorts the rows and version C drops the demonstrated record.
    "GET /team": () => {
      let rows = site.team;
      if (site.version === "B") rows = [{ id: 5, name: "孙七", role: "运维" }, ...rows].sort((a, b) => b.name.localeCompare(a.name, "zh"));
      if (site.version === "C") rows = rows.filter(row => row.id !== 2);
      return page("团队", `<h1>团队成员</h1><table border="1"><tbody>${rows.map(r => `<tr><td>${r.name}</td><td>${r.role}</td><td><button type="button" data-id="${r.id}">编辑</button></td></tr>`).join("")}</tbody></table>
        <div id="editor" hidden><label>职位 <input id="role"></label><button id="ok" type="button">保存职位</button></div>`, `
        let current;
        for (const b of document.querySelectorAll("button[data-id]")) b.addEventListener("click", () => { current = b.dataset.id; document.getElementById("editor").hidden = false; document.getElementById("role").value = b.closest("tr").children[1].textContent; });
        document.getElementById("ok").addEventListener("click", () => fetch("/api/team?id=" + current + "&role=" + encodeURIComponent(document.getElementById("role").value), { method: "POST" }));`);
    },
    "POST /api/team": (req, url) => {
      const id = url.searchParams.get("id"), role = url.searchParams.get("role");
      // Saved for real: the row reads differently on the next run.
      const member = site.team.find(m => String(m.id) === id);
      if (member) member.role = role;
      note("team", { id, role });
      return { json: {} };
    },
  };
}
