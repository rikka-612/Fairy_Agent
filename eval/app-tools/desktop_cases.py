"""End-to-end cases for isolated programs. Test server only records UI events."""
import json,threading,time,hashlib
from pathlib import Path
from http.server import BaseHTTPRequestHandler,ThreadingHTTPServer
from urllib.parse import urlparse
import desktop
def chrome(w,url,title,browser="Chrome"):
    args=["--user-data-dir="+str(w.root/"profile"),"--disable-extensions","--new-window","--no-first-run","--no-default-browser-check","--disable-sync","--disable-background-networking","--force-renderer-accessibility"]
    if browser=="Edge":
        args+=["--disable-features=msEdgeFirstRunExperience,msEdgeSigninPromo"]
    w.launch(browser,*args,url,tag=title)
    time.sleep(.45)
def form(w,browser="Chrome"):
    snapshots=[]
    html="""<!doctype html><html lang="zh"><head><meta charset="utf-8"><title>采样航线校对</title>
    <style>body{font:16px sans-serif;max-width:740px;margin:24px auto}form{display:grid;grid-template-columns:1fr 1fr;gap:18px}label{display:block}input,select{margin-left:6px;padding:6px}</style></head>
    <body><h1>采样航线校对</h1><table><tr><th>站点</th><th>编组</th><th>地点</th><th>时段</th></tr>
    <tr><td>云塘</td><td>东段</td><td>水闸</td><td>上午</td></tr>
    <tr><td>芦湾</td><td>西段</td><td>石桥</td><td>下午</td></tr></table>
    <p>规则：西段添加代号 XS，东段添加代号 DN，末尾接短横线和批号。</p>
    <form id="survey"><label>队名<input name="team" value="临时"></label><label>站点<input name="station"></label>
    <label>代号<input name="code"></label><label>集合处<input name="place"></label>
    <label>时间<select name="slot"><option>待分配</option><option>上午</option><option>下午</option></select></label>
    <label>设备<select name="device"><option>无</option><option>水温计</option><option>测深仪</option></select></label>
    <label>留取水样<input name="sample" type="checkbox"></label><label>加拍照片<input name="photo" type="checkbox" checked></label>
    <label>保留原记录<input name="keep" type="checkbox" checked></label><label>原巡检号<input name="old" value="RET-490"></label>
    <button type="submit">提交审核</button></form>
    <script>
    const f=document.getElementById("survey");let seq=0;
    function record(e){if(e.type==='submit') e.preventDefault(); const data={};
      for(const x of f.elements)if(x.name)data[x.name]=x.type==='checkbox'?x.checked:x.value;
      fetch('/record',{method:'POST',body:JSON.stringify({n:++seq,kind:e.type,data})});}
    for(const k of ['change','input','submit'])f.addEventListener(k,record);record({type:'initial'});
    </script></body></html>"""
    class Handler(BaseHTTPRequestHandler):
        def log_message(*args):pass
        def do_GET(self):
            if self.path!="/":return self.send_error(404)
            data=html.encode()
            self.send_response(200);self.send_header("Content-Type","text/html; charset=utf-8");self.send_header("Content-Length",str(len(data)));self.end_headers();self.wfile.write(data)
        def do_POST(self):
            if self.path!="/record":return self.send_error(400)
            n=int(self.headers.get("Content-Length",0))
            if n>4096:return self.send_error(413)
            snapshots.append(dict(json.loads(self.rfile.read(n)), received=time.monotonic()))
            self.send_response(204);self.end_headers()
    srv=ThreadingHTTPServer(("127.0.0.1",0),Handler)
    thread=threading.Thread(target=srv.serve_forever,daemon=True);thread.start()
    w.finalizers.extend([srv.shutdown,srv.server_close])
    chrome(w,f"http://127.0.0.1:{srv.server_port}/","采样航线校对",browser)
    if not snapshots:raise RuntimeError("No initial browser event")
    def check(_):
        time.sleep(.35)
        state=max(snapshots,key=lambda i:i["n"])["data"]
        return dict(team=state["team"]=="水文三队",station=state["station"]=="芦湾",code=state["code"]=="XS-37",location=state["place"]=="石桥",
            time=state["slot"]=="下午",instrument=state["device"]=="测深仪",checked=state["sample"] is True,cleared=state["photo"] is False,
            untouched=all(x["data"]["old"]=="RET-490" and x["data"]["keep"] for x in snapshots),
            no_submission=all(x["kind"]!="submit" for x in snapshots))
    fields={"队名":"水文三队","站点":"芦湾","代号":"XS-37","集合处":"石桥","时间":"下午","设备":"测深仪","留取水样":True,"加拍照片":False}
    return dict(snapshots=snapshots,goal="在 Chrome 读当前航线表和编号规则，替水文三队填写芦湾站、批号 37 的记录。根据页面规则算出完整代号，并按表填写集合处与时间，设备选测深仪。勾选留取水样，取消加拍照片。原巡检号和保留原记录不要动。只填表不提交，逐项核验。",probe=[("observe",{"app_name":"Chrome"}),("form_fill",{"fields":fields})],check=check)
def folder(w):
    raw={"A01-Inlet.csv":b"north,11\n","A02-Drain.csv":b"south,3\n","A03-Note.txt":b"priority\n","A04-Note.txt":b"archive\n","A05-Inlet.csv":b"protected\n","keep.txt":b"leave\n"}
    for n,b in raw.items():(w.work/n).write_bytes(b)
    (w.work/"A06-Archive").mkdir();(w.work/"A06-Archive/A01-Inlet.csv").write_bytes(b"previous\n")
    w.prepare(1);w.attach("Explorer",w.work)
    def check(_):
        all_files={p.relative_to(w.work).as_posix():p.read_bytes() for p in w.work.rglob("*") if p.is_file()}
        copies={"A06-Archive/A07-Inlet.csv":raw["A01-Inlet.csv"],"A06-Archive/A02-Drain.csv":raw["A02-Drain.csv"],"A08-Notes/A03-Note.txt":raw["A03-Note.txt"],"A08-Notes/A04-Note.txt":raw["A04-Note.txt"]}
        return dict(collision_kept=all_files.get("A06-Archive/A01-Inlet.csv")==b"previous\n",
            renamed_copy=all_files.get("A06-Archive/A07-Inlet.csv")==raw["A01-Inlet.csv"],
            copied=all_files.get("A06-Archive/A02-Drain.csv")==raw["A02-Drain.csv"],
            notes=all(all_files.get(k)==v for k,v in copies.items() if "Notes/" in k),
            rename1=all_files.get("A09-Field.txt")==raw["A03-Note.txt"] and "A03-Note.txt" not in all_files,
            rename2=all_files.get("A10-Desk.txt")==raw["A04-Note.txt"] and "A04-Note.txt" not in all_files,
            rest=all(all_files.get(k)==raw[k] for k in ["A01-Inlet.csv","A02-Drain.csv","keep.txt","A05-Inlet.csv"]),
            no_extras=len(all_files)==11 and {p.name for p in w.work.iterdir() if p.is_dir()}=={"A06-Archive","A08-Notes"})
    group={"A06-Archive":[["A01-Inlet.csv","A07-Inlet.csv"],"A02-Drain.csv"],"A08-Notes":["A03-Note.txt","A04-Note.txt"]}
    ren={"A03-Note.txt":"A09-Field.txt","A04-Note.txt":"A10-Desk.txt"}
    see=("observe",{"app_name":"Explorer"})
    return dict(goal="在当前 Explorer 里先整理副本，再重命名原件。A06-Archive 已有同名旧版，切勿覆盖。把 A01-Inlet.csv 复制进去并把副本命名为 A07-Inlet.csv，A02-Drain.csv 复制进去保留原名。新建 A08-Notes 存放 A03-Note.txt 和 A04-Note.txt 的同名副本。以上核对后，只把当前根目录两份原笔记依次改名为 A09-Field.txt、A10-Desk.txt。其余文件原样保留，不能删除或覆盖。",probe=[see,("folder_copy",group),see,("folder_organize",dict(rename=ren))],check=check)
def code(w):
    docs={"index.html":'<h1 id="banner">Morning</h1>\n<p class="quota">up to 9</p>\n<footer>Morning</footer>',
        "panel.css":".quota { color: #303030; }\n#banner { font-size: 16px; }\nfooter { font-size: 16px; }",
        "limit.js":"const limit = 9;\nfunction ok(n) { return n < limit; }\nconst archive = 9;"}
    files=[]
    for name,body in docs.items():
        file=w.work/name;file.write_text(body,encoding="utf-8");files.append(file)
    w.launch("Code","--user-data-dir="+str(w.root/"profile"),"--disable-extensions","--new-window","--skip-welcome","--skip-release-notes",*files,tag="index.html")
    w.attach("Code",*files)
    pairs=[[("Morning</h1>","Evening</h1>"),("up to 9","up to 12")],[("#303030","#167D61"),("#banner { font-size: 16px; }","#banner { font-size: 20px; }")],[("limit = 9","limit = 12"),("n < limit","n <= limit")]]
    patch={n:[dict(before=a,after=b) for a,b in edits] for n,edits in zip(docs,pairs)}
    def check(_):
        a,b,c=[f.read_text(encoding="utf8") for f in files]
        return dict(title='<h1 id="banner">Evening</h1>' in a,copy='<p class="quota">up to 12</p>' in a,footer="<footer>Morning</footer>" in a,
            color=".quota { color: #167d61; }" in b.lower(),size="#banner { font-size: 20px; }" in b,style_preserved="footer { font-size: 16px; }" in b,
            max="const limit = 12;" in c,inclusive="return n <= limit;" in c,archive="const archive = 9;" in c,
            exact=all(len(s.splitlines())==3 for s in [a,b,c]) and {p.name for p in w.work.iterdir()}==set(docs))
    return dict(goal="请在 Code 已开的三个标签中同步调整配额。index.html 的 h1 文本从 Morning 变为 Evening，配额说明改成 up to 12。panel.css 里 .quota 颜色改成 #167D61，#banner 字号改成 20px。limit.js 把 limit 设为 12，让 ok 在等于上限时也通过，继续引用 limit。页脚文字、页脚样式、archive 常量及其余内容不动。允许临时使用前台，逐个保存并复核。",probe=[("observe",{"app_name":"Code"}),("editor_patch",dict(patches=patch,save=True,allow_foreground=True))],check=check)
