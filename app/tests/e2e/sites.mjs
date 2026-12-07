// Fixture websites for the workflow end-to-end tests. Each one exercises a page
// pattern that is hard to replay. `site.version` switches some of them to a "B"
// variant that simulates a redesign, a slower load, or an overlay.
import http from "node:http";
import { extraRoutes } from "./sites2.mjs";
import { moreRoutes } from "./sites3.mjs";

const page = (title, body, script = "") => `<!doctype html><html lang="zh-CN"><head><meta charset="utf-8"><title>${title}</title>
<style>body{font:14px system-ui;margin:24px;min-height:1400px} button,input,select,textarea{font:inherit;margin:4px}
.row{display:flex;gap:8px;align-items:center;margin:8px 0}</style></head><body>${body}<script>${script}</script></body></html>`;

export function startSites() {
  const site = { version: "A", log: [], notes: [], sessions: new Set(), port: 0 };
  site.reset = version => { site.version = version; };
  const note = (kind, data = {}) => site.log.push({ kind, ...data, version: site.version, at: Date.now() });

  const routes = {
    // 1. A single-page search: Enter in a box with no form, history.pushState, filters.
    "GET /spa": () => page("文档搜索", `
      <h1>文档搜索</h1>
      <div class="row"><input id="q" aria-label="搜索文档" placeholder="输入关键词后回车">
        <span role="tablist"><button role="tab" data-type="all">全部</button><button role="tab" data-type="doc">文档</button><button role="tab" data-type="api">API</button></span></div>
      <ul id="results"></ul>`, `
      let type = "all";
      async function run() {
        const term = document.getElementById("q").value;
        history.pushState({}, "", "/spa?q=" + encodeURIComponent(term) + "&type=" + type);
        const items = await (await fetch("/api/search?q=" + encodeURIComponent(term) + "&type=" + type)).json();
        document.getElementById("results").innerHTML = items.map(i => '<li><a target="_blank" href="/doc/' + i.id + '">' + i.title + '</a></li>').join("");
      }
      document.getElementById("q").addEventListener("keydown", e => { if (e.key === "Enter") { e.preventDefault(); run(); } });
      for (const tab of document.querySelectorAll("[role=tab]")) tab.addEventListener("click", () => { type = tab.dataset.type; run(); });`),
    "GET /api/search": (req, url) => {
      const q = url.searchParams.get("q"), type = url.searchParams.get("type");
      note("search", { q, type });
      return { json: ["入门", "进阶", "参考"].map((s, i) => ({ id: `${encodeURIComponent(q)}-${i}`, title: `${q} ${s}（${type}）` })) };
    },

    // 2. A classic form that posts and redirects back to the very same URL.
    "GET /notes": () => page("笔记", `
      <h1>笔记</h1><ul>${site.notes.map(n => `<li>${n}</li>`).join("")}</ul>
      <form method="post" action="/notes"><label for="body">内容</label><textarea id="body" name="body"></textarea><button>保存</button></form>
      <button type="button" id="export">导出全部</button><p id="status"></p>`, `
      document.getElementById("export").addEventListener("click", async () => {
        const r = await (await fetch("/notes/export", { method: "POST" })).json();
        document.getElementById("status").textContent = "已导出 " + r.count + " 条";
      });`),
    "POST /notes": (req, url, body) => {
      const text = new URLSearchParams(body).get("body") || "";
      site.notes.push(text);
      note("note", { text });
      return { redirect: "/notes" };
    },
    "POST /notes/export": () => { note("export", { count: site.notes.length, last: site.notes.at(-1) }); return { json: { count: site.notes.length } }; },

    // 3. A signed-in area that redirects to a login page.
    "GET /login": (req) => site.sessions.has(sessionOf(req)) ? { redirect: "/app/home" } : page("登录", `
      <h1>登录</h1><form method="post" action="/login">
      <label>用户名 <input name="user" autocomplete="username"></label>
      <label>密码 <input name="password" type="password" autocomplete="current-password"></label>
      <button>登录</button></form>`),
    "POST /login": (req, url, body) => {
      const form = new URLSearchParams(body);
      if (form.get("user") !== "rikka" || form.get("password") !== "fixture-pass") return { redirect: "/login" };
      const id = Math.random().toString(36).slice(2);
      site.sessions.add(id);
      note("login");
      return { redirect: "/app/home", cookie: `sid=${id}; Path=/; HttpOnly` };
    },
    "GET /app/home": (req) => !site.sessions.has(sessionOf(req)) ? { redirect: "/login" } : page("首页", `
      <h1>欢迎回来</h1><nav><a href="/app/reports">月度报表</a> <a href="/app/settings">设置</a></nav>`),
    "GET /app/reports": (req) => !site.sessions.has(sessionOf(req)) ? { redirect: "/login" } : page("月度报表", `
      <h1>月度报表</h1><label>月份 <select id="month"><option>2026-10</option><option>2026-11</option><option>2026-12</option></select></label>
      <button id="gen" type="button">生成报表</button><p id="out"></p>`, `
      document.getElementById("gen").addEventListener("click", async () => {
        const m = document.getElementById("month").value;
        await fetch("/api/report?month=" + m, { method: "POST" });
        document.getElementById("out").textContent = "已生成 " + m;
      });`),
    "POST /api/report": (req, url) => { note("report", { month: url.searchParams.get("month"), signedIn: site.sessions.has(sessionOf(req)) }); return { json: {} }; },

    // 4. Web components: the controls live two shadow roots deep.
    "GET /shadow": () => page("天气", `<h1>天气查询</h1><app-shell></app-shell><p id="out"></p>`, `
      customElements.define("search-card", class extends HTMLElement {
        connectedCallback() {
          const root = this.attachShadow({ mode: "open" });
          root.innerHTML = '<label>城市 <input id="city"></label><button id="go">查询天气</button>';
          root.getElementById("go").addEventListener("click", async () => {
            const city = root.getElementById("city").value;
            await fetch("/api/weather?city=" + encodeURIComponent(city));
            document.getElementById("out").textContent = city + "：晴";
          });
        }
      });
      customElements.define("app-shell", class extends HTMLElement {
        connectedCallback() { this.attachShadow({ mode: "open" }).innerHTML = "<section><search-card></search-card></section>"; }
      });`),
    "GET /api/weather": (req, url) => { note("weather", { city: url.searchParams.get("city") }); return { json: {} }; },

    // 5. A custom dropdown that opens on mousedown and ignores plain clicks; in
    //    version B its options render after a delay.
    "GET /dropdown": () => page("设置", `
      <h1>通知设置</h1>
      <div class="row">优先级 <div id="combo" role="combobox" tabindex="0" aria-expanded="false" style="border:1px solid #888;padding:4px 10px;cursor:pointer">请选择</div></div>
      <div id="list" role="listbox" hidden></div>
      <button id="save" type="button">保存设置</button>`, `
      const combo = document.getElementById("combo"), list = document.getElementById("list");
      let value = null;
      combo.addEventListener("mousedown", e => {
        e.preventDefault();
        const open = list.hidden;
        list.hidden = !open;
        combo.setAttribute("aria-expanded", String(open));
        if (open) setTimeout(() => {
          list.innerHTML = ["低", "中", "高"].map(v => '<div role="option" style="padding:4px;cursor:pointer">' + v + '</div>').join("");
          for (const o of list.children) o.addEventListener("click", () => { value = o.textContent; combo.textContent = value; list.hidden = true; });
        }, ${"${DELAY}"});
      });
      document.getElementById("save").addEventListener("click", () => fetch("/api/priority?value=" + encodeURIComponent(value || ""), { method: "POST" }));`),
    "POST /api/priority": (req, url) => { note("priority", { value: url.searchParams.get("value") }); return { json: {} }; },

    // 6. A redesign between recording and replay: generated ids change, a counter in
    //    a label changes, buttons are reordered and a look-alike button appears.
    "GET /mail": () => {
      const b = site.version === "B";
      const archive = `<button id=":r${b ? 9 : 3}:" data-act="archive">归档 (${b ? 5 : 3})</button>`;
      const read = `<button id=":r${b ? 7 : 4}:" data-act="read">标为已读</button>`;
      const all = b ? `<button id=":r8:" data-act="archive-all">全部归档</button>` : "";
      return page("收件箱", `
        <h1>收件箱</h1><div class="row" role="toolbar">${b ? all + read + archive : archive + read}</div>
        <div class="row"><label for=":r${b ? 12 : 5}:">订单备注${b ? "：" : ""}</label><input id=":r${b ? 12 : 5}:"></div>
        <p id="out"></p>`, `
        for (const btn of document.querySelectorAll("[data-act]")) btn.addEventListener("click", () => {
          const input = document.querySelector("input");
          fetch("/api/mail?act=" + btn.dataset.act + "&note=" + encodeURIComponent(input.value), { method: "POST" });
          document.getElementById("out").textContent = "完成：" + btn.dataset.act;
        });`);
    },
    "POST /api/mail": (req, url) => { note("mail", { act: url.searchParams.get("act"), note: url.searchParams.get("note") }); return { json: {} }; },

    // 7. A shop where version B shows a consent banner over the checkout button
    //    for a few seconds.
    "GET /shop": () => page("商店", `
      <h1>机械键盘</h1><label>数量 <input id="qty" type="number" value="1" min="1"></label>
      <div style="position:fixed;bottom:40px;left:0;right:0;text-align:center"><button id="buy" type="button">提交订单</button></div>
      ${site.version !== "A" ? `<div id="consent" style="position:fixed;bottom:0;left:0;right:0;height:140px;background:#222;color:#fff;z-index:9;padding:20px">本站使用 Cookie 改善体验……</div>` : ""}`, `
      const consent = document.getElementById("consent");
      if (consent && ${site.version === "B"}) setTimeout(() => consent.remove(), 3500);
      document.getElementById("buy").addEventListener("click", () => fetch("/api/order?qty=" + document.getElementById("qty").value, { method: "POST" }));`),
    "POST /api/order": (req, url) => { note("order", { qty: url.searchParams.get("qty") }); return { json: {} }; },

    "GET /folder": () => page("文件夹", '<button id="create">新建文件夹</button>', `
      document.getElementById("create").onclick = () => {
        const name = prompt("文件夹名称", "Untitled");
        if (name !== null) void fetch("/api/folder", { method: "POST", body: name });
      };`),
    "POST /api/folder": (req, url, body) => { note("folder", { name: body }); return { json: {} }; },

    // 8. A rich editor that keeps its own model (it ignores DOM writes) and a chat
    //    box that sends on Enter.
    "GET /compose": () => page("写作", `
      <h1>写作</h1><div id="editor" contenteditable="true" aria-label="正文" style="border:1px solid #888;min-height:60px;padding:6px"></div>
      <button id="save" type="button">存为草稿</button>
      <h2>团队聊天</h2><textarea id="chat" aria-label="聊天消息" placeholder="回车发送"></textarea>`, `
      const editor = document.getElementById("editor");
      let model = "";
      editor.addEventListener("beforeinput", e => {
        e.preventDefault();
        const whole = getSelection().toString().length >= model.length && model.length > 0;
        if (e.inputType === "insertText" || e.inputType === "insertReplacementText") model = whole ? (e.data || "") : model + (e.data || "");
        else if (e.inputType.startsWith("delete")) model = whole ? "" : model.slice(0, -1);
        editor.textContent = model;
        const range = document.createRange(); range.selectNodeContents(editor); range.collapse(false);
        getSelection().removeAllRanges(); getSelection().addRange(range);
        editor.dispatchEvent(new Event("input", { bubbles: true }));
      });
      document.getElementById("save").addEventListener("click", () => fetch("/api/draft", { method: "POST", body: model }));
      const chat = document.getElementById("chat");
      chat.addEventListener("keydown", e => {
        if (e.key === "Enter" && !e.shiftKey) { e.preventDefault(); fetch("/api/chat", { method: "POST", body: chat.value }); chat.value = ""; }
      });`),
    "POST /api/draft": (req, url, body) => { note("draft", { text: body }); return { json: {} }; },
    "POST /api/chat": (req, url, body) => { note("chat", { text: body }); return { json: {} }; },

    // 9. A page whose usable form appears long before it finishes loading.
    "GET /slow": () => page("报销", `
      <h1>报销申请</h1><img src="/slow-asset.png" width="10" height="10" alt="">
      <label>金额 <input id="amount" inputmode="decimal"></label>
      <button id="apply" type="button">提交申请</button>`, `
      document.getElementById("apply").addEventListener("click", () => fetch("/api/claim?amount=" + document.getElementById("amount").value, { method: "POST" }));`),
    "GET /slow-asset.png": async () => { await new Promise(r => setTimeout(r, 7000)); return { png: true }; },
    "POST /api/claim": (req, url) => { note("claim", { amount: url.searchParams.get("amount") }); return { json: {} }; },

    // 10. An export page: a styled checkbox (the real input is hidden under its
    //     label), a multi-select and a link whose response is a file download.
    "GET /export": () => page("导出", `
      <h1>导出报表</h1>
      <label style="position:relative;display:inline-flex;gap:6px;cursor:pointer">
        <input id="agree" type="checkbox" style="position:absolute;opacity:0;width:16px;height:16px;margin:0">
        <span style="width:16px;height:16px;border:1px solid #333;display:inline-block"></span><span>我同意导出条款</span></label>
      <div><label>字段 <select id="fields" multiple size="4"><option value="name">姓名</option><option value="dept">部门</option><option value="salary">薪资</option><option value="phone">电话</option></select></label></div>
      <a id="dl" href="/export/report.csv" aria-disabled="true">下载报表</a>`, `
      const agree = document.getElementById("agree"), fields = document.getElementById("fields"), dl = document.getElementById("dl");
      const update = () => {
        dl.href = "/export/report.csv?fields=" + Array.from(fields.selectedOptions, o => o.value).join(",");
        dl.setAttribute("aria-disabled", String(!agree.checked));
      };
      agree.addEventListener("change", update); fields.addEventListener("change", update);
      dl.addEventListener("click", e => { if (!agree.checked) e.preventDefault(); });`),
    "GET /export/report.csv": (req, url) => {
      const fields = url.searchParams.get("fields") || "";
      note("download", { fields });
      return { file: `${fields}\nrow1\n`, name: "report.csv" };
    },
  };

  Object.assign(routes, extraRoutes({ site, note, page, sessionOf }), moreRoutes({ site, note, page }));

  function sessionOf(req) {
    return /(?:^|;\s*)sid=([^;]+)/.exec(req.headers.cookie || "")?.[1];
  }

  const server = http.createServer(async (req, res) => {
    // Always a fixed length: simple HTTP clients (the Rust tests) don't speak chunked.
    const writeHead = res.writeHead.bind(res);
    const end = res.end.bind(res);
    let staged = null;
    res.writeHead = (status, headers = {}) => { staged = [status, { ...headers }]; return res; };
    res.end = (data, ...rest) => {
      const [status, headers] = staged || [res.statusCode, {}];
      headers["Content-Length"] = data === undefined ? 0 : Buffer.byteLength(data);
      res.writeHead = writeHead;
      writeHead(status, headers);
      return end(data, ...rest);
    };
    const url = new URL(req.url, "http://127.0.0.1");
    const chunks = [];
    for await (const chunk of req) chunks.push(chunk);
    const body = Buffer.concat(chunks).toString("utf8");
    // Test controls for drivers that cannot reach this process directly (Rust tests).
    if (url.pathname === "/__log") { res.setHeader("Content-Type", "application/json"); res.end(JSON.stringify(site.log)); return; }
    if (url.pathname === "/__version") { site.reset(url.searchParams.get("v") || "A"); res.writeHead(200); res.end("ok"); return; }
    if (url.pathname.startsWith("/doc/")) {
      const id = decodeURIComponent(url.pathname.slice(5));
      note("doc", { id });
      res.writeHead(200, { "Content-Type": "text/html; charset=utf-8" });
      res.end(page(id, `<h1>文档 ${id}</h1><p>正文</p>`));
      return;
    }
    // L17: a record's own page (/reports/101/edit).
    const report = url.pathname.match(/^\/reports\/(\d+)\/edit$/);
    if (report && req.method === "GET") {
      res.writeHead(200, { "Content-Type": "text/html; charset=utf-8" });
      res.end(page(`报告 ${report[1]}`, `<h1>编辑报告 ${report[1]}</h1><label>标题 <input id="title"></label> <button id="save" type="button">保存报告</button>`,
        `document.getElementById("save").addEventListener("click", () => fetch("/api/report?id=${report[1]}&title=" + encodeURIComponent(document.getElementById("title").value)));`));
      return;
    }
    const handler = routes[`${req.method} ${url.pathname}`];
    if (!handler) { res.writeHead(404); res.end("not found"); return; }
    let result = await handler(req, url, body);
    if (typeof result === "string") result = { html: result.replace("${DELAY}", site.version === "B" ? "600" : "0") };
    const headers = {};
    if (result.cookie) headers["Set-Cookie"] = result.cookie;
    if (result.redirect) { res.writeHead(303, { ...headers, Location: result.redirect }); res.end(); return; }
    if (result.json) { res.writeHead(200, { ...headers, "Content-Type": "application/json" }); res.end(JSON.stringify(result.json)); return; }
    if (result.png) {
      res.writeHead(200, { "Content-Type": "image/png" });
      res.end(Buffer.from("iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAQAAAC1HAwCAAAAC0lEQVR42mNkYAAAAAYAAjCB0C8AAAAASUVORK5CYII=", "base64"));
      return;
    }
    if (result.pdf) {
      // Shown in the browser (its PDF viewer), not downloaded.
      res.writeHead(200, { "Content-Type": "application/pdf", "Content-Disposition": `inline; filename="${result.name}"` });
      res.end(result.pdf);
      return;
    }
    if (result.file) {
      res.writeHead(200, { "Content-Type": "text/csv", "Content-Disposition": `attachment; filename="${result.name}"` });
      res.end(result.file);
      return;
    }
    res.writeHead(200, { ...headers, "Content-Type": "text/html; charset=utf-8" });
    res.end(result.html);
  });
  // Every loopback name (127.0.0.1, localhost, [::1]): separate sites for the browser.
  return new Promise(resolve => server.listen(0, "::", () => {
    site.port = server.address().port;
    site.url = path => `http://127.0.0.1:${site.port}${path}`;
    site.close = () => server.close();
    site.find = (kind, predicate = () => true) => site.log.filter(entry => entry.kind === kind && predicate(entry));
    site.note = note;
    resolve(site);
  }));
}
