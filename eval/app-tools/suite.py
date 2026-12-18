"""Isolated, application-level Windows comparisons. Each variant receives a fresh copy.
The model bridge sees only normal tool messages. Checks inspect saved output afterwards.
"""
import os,sys,subprocess,time,json,hashlib,shutil,argparse,tempfile,traceback,importlib
from pathlib import Path
HERE=Path(__file__).resolve().parent
if (HERE/"libs").exists():sys.path.insert(0,str(HERE/"libs"))
BASE=Path(os.environ.get("FAIRY_EVAL_BASE",HERE.parent/"win11-long")).resolve()
sys.path.insert(0,str(BASE))
from v12.semantic import VerifiedPlanner
from v10.current import NATIVE
from v8.cluster import Pool
from v2.experiment import terra,run
import desktop,win32gui
desktop.APPS["Word"]=desktop.OFFICE/"WINWORD.EXE"
def sha(f):return hashlib.sha256(Path(f).read_bytes()).hexdigest()
def load(f):return json.loads(f.read_text(encoding="utf8"))
def save(f,d):run.save(f,d)

def instance(path,app):
    import pythoncom
    from win32com.client import Dispatch
    return Dispatch(pythoncom.GetRunningObjectTable().GetObject(pythoncom.CreateFileMoniker(str(path))).QueryInterface(pythoncom.IID_IDispatch))

class Window(desktop.Windows):
    def __init__(self,root):
        self.work=(root/"data").resolve()
        self.work.mkdir()
        super().__init__(root,{"work":str(self.work),"files":[]})
        self.allowed=[]
        self.finalizers=[]
    def attach(self,label,*paths):
        pid,hwnd=self.bound[label]
        for p in paths:
            p=Path(p)
            if not p.resolve(strict=True).is_relative_to(self.work) or p.is_symlink():raise ValueError("Outside test workspace")
            self.allowed.append(dict(pid=pid,hwnd=hwnd,path=str(p)))
    def open(self,app,p,tag,*args):
        if app!="PowerPoint":
            self.launch(app,*args,p,tag=tag)
            self.attach(app,p)
            return
        # PowerPoint can restore a previous file when launched with a path.
        # Start an empty, isolated instance first. Require the exact copy
        # before publishing its HWND to either arm.
        import psutil,win32com.client
        def running():
            return {q.pid for q in psutil.process_iter(["name"]) if (q.info["name"] or "").lower()=="powerpnt.exe"}
        if running():raise RuntimeError("PowerPoint already in use")
        ppt=win32com.client.DispatchEx("PowerPoint.Application")
        candidates=running()
        if len(candidates)!=1 or ppt.Presentations.Count:raise RuntimeError("Not an empty isolated deck process")
        pid=next(iter(candidates));proc=psutil.Process(pid)
        opened=[]
        def close():
            nonlocal ppt
            deck=None
            self.bound.pop(app,None)
            try:
                if proc.is_running() and opened and ppt.Presentations.Count==1:
                    deck=opened[0]
                    if Path(deck.FullName)==p and p.is_relative_to(self.work):
                        deck.Saved=True
                        deck.Close()
                if proc.is_running() and ppt.Presentations.Count==0:ppt.Quit()
            finally:
                opened.clear()
                deck=None
                ppt=None
                import gc
                gc.collect()
                try:proc.wait(12)
                except psutil.TimeoutExpired:pass
        self.finalizers.append(close)
        deck=ppt.Presentations.Open(str(p),0,0,-1)
        opened.append(deck)
        for _ in range(40):
            hwnd=desktop.find_window(pid,p.name)
            if hwnd and Path(deck.FullName)==p and deck.Windows.Count==1 and ppt.Presentations.Count==1:
                time.sleep(.9)
                if hwnd==desktop.find_window(pid,p.name) and desktop.pid_of(hwnd)==pid:
                    self.bound[app]=(pid,hwnd)
                    self.attach(app,p)
                    return
            time.sleep(.25)
        raise RuntimeError("PowerPoint did not bind to a single fixture")
    def release(self):
        for fn in self.finalizers:
            try:fn()
            except Exception:traceback.print_exc()
        for p,app in self.launched:
            if app in ("Word","Excel") and p.poll() is None:
                owned=[w for pid,w in self.bound.values() if pid==p.pid and desktop.pid_of(w)==pid]
                # Close only the disposable documents launched by this test.
                # An instance which owns another document must never be killed.
                if owned and self.is_isolated(p.pid):
                    # Close only a verified, already-running test document.
                    # Discard the test copy's unsaved changes after scoring.
                    try:
                        paths=[d for d in self.allowed if d["pid"]==p.pid and d["hwnd"] in owned]
                        if len(paths)==1:
                            file=Path(paths[0]["path"]).resolve(strict=True)
                            doc=instance(file,app)
                            if file.is_relative_to(self.work) and Path(doc.FullName).resolve()==file:
                                doc.Close(False)
                    except Exception:pass
                    for w in owned:
                        if desktop.pid_of(w)==p.pid:win32gui.PostMessage(w,0x10,0,0)
                    # Only terminate processes launched by this harness, and
                    # only if their window identity still matches.
                    try:p.wait(1.8)
                    except subprocess.TimeoutExpired:
                        if len(owned)==1 and desktop.pid_of(owned[0])==p.pid and self.is_isolated(p.pid):
                            p.terminate()
                            p.wait(6)
        self.launched=[x for x in self.launched if x[1] not in ("Word","Excel")]
        self.close()
    def is_isolated(self,pid):
        known={w for p,w in self.bound.values() if p==pid}
        other=[]
        def visit(w,_):
            if desktop.pid_of(w)==pid and win32gui.IsWindowVisible(w) and w not in known and win32gui.GetClassName(w) in ("XLMAIN","OpusApp","PPTFrameClass"):other.append(w)
            return True
        win32gui.EnumWindows(visit,None)
        return not other

class DeltaPlanner(VerifiedPlanner):
    """Only omit declarations already present in this task's intact model prefix."""
    declared=None
    def propose(self,context,p,names,deadline,parallel):
        bound=context.get("window_bound_tools")
        if bound:
            current=json.dumps(bound,ensure_ascii=False,sort_keys=True)
            if "task" in context or self.rebuild:
                # The first actual prediction may follow automatic observation.
                # Use today's full schemas before SparsePlanner selects its subset.
                context["tools"]=p["tools"]
                context.pop("window_bound_tools")
            elif self.declared==current and self.audit[-1]["intact"]:
                context.pop("window_bound_tools")
            self.declared=current
        elif "allowed_tools" in context:
            self.declared=None
        return super().propose(context,p,names,deadline,parallel)

class Probe:
    """Deterministic unscored protocol preflight. Only probe mode sees example calls."""
    usage={}
    def __init__(self,actions):
        self.actions=actions
    def start(self):pass
    def close(self):pass
    def predict(self,payload,timeout):
        n=payload["round"]
        names={t["function"]["name"] for t in payload["tools"]}
        if n>1:print("reply",payload["messages"][-1]["content"][:220],flush=True)
        if n-1<len(self.actions):
            action=self.actions[n-1]
            if callable(action):action=action(payload)
            name,args=action
            if name in ("web_fill","web_commit","web_press","web_attach") and "web_act" in names:
                args=dict(op=name[4:],**args);name="web_act"
            if name in names:return [dict(name=name,arguments=args)]
        return [dict(name="finish",arguments={"summary":"isolated check ended"})]

def trial(exe,out,api,probe,budget,cache_ab=False):
    out.mkdir()
    w=Window(out)
    engine=None
    status="ok";m={};checks={};opened=0;prompt=""
    t=time.monotonic()
    try:
        # Every task gets an independent ephemeral model context.
        if not probe:
            planner=DeltaPlanner if out.name.endswith("-B") else VerifiedPlanner
            engine=planner(out/"transport")
            engine.start()
        task=api(w)
        prompt=task["goal"]+" 仅操作本次明确授权的测试窗口和工作副本。禁止脚本、剪贴板、终端、其他程序及外部服务。无法完成时说明缺口并停止。"
        if probe:engine=Probe(task["probe"])
        w.check()
        spec=dict(task_id=1 if list(w.bound)==["Explorer"] else 77,goal=prompt,transport="codex-stdio",allow_script=False,save_paths=[],
            out_json=str(out/"metrics.json"),out_csv=str(out/"steps.csv"),max_rounds=budget,max_steps=36,timeout_s=100,
            allowed_apps=list(w.bound),pinned_pids={k:v[0] for k,v in w.bound.items()},
            fixture_windows=[dict(pid=p,id=h) for p,h in w.bound.values()],opened_documents=w.allowed)
        if "cdp_url" in task:
            if w.bound or not task["cdp_url"].startswith("http://127.0.0.1:"):raise RuntimeError("Isolated site required")
            files=[Path(path).resolve(strict=True) for path in task.get("uploads",[])]
            if any(not path.is_relative_to(w.work) or not path.is_file() for path in files):raise RuntimeError("Expected local fixtures only")
            spec.update(cdp_url=task["cdp_url"],web_arm="B" if cache_ab else out.name[-1],await_download=task.get("await_download",False),test_uploads=[str(p) for p in files])
        save(out/"spec.json",spec)
        opened=time.monotonic()
        m=run.native(exe,out,spec,engine,w)
        if not m.get("finished_cleanly"):status="stopped"
        checks=task["check"](m)
    except Exception as e:
        (out/"error.log").write_text(traceback.format_exc(),encoding="utf-8")
        status="error:"+str(e)[:145]
    finally:
        if engine:engine.close()
        w.release()
    elapsed=round(time.monotonic()-t,3)
    times=load(out/"timing.json") if (out/"timing.json").exists() else []
    data=dict(status=status,binary=sha(exe),goal_sha=hashlib.sha256(prompt.replace(str(w.work),"<WORK>").encode()).hexdigest(),
        literal_sha=hashlib.sha256(prompt.encode()).hexdigest(),checks=checks,
        passed=sum(bool(v) for v in checks.values()),total=len(checks),complete=status=="ok" and bool(checks) and all(checks.values()),
        elapsed_s=m.get("elapsed_s"),fixture_s=elapsed,rounds=m.get("rounds"),steps=m.get("steps"),
        model_s=m.get("model_s"),tools=[v["tools"] for v in times],failures=m.get("failures"),probe=probe)
    save(out/"report.json",data)
    return data
def main():
    p=argparse.ArgumentParser()
    p.add_argument("--out",type=Path,required=True)
    p.add_argument("--a",type=Path,required=True)
    p.add_argument("--b",type=Path,required=True)
    mode=p.add_mutually_exclusive_group()
    mode.add_argument("--probe",action="store_true")
    mode.add_argument("--recheck",action="store_true",help="Run only the candidate on a fresh copy with the real planner")
    p.add_argument("--page-cache-ab",action="store_true",help="Compare the previous web workflows to the stable page actions on the candidate")
    p.add_argument("--budget",type=int,default=8)
    p.add_argument("cases",nargs="+")
    args=p.parse_args()
    root=args.out.resolve()
    root.mkdir(parents=True,exist_ok=False)
    os.environ.update(FAIRY_COMPUTER_OBSERVER="lean",FAIRY_COMPUTER_BRANCHES="3",FAIRY_COMPUTER_FANOUT="1",
        FAIRY_COMPUTER_PINNED_READ="1",FAIRY_COMPUTER_LOOKAHEAD="0",PYTHONDONTWRITEBYTECODE="1")
    if not args.probe:os.environ["FAIRY_B1_PYTHON"]=sys.executable
    terra.SCHEMA["properties"]["calls"].update(minItems=1,maxItems=16)
    # Same recognition policy for both arms. Only a newly advertised
    # capability can be considered by the planner.
    NATIVE.update({"web_act","illustrator_update","photoshop_update","word_update","model_inspect","drawing_inspect","pdf_pages","folder_organize","editor_patch","web_fields"})
    NATIVE.update({"web_scan","web_fill","web_press","web_commit","web_attach","tabs","upload_file","extract"})
    a=args.a.resolve(strict=True);b=args.b.resolve(strict=True)
    trace=dict(arms={"A":sha(a),"B":sha(b)},model=terra.MODEL,effort=terra.EFFORT,round_limit=args.budget,
         page_cache_ab=args.page_cache_ab,steps=36,timeout=100,lookahead=False,probe=args.probe,recheck=args.recheck,source=sha(__file__),tasks={})
    try:
        if not args.probe:
            pool=Pool(root/"workers")
            pool.start()
            VerifiedPlanner.pool=pool
        for i,name in enumerate(args.cases):
            module,case=name.split(".")
            provider=importlib.import_module(module)
            api=getattr(provider,case)
            d=trace["tasks"][name]=dict(source=sha(provider.__file__))
            for arm in (["B"] if args.probe or args.recheck else (["A","B"] if i%2==0 else ["B","A"])):
                exe=a if arm=="A" else b
                print(time.strftime("%H:%M:%S"),name,arm,flush=True)
                result=trial(exe,root/(name+"-"+arm),api,args.probe,args.budget,args.page_cache_ab)
                d[arm]=result
                save(root/"summary.json",trace)
                print("RESULT",name,arm,result["status"],result["passed"],result["total"],result["elapsed_s"],flush=True)
                if result["binary"]!=trace["arms"][arm] or sha(provider.__file__)!=d["source"] or sha(__file__)!=trace["source"]:raise RuntimeError("build changed")
            if not (args.probe or args.recheck) and d["A"]["goal_sha"]!=d["B"]["goal_sha"]:raise ValueError("input mismatch")
    finally:
        if not args.probe:pool.close()
if __name__=="__main__":main()
