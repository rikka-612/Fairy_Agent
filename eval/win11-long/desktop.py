"""Windows 10 fixture launcher. Only publish windows matched to the new fixture."""
import os, subprocess, time
from pathlib import Path
import psutil, win32gui, win32process
from urllib.parse import unquote, urlsplit
from win32com.client import Dispatch

PF=Path(os.environ["ProgramFiles"])
OFFICE=PF/"Microsoft Office/root/Office16"
APPS={"Notepad":Path(os.environ["SystemRoot"])/"System32/notepad.exe",
      "Excel":OFFICE/"EXCEL.EXE","PowerPoint":OFFICE/"POWERPNT.EXE",
      "Chrome":PF/"Google/Chrome/Application/chrome.exe",
      "Edge":Path(os.environ["ProgramFiles(x86)"])/"Microsoft/Edge/Application/msedge.exe",
      "Code":Path(os.environ["LOCALAPPDATA"])/"Programs/Microsoft VS Code/Code.exe"}

def pid_of(hwnd):
    return win32process.GetWindowThreadProcessId(hwnd)[1] if win32gui.IsWindow(hwnd) else None

def find_window(pid, tag):
    hits=[]
    def visit(w,_):
        if pid_of(w)==pid and win32gui.IsWindowVisible(w) and tag in win32gui.GetWindowText(w):
            hits.append(w)
        return True
    win32gui.EnumWindows(visit,None)
    return hits[0] if hits else None

def explorer_window(path):
    for item in Dispatch("Shell.Application").Windows():
        try:
            url=urlsplit(item.LocationURL)
            if url.scheme=="file" and Path(unquote(url.path.lstrip("/")))==path:
                return int(item.HWND)
        except Exception:
            continue

class Windows:
    def __init__(self,root,fixture):
        self.root=root
        self.f=fixture
        self.bound={}
        self.launched=[]
        self.explorer=None

    def launch(self,label,*args,tag):
        app=label.split("-")[0]
        exe=APPS[app]
        if app=="PowerPoint" and any((p.info["name"] or "").lower()=="powerpnt.exe" for p in psutil.process_iter(["name"])):
            raise RuntimeError("PowerPoint already in use")
        p=subprocess.Popen([str(exe),*map(str,args)],cwd=self.f["work"],
                           stdin=subprocess.DEVNULL,stdout=subprocess.DEVNULL,stderr=subprocess.DEVNULL)
        self.launched.append((p,app))
        until=time.monotonic()+36
        while time.monotonic()<until:
            if p.poll() is not None: raise RuntimeError(label+" did not create an isolated process")
            w=find_window(p.pid,tag)
            if w:
                time.sleep(.85)
                if pid_of(w)==p.pid and tag in win32gui.GetWindowText(w):
                    self.bound[label]=(p.pid,w)
                    return
            time.sleep(.25)
        raise TimeoutError(label+" fixture window missing")

    def prepare(self,i,site=None):
        files=self.f["files"]
        if i==1:
            path=Path(self.f["work"])
            if explorer_window(path): raise RuntimeError("test folder already open")
            subprocess.Popen([str(Path(os.environ["SystemRoot"])/"explorer.exe"),str(path)])
            for _ in range(60):
                time.sleep(.25)
                w=explorer_window(path)
                if w:
                    self.explorer=path
                    self.bound["Explorer"]=(pid_of(w),w)
                    break
            if not self.explorer: raise TimeoutError("Explorer fixture missing")
        if i in (2,4,5,6,10):
            self.launch("Notepad",files[0],tag=f"AB{i:02}")
        if i in (5,6,7):
            profile=self.root/"profile"
            args=["--user-data-dir="+str(profile),"--disable-extensions","--new-window"]
            if i==7:
                self.launch("Code",*args,"--skip-welcome","--skip-release-notes",*files,tag="index.html")
            else:
                args+=["--no-first-run","--no-default-browser-check","--disable-sync","--disable-background-networking"]
                if i==5: self.launch("Chrome",*args,site.url,tag="AB 鉴测中心")
                else: self.launch("Chrome",*args,(self.root/"originals/AB06.pdf").as_uri(),tag="AB06")
        if i==3: self.launch("Excel","/x",files[0],tag="AB03")
        if i==9: self.launch("PowerPoint",files[0],tag="AB09")
        if i==11:
            self.launch("Notepad-A",self.root/"originals/AB11-A.txt",tag="AB11-A")
            self.launch("Notepad-B",files[0],tag="AB11-B")
        if not self.bound and i!=8: raise RuntimeError("missing desktop targets")
        self.check()
        return {"allowed_apps":list(self.bound),"pinned_pids":{k:v[0] for k,v in self.bound.items()},
                "fixture_windows":[dict(pid=p,id=w) for p,w in self.bound.values()]}

    def check(self):
        if any(pid_of(w)!=p for p,w in self.bound.values()): raise RuntimeError("fixture closed")

    def close(self):
        for label,(p,w) in self.bound.items():
            try:
                if label=="Explorer" and explorer_window(self.explorer)!=w: continue
                if pid_of(w)==p: win32gui.PostMessage(w,0x10,0,0)
            except Exception: pass
        for p,app in self.launched:
            try: p.wait(2.5)
            except subprocess.TimeoutExpired:
                # Only terminate our isolated disposable process when it still owns just the fixture.
                titles={"Notepad":"AB","PowerPoint":"AB09","Excel":"AB03"}
                if app in ("Code","Chrome","Edge") or (app in titles and find_window(p.pid,titles[app])):
                    if app=="PowerPoint" and sum(1 for x in psutil.process_iter(["name"]) if (x.info["name"] or "").lower()=="powerpnt.exe")>1:
                        continue
                    p.terminate()
                    p.wait(5)
