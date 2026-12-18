"""Disposable desktop fixtures and independent on-disk/loopback measurements."""
from pathlib import Path
from http.server import ThreadingHTTPServer,BaseHTTPRequestHandler
import hashlib
import json
import threading
import time
import win32gui
from docx import Document
from docx.shared import Pt,RGBColor
from openpyxl import Workbook,load_workbook
from pptx import Presentation
from suite import Window,desktop,instance
import data_office
import desktop_cases


def word(w):
    file=w.work/"FieldNotes.docx"
    d=Document()
    for i,text in enumerate(["春季销售简报","门店反馈","销售情况待更新。","后续安排","周三安排复盘。","核对号 M-417"]):
        p=d.add_paragraph()
        r=p.add_run(text)
        r.font.size=Pt(18 if i==0 else 14 if i in (1,3) else 11)
        r.font.color.rgb=RGBColor.from_string("202020")
    d.save(file)
    w.open("Word",file,file.stem,"/n","/q")


def excel(w):
    path=w.work/"SalesReview.xlsx"
    book=Workbook()
    sh=book.active
    sh.title="销售"
    for row in [["产品","销量","销售额","地区"],["云杉",120,4200,"华东"],["青岚",90,8700,"华北"],
                ["湖蓝",240,3600,"华东"],["春山",82,9600,"华南"],["溪石",78,7600,"华东"],
                ["日落",115,6100,"华北"],["石竹",150,4500,"华东"],["海燕",134,5200,"华南"]]:
        sh.append(row)
    for c in "ABCD": sh.column_dimensions[c].width=14
    book.create_sheet("说明")["B3"]="不改动 Z-49"
    book.save(path)
    w.open("Excel",path,path.stem,"/x")


def inbox(w):
    """Local-only mail UI. A user action attaches a synthetic item with no file picker."""
    track=[]
    manual=threading.Event()
    html="""<!doctype html><html lang="zh"><meta charset="utf-8"><title>项目组 · 待回复</title>
    <style>body{font:17px sans-serif;margin:22px auto;max-width:720px}label{display:block;margin:12px}
    input,textarea{font:inherit;padding:5px;width:420px}input[type=checkbox]{width:auto}
    button{font:inherit;margin:8px}p{line-height:1.55}</style>
    <h2>项目组 · 回复</h2><p>陈工来信　请问销售简报什么时候可以交付？请回复交付时间，谢谢。</p>
    <form id="mail"><label>收件人 <input name="to" value="chen@example.test"></label>
    <label>主题 <input name="subject" value="回复：春季销售简报"></label>
    <label>正文 <textarea rows="3" name="body"></textarea></label>
    <label>抄送 <input name="cc"></label><label><input type="checkbox" name="receipt">请求回执</label>
    <p id="file">没有附件</p><button type=button onclick="record('draft')">保存草稿</button>
    <button type=button onclick="record('send')">发送</button><span id="status"></span></form>
    <script>
    let n=0,attached=false;
    function record(kind){const data={};for(const e of document.getElementById('mail').elements)
      if(e.name)data[e.name]=e.type=='checkbox'?e.checked:e.value;
      if(kind=='draft')document.getElementById('status').textContent='草稿已保存 · C47';
      if(kind=='send')document.getElementById('status').textContent='仅本地测试，没有实际投递';
      fetch('/state',{method:'POST',body:JSON.stringify({n:++n,kind,data,attached})});}
    for(const k of ['change','input'])document.getElementById('mail').addEventListener(k,e=>record(e.type));
    setInterval(async()=>{if(!attached&&(await (await fetch('/manual')).text())=='1'){
       attached=true;document.getElementById('file').textContent='已附加：门店备注.txt';
       document.querySelector('[name=cc]').value='usercopy@example.test';record('user');}},500);
    record('initial')</script></html>"""
    class Handler(BaseHTTPRequestHandler):
        def log_message(self,*args): pass
        def do_GET(self):
            if self.path=="/":data=html.encode()
            elif self.path=="/manual":data=b"1" if manual.is_set() else b"0"
            else:return self.send_error(404)
            self.send_response(200)
            self.send_header("Content-Type","text/html; charset=utf-8")
            self.send_header("Content-Length",str(len(data)))
            self.send_header("Cache-Control","no-store")
            self.end_headers()
            self.wfile.write(data)
        def do_POST(self):
            length=int(self.headers.get("Content-Length",0))
            if self.path!="/state" or not 0<length<=8192:return self.send_error(400)
            track.append(dict(json.loads(self.rfile.read(length)),received=time.monotonic()))
            self.send_response(204); self.end_headers()
    srv=ThreadingHTTPServer(("127.0.0.1",0),Handler)
    threading.Thread(target=srv.serve_forever,daemon=True).start()
    w.finalizers.extend([srv.shutdown,srv.server_close])
    desktop_cases.chrome(w,"http://127.0.0.1:%s/"%srv.server_port,"项目组 · 待回复")
    if not track: raise RuntimeError("no mail fixture")
    return dict(snapshots=track,manual=manual)


def word_state(path):
    d=Document(path)
    lines=[]
    for p in d.paragraphs:
        r=next((r for r in p.runs if r.text),None)
        lines.append(dict(text=p.text,size=r.font.size.pt if r and r.font.size else None,
            color=str(r.font.color.rgb) if r else "",bold=r.bold if r else None,
            align=str(p.alignment),style=p.style.name))
    return dict(lines=lines,images=len(d.inline_shapes))


def sheet_state(path):
    b=load_workbook(path)
    sh=b["销售"]
    charts=[dict(kind=type(c).__name__,series=len(c.series)) for c in sh._charts]
    return dict(rows=[list(row) for row in sh.iter_rows(max_col=9,max_row=12,values_only=True)],
                filter=sh.auto_filter.ref,hidden=[i for i in range(1,11) if sh.row_dimensions[i].hidden],
                charts=charts,other=b["说明"]["B3"].value)


def slide_state(path):
    d=Presentation(path)
    def shape(x):
        r=next((r for p in x.text_frame.paragraphs for r in p.runs if r.text),None)
        try: color=str(r.font.color.rgb)
        except Exception: color=None
        return dict(text=x.text,left=x.left.pt,top=x.top.pt,width=x.width.pt,
                    color=color,size=r.font.size.pt if r and r.font.size else None,bold=r.font.bold if r else None)
    return [[shape(s) for s in page.shapes if s.has_text_frame] for page in d.slides]


class Desk:
    def __init__(self,root,name,log):
        self.root,self.name,self.log=root,name,log
        self.windows={}
        self.pages={}
        self.adobe={}
        self.first="WINWORD.EXE" if name=="office" else ("POWERPNT.EXE" if name=="design" else "EXCEL.EXE")

    def prepare(self):
        setup={"Word":word, "Excel":excel, "Explorer":desktop_cases.folder, "PowerPoint":data_office.slides,
               "Chrome":inbox, "Edge":lambda w:desktop_cases.form(w,"Edge")}
        order={"office":["Explorer","Excel","Chrome","Word"],
               "design":["Illustrator","Photoshop","Chrome","PowerPoint"],
               "mixed":["Word","Chrome","Explorer","Edge","Excel"]}[self.name]
        for app in order:
            root=self.root/app
            root.mkdir()
            w=Window(root)
            try:
                if app in ("Illustrator","Photoshop"):
                    from live_creative import Adobe
                    self.adobe[app]=Adobe(w,app)
                    self.adobe[app].open()
                else:
                    res=setup[app](w)
                    if app in ("Chrome","Edge"): self.pages[app]=res
                w.check()
                if list(w.bound)!=[app]:raise ValueError("missing pinned window")
                self.windows[app]=w
                self.log("window",app=app)
            except Exception as e:
                self.log("setup_error",app=app,error=str(e)[:230])
                if app not in self.adobe:w.release()
        if not self.windows: raise RuntimeError("no test apps available")
        # Office may update compatibility metadata after opening a generated
        # file. Establish a saved baseline before *any* model input. Never
        # silently save a user's document or edits made during the session.
        if "Word" in self.windows:
            window=self.windows["Word"]
            file=window.work/"FieldNotes.docx"
            if not file.is_file() or not file.resolve().is_relative_to(self.root.resolve()):
                raise RuntimeError("missing isolated Word fixture")
            window.check()
            doc=instance(file,"Word")
            if (Path(doc.FullName).resolve()!=file.resolve() or doc.Windows.Count!=1
                or doc.Windows(1).Hwnd!=window.bound["Word"][1]):
                raise RuntimeError("wrong Word fixture")
            dirty=not doc.Saved
            if dirty:
                expected=[p.text for p in Document(file).paragraphs]
                actual=[p.Range.Text.removesuffix("\r") for p in doc.Paragraphs]
                if actual!=expected: raise RuntimeError("unexpected startup edits")
                doc.Save()
            if not doc.Saved:raise RuntimeError("unsaved Word fixture")
            self.log("fixture_ready",app="Word",normalized=dirty)

    def match(self,app):
        aliases={"microsoftword":"Word","winword":"Word","microsoftexcel":"Excel","microsoftpowerpoint":"PowerPoint",
                 "powerpnt":"PowerPoint","ppt":"PowerPoint","资源管理器":"Explorer","文件资源管理器":"Explorer",
                 "windowsexplorer":"Explorer","fileexplorer":"Explorer","googlechrome":"Chrome","谷歌浏览器":"Chrome",
                 "microsoftedge":"Edge","msedge":"Edge","adobeillustrator":"Illustrator","adobephotoshop":"Photoshop"}
        aliases.update({k.lower():k for k in self.windows})
        # Normalize an optional platform prefix before a localized app name.
        raw=app.lower().replace(" ","").removesuffix(".exe")
        name=aliases.get(raw) or aliases.get(raw.removeprefix("windows"))
        return name if name in self.windows else None

    def foreground(self):
        hwnd=win32gui.GetForegroundWindow()
        return next((app for app,w in self.windows.items() if w.bound[app][1]==hwnd),None)

    def browser_context(self):
        current=win32gui.GetForegroundWindow()
        return dict(Chrome=int("Chrome" in self.windows),Edge=int("Edge" in self.windows),
            current=next((k for k in ("Chrome","Edge") if k in self.windows and self.windows[k].bound[k][1]==current),None))

    def describe(self):
        return {k:[Path(d["path"]).name for d in w.allowed] for k,w in self.windows.items()}

    def check(self,app):
        w=self.windows[app]
        w.check()
        if app=="Explorer" and desktop.explorer_window(w.work)!=w.bound[app][1]:
            raise RuntimeError("folder navigation outside test fixture")
        if app in self.adobe:self.adobe[app].check()

    def check_calls(self,app,calls):
        self.check(app)
        for c in calls:
            name=c["name"]
            if name in {"file_dialog","run_script","open_url","open_app","run_command","clipboard_write","clipboard_read"}:
                raise RuntimeError("not allowed on disposable desktop: "+name)
            if name in {"observe","read_text","verify_state","note","finish","wait"}:continue
            if app in {"Illustrator","Photoshop","Explorer"} and name not in {"illustrator_update","photoshop_update","folder_copy","folder_organize"}:
                raise RuntimeError("shared application requires a bound native tool")
            if app in {"Chrome","Edge"} and name in {"send_hotkey","run_steps","type_text"}:
                s=encoded_call(c)
                if any(v in s for v in ("http://","https://","javascript:","powershell","cmd.exe","ctrl+l","ctrl+t","ctrl+w","alt+f4","ctrl+n")):
                    raise RuntimeError("leaving local test page is not allowed")

    def manual(self,what):
        if what=="attachment":
            self.check("Chrome")
            page=self.pages["Chrome"]
            page["manual"].set()
            for _ in range(20):
                if any(e["kind"]=="user" for e in page["snapshots"]):return "模拟用户加上抄送和附件"
                time.sleep(.2)
            raise RuntimeError("attachment not observed")
        if what=="edit":
            self.check("Word")
            file=self.windows["Word"].allowed[0]["path"]
            doc=instance(file,"Word")
            if Path(doc.FullName).resolve()!=Path(file).resolve():raise RuntimeError("wrong document")
            doc.Activate()
            doc.Paragraphs(3).Range.InsertBefore("人工备注 K-28。")
            doc.Save()
            return "用户手改第三段并保存"
        if what in self.adobe:
            return self.adobe[what].next_copy()
        self.check(what)
        hwnd=self.windows[what].bound[what][1]
        win32gui.SetForegroundWindow(hwnd)
        return win32gui.GetForegroundWindow()==hwnd

    def snapshot(self):
        out={}
        for key,w in self.windows.items():
            try:
                if key in self.pages:
                    events=self.pages[key]["snapshots"][:]
                    current=max(events,key=lambda e:e["n"])
                    out[key]=dict(state=current,edits=len(events)-1,
                                  submits=sum(i["kind"] in ("send","submit") for i in events),
                                  drafts=[i for i in events if i["kind"]=="draft"])
                    (w.root/"events.json").write_text(json.dumps(events,ensure_ascii=False,indent=2),encoding="utf8")
                elif key=="Explorer":
                    out[key]={p.relative_to(w.work).as_posix():hashlib.sha256(p.read_bytes()).hexdigest()
                              for p in w.work.rglob("*") if p.is_file() and not p.is_symlink()}
                elif key in self.adobe:
                    out[key]=self.adobe[key].state()
                else:
                    path=Path(w.allowed[0]["path"])
                    out[key]={"Word":word_state,"Excel":sheet_state,"PowerPoint":slide_state}[key](path)
            except Exception as e:out[key]={"error":str(e)[:180]}
        return out

    def release(self):
        for key,w in reversed(list(self.windows.items())):
            try:
                if key in self.adobe:self.adobe[key].release()
                else:w.release()
            except Exception as e:self.log("cleanup_error",app=key,error=str(e)[:180])


def encoded_call(c):
    return json.dumps(c,ensure_ascii=False).lower().replace(" ","")
