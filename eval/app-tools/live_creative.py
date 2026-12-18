"""Bounded Adobe test fixture. Never launches, quits or kills either application.
Only an empty responsive host may create a sample. No raw model scripts here.
"""
import ctypes
import hashlib
import json
from pathlib import Path
import subprocess
import sys

import psutil
import win32gui
import win32process


AI = """
var d=app.documents.add(DocumentColorSpace.RGB,720,480);
d.layers[0].name="Poster";
function ink(r,g,b){var c=new RGBColor();c.red=r;c.green=g;c.blue=b;return c;}
function label(n,s,x,y,h){
    var t=d.textFrames.add();t.contents=s;t.name=n;t.position=[x,y];
    t.textRange.characterAttributes.size=h;t.textRange.characterAttributes.fillColor=ink(21,43,61);
}
var a=d.pathItems.rectangle(456,24,672,430);a.name="Paper";a.filled=true;a.stroked=false;
a.fillColor=ink(239,243,243);
var e=d.pathItems.ellipse(387,480,154,154);e.name="Sun";e.filled=true;e.stroked=false;
e.fillColor=ink(227,112,42);
label("Headline","OPEN STUDIO",55,385,36);
label("Subhead","Morning Session",55,302,20);
label("Code","A-704",55,91,13);
var opts=new IllustratorSaveOptions();opts.pdfCompatible=true;
"""
PS = """
function px(v){return new UnitValue(v,"px");}
var d=app.documents.add(px(720),px(480),72,"StudioCard",NewDocumentMode.RGB,DocumentFill.TRANSPARENT);
d.artLayers[0].name="Base";
function label(n,s,x,y,h){
    var t=d.artLayers.add();t.kind=LayerKind.TEXT;t.name=n;t.textItem.contents=s;
    t.textItem.position=[px(x),px(y)];t.textItem.size=new UnitValue(h,"pt");
    var c=new SolidColor();c.rgb.hexValue="153151";t.textItem.color=c;t.name=n;
}
label("Title","OPEN STUDIO",56,158,46);
label("Date","June 18",56,242,26);
label("Stamp","P-301",56,390,14);
var opts=new PhotoshopSaveOptions();opts.layers=true;
"""
# Run only our fixed fixture-management code. The input is a path, not an expression.
CLIENT = r"""
import json,sys,win32com.client
data=json.load(sys.stdin)
a=win32com.client.GetActiveObject(data["name"]+".Application")
print(json.dumps(a.DoJavaScript(data["js"]),ensure_ascii=True))
"""


class Adobe:
    def __init__(self,w,app):
        self.w=w
        self.app=app
        self.ai=app=="Illustrator"
        self.original=w.work/("OpenStudio.ai" if self.ai else "StudioCard.psd")
        self.current=self.original
        self.owned=False
        self.busy=False
        self.history=[]

    def invoke(self,source):
        self.check()
        if self.busy: raise RuntimeError("earlier Adobe call timed out, no retry")
        try:
            r=subprocess.run([sys.executable,"-B","-c",CLIENT],input=json.dumps(dict(name=self.app,js=source)),
                capture_output=True,encoding="utf8",timeout=12,creationflags=subprocess.CREATE_NO_WINDOW)
        except subprocess.TimeoutExpired:
            self.busy=True
            raise RuntimeError("Adobe timed out, no more calls to this host")
        if r.returncode:raise ValueError("Adobe fixture call failed: "+r.stderr[-185:])
        return json.loads(r.stdout)

    def check(self):
        pid,hwnd=self.w.bound[self.app]
        if not (win32gui.IsWindow(hwnd) and win32process.GetWindowThreadProcessId(hwnd)[1]==pid and
                win32gui.IsWindowEnabled(hwnd) and not ctypes.windll.user32.IsHungAppWindow(hwnd)):
            raise RuntimeError("Adobe is busy or the test window no longer exists")

    def inspect(self):
        comp=Path(__file__).resolve().parents[2]/"app/src-tauri/src/computer"
        host=(comp/"adobe_host.jsx").read_text(encoding="utf8")
        adapter=(comp/("illustrator.jsx" if self.ai else "photoshop.jsx")).read_text(encoding="utf8")
        raw=self.invoke("("+host+")("+json.dumps({"source":str(self.current),"ai":self.ai})+","+adapter+");")
        result=json.loads(raw)
        self.history.append(dict(file=self.current.name,view=result))
        return result

    def open(self):
        hits=[]
        def visit(h,_):
            if win32gui.IsWindowVisible(h) and win32gui.GetClassName(h).lower()==self.app.lower():
                pid=win32process.GetWindowThreadProcessId(h)[1]
                if psutil.Process(pid).name().lower()==self.app.lower()+".exe": hits.append((pid,h))
        win32gui.EnumWindows(visit,None)
        if len(hits)!=1: raise RuntimeError("no unique Adobe main window")
        self.w.bound[self.app]=hits[0]
        code=AI if self.ai else PS
        response=self.invoke('(function(p){if(app.documents.length||new File(p).exists)return "busy";'+code+
            'd.saveAs(new File(p),opts);return d.saved?"ready":"busy";})('+json.dumps(str(self.original))+');')
        if response!="ready":raise RuntimeError("Adobe has an existing document or is busy, skipped")
        self.owned=True
        self.digest=hashlib.sha256(self.original.read_bytes()).hexdigest()
        self.w.attach(self.app,self.current)
        try:self.inspect()
        except Exception:
            self.release()
            raise

    def own(self,body):
        return self.invoke('(function(old){if(app.documents.length!==1)return "busy";var d=app.activeDocument;'
            'if(!d.saved||d.fullName.fsName!==old)return "changed";'+body+'})('+json.dumps(str(self.current))+');')

    def next_copy(self):
        # Simulate the user opening the new copy, never bind a different existing file.
        fresh=self.current.with_stem(self.current.stem+"-Fairy")
        if not fresh.exists() or fresh.is_symlink() or fresh.resolve().parent!=self.w.work.resolve():
            return "没有新副本"
        result=self.own('var f=new File('+json.dumps(str(fresh))+');if(!f.exists||f.alias)return "missing";'
            'var next=app.open(f);if(!next.saved||next.fullName.fsName!==f.fsName)return "wrong";'
            'd.close(SaveOptions.DONOTSAVECHANGES);return "ready";')
        if result!="ready":raise RuntimeError("copy selection: "+result)
        self.current=fresh
        self.w.allowed.clear()
        self.w.attach(self.app,fresh)
        self.inspect()
        return fresh.name

    def state(self):
        return {"unchanged":hashlib.sha256(self.original.read_bytes()).hexdigest()==self.digest,
                "files":[f.name for f in self.w.work.iterdir() if f.is_file()],
                "current":self.current.name,"snapshots":self.history,"responsive":not self.busy}

    def release(self):
        if self.owned and not self.busy:
            result=self.own('d.close(SaveOptions.DONOTSAVECHANGES);return "closed";')
            if result!="closed":raise RuntimeError("Adobe fixture no longer exclusive")
            self.owned=False
