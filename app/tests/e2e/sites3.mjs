// Fixtures for run4.mjs: whole flows that combine several patterns real sites use.
const PDF = "%PDF-1.4\n1 0 obj<</Type/Catalog/Pages 2 0 R>>endobj\n2 0 obj<</Type/Pages/Kids[3 0 R]/Count 1>>endobj\n3 0 obj<</Type/Page/Parent 2 0 R/MediaBox[0 0 300 200]>>endobj\ntrailer<</Root 1 0 R>>\n%%EOF\n";
const cookie = (req, name) => new RegExp(`(?:^|;\\s*)${name}=1`).test(req.headers.cookie || "");

export function moreRoutes({ site, note, page }) {
  return {
    // C1: hover menu → service page in a new tab → cross-origin iframe form → confirm.
    "GET /p1/portal": () => page("办事大厅", `<style>.menu{position:relative;display:inline-block;padding:6px;border:1px solid #ccc}
      .menu .sub{display:none;position:absolute;top:100%;left:0;background:#fff;border:1px solid #999;padding:6px;white-space:nowrap}
      .menu:hover .sub{display:block}</style>
      <nav><div class="menu"><span>办事大厅</span><div class="sub"><a href="/p1/apply" target="_blank">出差申请</a></div></div></nav>`),
    "GET /p1/apply": () => page("出差申请", `<h1>出差申请</h1><iframe id="form" style="width:560px;height:200px;border:1px solid #999"></iframe>`,
      `document.getElementById("form").src = "http://localhost:" + location.port + "/p1/form";`),
    "GET /p1/form": () => page("申请表", `<label>出差城市 <input id="city"></label> <button id="go" type="button">提交申请</button><p id="out"></p>`, `
      document.getElementById("go").addEventListener("click", () => {
        if (!confirm("确认提交出差申请？")) { document.getElementById("out").textContent = "已取消"; return; }
        fetch("/api/p1?city=" + encodeURIComponent(document.getElementById("city").value));
      });`),
    "GET /api/p1": (req, url) => { note("p1", { city: url.searchParams.get("city") }); return { json: {} }; },

    // C2: QR sign-in → hall → booking with a city suggestion list, a date picker and
    // a submit button that ignores script-made clicks.
    "GET /p2/login": (req) => cookie(req, "p2") ? { redirect: "/p2/hall" } : page("统一身份认证", `
      <h1>统一身份认证</h1><p>请使用企业微信扫码</p><div style="width:100px;height:100px;background:#ddd"></div>
      <button id="done" type="button">扫码登录完成</button>`, `
      document.getElementById("done").addEventListener("click", () => { document.cookie = "p2=1; path=/"; location.href = "/p2/hall"; });`),
    "GET /p2/hall": (req) => !cookie(req, "p2") ? { redirect: "/p2/login" } : page("服务大厅", `<h1>服务大厅</h1><a href="/p2/book">场地预约</a>`),
    "GET /p2/book": (req) => !cookie(req, "p2") ? { redirect: "/p2/login" } : page("场地预约", `
      <label>城市 <input id="city" autocomplete="off"></label><ul id="list"></ul><input type="hidden" id="code">
      <label>日期 <input id="date" readonly placeholder="选择日期"></label><div id="cal" hidden></div>
      <button id="send" type="button">提交预约</button><p id="out"></p>`, `
      const city = document.getElementById("city"), list = document.getElementById("list"), code = document.getElementById("code");
      let timer;
      city.addEventListener("input", () => { clearTimeout(timer); timer = setTimeout(async () => {
        const found = await (await fetch("/api/cities?q=" + encodeURIComponent(city.value))).json();
        list.innerHTML = found.map(c => '<li data-code="' + c.code + '" style="cursor:pointer">' + c.name + '</li>').join("");
      }, 300); });
      list.addEventListener("click", e => { const li = e.target.closest("li"); if (!li) return;
        city.value = li.textContent; code.value = li.dataset.code; list.innerHTML = ""; });
      const date = document.getElementById("date"), cal = document.getElementById("cal");
      cal.innerHTML = Array.from({ length: 28 }, (_, i) => '<button type="button" class="day">' + (i + 1) + '</button>').join("");
      date.addEventListener("click", () => { cal.hidden = false; });
      cal.addEventListener("click", e => { const b = e.target.closest(".day"); if (!b) return;
        date.value = "2026-12-" + String(b.textContent).padStart(2, "0"); cal.hidden = true; });
      document.getElementById("send").addEventListener("click", e => {
        if (!e.isTrusted) { document.getElementById("out").textContent = "请勿使用脚本提交"; return; }
        fetch("/api/p2?code=" + code.value + "&date=" + date.value);
      });`),
    "GET /api/p2": (req, url) => { note("p2", { code: url.searchParams.get("code"), date: url.searchParams.get("date") }); return { json: {} }; },

    // C3: a single-page app with hash routes; version B adds an order on top and
    // re-sorts the list.
    "GET /p3/app": () => page("工单系统", `<div id="view"></div>`, `
      const view = document.getElementById("view");
      async function render() {
        const route = location.hash.slice(1) || "/orders";
        const detail = route.match(/^\\/orders\\/(\\d+)$/);
        if (detail) {
          view.innerHTML = '<h1>订单 ' + detail[1] + '</h1><label>备注 <textarea id="memo"></textarea></label> <button id="save" type="button">保存备注</button> <a href="#/orders">返回列表</a>';
          document.getElementById("save").addEventListener("click", () =>
            fetch("/api/p3?id=" + detail[1] + "&memo=" + encodeURIComponent(document.getElementById("memo").value)));
          return;
        }
        const orders = await (await fetch("/api/p3/orders")).json();
        view.innerHTML = '<h1>订单列表</h1><table border="1"><tbody>' + orders.map(o =>
          '<tr><td>订单 ' + o.id + '</td><td>' + o.status + '</td><td><button type="button" data-id="' + o.id + '">处理</button></td></tr>').join("") + '</tbody></table>';
        for (const b of view.querySelectorAll("button[data-id]")) b.addEventListener("click", () => { location.hash = "#/orders/" + b.dataset.id; });
      }
      addEventListener("hashchange", render);
      render();`),
    "GET /api/p3/orders": () => {
      const orders = [{ id: 1031, status: "待处理" }, { id: 1032, status: "已完成" }, { id: 1033, status: "待处理" }];
      return { json: site.version === "B" ? [{ id: 1040, status: "待处理" }, ...orders].reverse() : orders };
    },
    "GET /api/p3": (req, url) => { note("p3", { id: url.searchParams.get("id"), memo: url.searchParams.get("memo") }); return { json: {} }; },

    // C4: export through a custom modal (format radios) as a page-made download, a
    // print preview PDF in a new tab, then archive with a script-proof button.
    "GET /p4/reports": () => page("月报", `<h1>十二月月报</h1>
      <button id="export" type="button">导出</button> <a id="print" href="/p4/print.pdf" target="_blank">打印预览</a>
      <button id="archive" type="button">标记已归档</button><p id="out"></p>
      <div id="modal" role="dialog" hidden style="position:fixed;top:80px;left:80px;background:#fff;border:1px solid #333;padding:12px">
        <p>选择格式</p>
        <label style="cursor:pointer"><input type="radio" name="fmt" value="csv" checked> CSV</label>
        <label style="cursor:pointer"><input type="radio" name="fmt" value="xlsx"> Excel</label>
        <button id="confirm" type="button">确认导出</button></div>`, `
      const modal = document.getElementById("modal");
      document.getElementById("export").addEventListener("click", () => { modal.hidden = false; });
      document.getElementById("confirm").addEventListener("click", async () => {
        const fmt = document.querySelector("input[name=fmt]:checked").value;
        const text = await (await fetch("/api/p4/export?fmt=" + fmt)).text();
        const a = document.createElement("a");
        a.href = URL.createObjectURL(new Blob([text]));
        a.download = "report." + fmt;
        a.click();
        modal.hidden = true;
      });
      document.getElementById("archive").addEventListener("click", e => {
        if (!e.isTrusted) { document.getElementById("out").textContent = "请勿使用脚本操作"; return; }
        fetch("/api/p4/archive");
      });`),
    "GET /p4/print.pdf": () => ({ pdf: PDF, name: "print.pdf" }),
    "GET /api/p4/export": (req, url) => { note("p4-export", { fmt: url.searchParams.get("fmt") }); return { json: `format=${url.searchParams.get("fmt")}` }; },
    "GET /api/p4/archive": () => { note("p4-archive"); return { json: {} }; },
  };
}
