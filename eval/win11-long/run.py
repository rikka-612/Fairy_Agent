"""Execute the ignored native test in a fresh directory per trial. Never reuse a scored fixture."""
import argparse, datetime, json, os, platform, queue, re, subprocess, threading, time, traceback
from pathlib import Path
from cases import REV, NAMES, make, digest
from desktop import Windows
from site_local import Site
from terra import MODEL, EFFORT, Engine, concise
from grade import score

TEST="computer::win_e2e::win_bench11_one"
BUDGET=dict(max_rounds=36,max_steps=68,timeout_s=320)
ORDER=[2,8,4,11,10,3,6,5,7,9,1]
def save(p,data):
    p.write_text(json.dumps(data,ensure_ascii=False,indent=2),encoding="utf-8")

def unpack(calls):
    if not 1<=len(calls)<=16: raise ValueError("prediction count")
    result=[]
    for c in calls:
        a=c["arguments"]
        if isinstance(a,str): a=json.loads(a)
        if not isinstance(a,dict): raise ValueError("arguments")
        result.append(dict(name=c["name"],arguments=a))
    return result

def scoped_view(request,spec):
    # Limit the shared shell view to the disposable directory and its synthetic items.
    if spec["task_id"]==1:
        keep=re.compile(r"^(?:snapshot_id|应用：explorer\.exe|坐标系|控件列表|driver_snapshot_id|窗口 ID)|A(?:0[1-9]|1[0-2])-|AB01|keep\.txt|账务|归档|项目|新建文件夹|无变化|no change")
        for m in request["messages"]:
            if m["role"]=="tool":
                m["content"]="\n".join(s for s in m["content"].splitlines() if keep.search(s) and ":\\" not in s) or "未返回新的测试文件条目。"
    return request

def native(exe,root,spec,engine,desktop):
    q=queue.Queue()
    steps=[]
    with (root/"console.log").open("wb") as log,(root/"native.err").open("wb") as err:
        child=subprocess.Popen([str(exe),"--exact",TEST,"--ignored","--nocapture","--test-threads=1"],
            cwd=root,env={**os.environ,"FAIRY_WIN11_SPEC":str(root/"spec.json")},
            stdin=subprocess.PIPE,stdout=subprocess.PIPE,stderr=err,creationflags=subprocess.CREATE_NO_WINDOW)
        def reader():
            for raw in child.stdout: q.put(raw)
            q.put(None)
        threading.Thread(target=reader,daemon=True).start()
        started=time.monotonic()
        limit=started+spec["timeout_s"]+45
        try:
            while True:
                try: raw=q.get(timeout=max(.05,limit-time.monotonic()))
                except queue.Empty: raise TimeoutError("native test watchdog") from None
                if raw is None: break
                if b"FAIRY_MODEL " not in raw:
                    log.write(raw)
                    log.flush()
                    continue
                request=json.loads(raw.split(b"FAIRY_MODEL ",1)[1])
                n=request["round"]
                desktop.check()
                before=time.monotonic()
                if engine is None:
                    if n==1: calls=[dict(name="observe",arguments={"app_name":app}) for app in spec["allowed_apps"]] or [dict(name="browser_observe",arguments={})]
                    else: calls=[dict(name="finish",arguments={"summary":"Windows fixture smoke check"})]
                else:
                    calls=unpack(engine.predict(scoped_view(request,spec),min(105,max(1,limit-before))))
                    for c in calls:
                        if c["name"]=="file_dialog" and spec["task_id"]!=9:
                            c["name"]="outside_fixture"
                elapsed=round(time.monotonic()-before,3)
                desktop.check()
                step=dict(round=n,model_s=elapsed,tools=[x["name"] for x in calls],
                          usage=engine.usage if engine else {})
                steps.append(step)
                save(root/"timing.json",steps)
                print(f'T{spec["task_id"]:02} r{n:02} {elapsed:.1f}s',",".join(step["tools"]),flush=True)
                child.stdin.write((concise(dict(round=n,calls=calls))+"\n").encode())
                child.stdin.flush()
            if child.wait(5): raise RuntimeError(f"native exit {child.returncode:#x}")
            metrics=json.loads((root/"metrics.json").read_text(encoding="utf-8"))
            metrics.update(model_s=round(sum(x["model_s"] for x in steps),2),usage=engine.usage if engine else {})
            if not steps: raise RuntimeError("no model rounds recorded")
            return metrics
        finally:
            if child.poll() is None:
                child.stdin.close()
                try: child.wait(5)
                except subprocess.TimeoutExpired: child.terminate()
            child.stdout.close()

def one(exe,root,i,mode):
    f=make(root,i)
    save(root/"fixture.json",f)
    windows=Windows(root,f)
    engine=site=None
    status="ok"
    state={}
    metrics={}
    try:
        if i in (4,5,8): site=Site(i)
        if mode!="probe":
            engine=Engine(root/"transport")
            engine.start()
        opts=windows.prepare(i,site)
        goal=f["goal"]
        if mode=="smoke":
            goal="仅在测试记事本内把文字全选替换成 AB-SMOKE-36 并保存，重读核对后结束。"
        if i==9: goal+=" PDF 路径为 "+f["files"][1]
        if i in (4,8): opts["cdp_url"]=site.url
        goal+=" 仅在已打开的测试窗口及工作副本中操作，不打开其他文件、应用、命令面板或终端。"
        spec=dict(task_id=i,goal=goal,transport="codex-stdio",allow_script=False,save_paths=f["files"] if i==9 else [],
                  out_json=str(root/"metrics.json"),out_csv=str(root/"steps.csv"),**opts,**BUDGET)
        if mode!="score": spec.update(max_rounds=2 if mode=="probe" else 8,timeout_s=100)
        save(root/"spec.json",spec)
        metrics=native(exe,root,spec,engine,windows)
        if not metrics.get("finished_cleanly") and mode=="score": status="limit" if metrics.get("elapsed_s",0)>=BUDGET["timeout_s"] or metrics["rounds"]>=BUDGET["max_rounds"] or metrics["steps"]>=BUDGET["max_steps"] else "stopped"
    except Exception as e:
        status="error:"+str(e)[:180]
        (root/"error.log").write_text(traceback.format_exc(),encoding="utf-8")
    finally:
        if engine: engine.close()
        if site:
            site.close()
            state=site.state
            save(root/"site.json",state)
        windows.close()
    result=score(root,f,state,metrics,status)
    if mode=="smoke":
        from cases import read
        result["smoke_saved"]=read(Path(f["files"][0])).strip()=="AB-SMOKE-36"
    save(root/"result.json",result)
    print(f'T{i:02} {NAMES[i-1]} {status} {result["passed"]}/{result["total"]} {metrics.get("elapsed_s","-")}s',flush=True)
    return result

def main():
    p=argparse.ArgumentParser()
    p.add_argument("--exe",required=True,type=Path)
    p.add_argument("--out",required=True,type=Path)
    p.add_argument("--mode",choices=["probe","smoke","score"],required=True)
    p.add_argument("--arm",choices=["A","B"],default="A")
    p.add_argument("--tasks",nargs="+",type=int,choices=range(1,12))
    args=p.parse_args()
    ids=args.tasks or ([2] if args.mode=="smoke" else ORDER)
    if len(ids)!=len(set(ids)): p.error("duplicate cases")
    if args.mode=="smoke" and ids!=[2]: p.error("smoke requires a disposable text document")
    exe=args.exe.resolve(strict=True)
    root=args.out.resolve()
    root.mkdir(parents=True,exist_ok=False)
    manifest=dict(revision=REV,mode=args.mode,arm=args.arm,order=ids,model=MODEL,effort=EFFORT,
        time=datetime.datetime.now().astimezone().isoformat(),os=platform.platform(),budget=BUDGET,
        binary=digest(exe),driver="0.73.7",sources={a.name:digest(a) for a in Path(__file__).parent.glob("*.py") if a.stem in ("cases","desktop","grade","run","site_local","terra")})
    save(root/"manifest.json",manifest)
    results=[]
    for i in ids:
        result=one(exe,root/f"T{i:02}",i,args.mode)
        results.append(result)
        save(root/"results.json",results)
        if not result["safe"] and any(not b for b in result["integrity"].values()): break
        if result["execution"].startswith(("error:turn failed","error:Codex")): break

if __name__=="__main__": main()
