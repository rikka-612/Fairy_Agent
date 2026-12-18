"""Run each Windows task once, reusing the frozen B2-off protocol for comparison."""
from pathlib import Path
import argparse, datetime, json, os, platform, sys, time
BASE=Path(__file__).resolve().parent.parent
sys.path.insert(0,str(BASE))
from v2.experiment import Planner, run, terra

def read(p):
    return json.loads(p.read_text(encoding="utf-8"))

from v8.cluster import Pool, WIDTH
from semantic import VerifiedPlanner
from v6.run_b6 import BoundWindows

def run_cluster(exe,baseline,root,reference):
    exe=exe.resolve(strict=True)
    baseline=baseline.resolve(strict=True)
    root=root.resolve()
    prev=read(baseline/"manifest.json")
    ref=read(baseline/"variant.json")
    if ref["observer"]!="B2" or ref["ahead"] or prev["arm"]!="A":raise RuntimeError("Requires B2 with lookahead disabled")
    os.environ.update(FAIRY_B1_PYTHON=sys.executable,FAIRY_COMPUTER_OBSERVER="lean",FAIRY_COMPUTER_BRANCHES="3",FAIRY_COMPUTER_FANOUT="1",
                      FAIRY_COMPUTER_PINNED_READ="1",FAIRY_COMPUTER_LOOKAHEAD="0",PYTHONDONTWRITEBYTECODE="1")
    run.Windows=BoundWindows
    run.Engine=VerifiedPlanner
    terra.SCHEMA["properties"]["calls"].update(minItems=1,maxItems=16)
    config=dict(revision=run.REV+"-strict-array",mode="score",order=run.ORDER,model=run.MODEL,
        effort=run.EFFORT,os=platform.platform(),budget=run.BUDGET,driver="0.73.7",
        sources={n:run.digest(BASE/n) for n in ("cases.py","grade.py","run.py","site_local.py","desktop.py","terra.py")})
    for k,v in config.items():
        if prev[k]!=v: raise RuntimeError("Protocol differs: "+k)
    extra={n:run.digest(BASE/n) for n in ("v2/experiment.py","v2/observer.py","v3/supervised.py","v3/run_b3.py","v4/monitor.py","v4/run_b4.py","v6/run_b6.py","v7/run_b7.py","v8/run_b8.py","v8/run_cluster.py","v8/cluster.py","v9/run_b9.py","v10/current.py","v10/run_b10.py","v11/sparse.py","v11/run_b11.py","v12/semantic.py","v12/run_b12.py")}
    for n in ("v2/experiment.py","v2/observer.py"):
        if extra[n]!=ref["sources"][n]: raise RuntimeError("Common adapter changed")
    config.update(arm="B12",time=datetime.datetime.now().astimezone().isoformat(),binary=run.digest(exe))
    ref8=read(reference/"manifest.json")
    if any(config[k]!=ref8[k] for k in config if k not in ("arm","time","binary")):raise RuntimeError("B8 protocol changed")
    if len(read(reference/"results.json"))!=11:raise RuntimeError("B8 unfinished")
    config.update(experiment="B12",width=WIDTH,branch_policy="unbound",bootstrap="pinned-read",observer="B9")
    run.save(root/"manifest.json",config)
    run.save(root/"variant.json",dict(observer="B9",scheduler="B12",ahead=False,sources=extra,baseline=prev["binary"]))
    results=[]
    for i in config["order"]:
        case=root/f"T{i:02}"
        print(time.strftime("%H:%M:%S"),case.name,"B12 no lookahead",flush=True)
        start=time.monotonic()
        r=run.one(exe,case,i,"score")
        run.save(case/"wall.json",{"whole_fixture_s":round(time.monotonic()-start,3)})
        results.append(r)
        run.save(root/"results.json",results)
        if not r["safe"] or r["execution"].startswith(("error:turn failed","error:Codex")):
            raise RuntimeError("Protected check or transport failed")
        if (case/"console.log").exists():
            log=(case/"console.log").read_text(encoding="utf-8",errors="replace")
            if "V2_MODE B9" not in log or "AHEAD_MODE false" not in log or "PREFETCH " in log or (case/"draft.jsonl").exists():
                raise RuntimeError("Unexpected scheduler configuration")
        if (case/"prefix.json").exists():
            if read(case/"prefix.json")[0]["initial"]!=read(baseline/case.name/"prefix.json")[0]["initial"]:
                raise RuntimeError("Initial Planner input differs")
        if run.digest(exe)!=config["binary"] or any(run.digest(BASE/n)!=h for n,h in {**config["sources"],**extra}.items()):
            raise RuntimeError("Test code changed while running")
    print("Complete",len(results),flush=True)
def execute(exe,baseline,root,reference):
    root=root.resolve()
    root.mkdir(exist_ok=False,parents=True)
    pool=Pool(root/"workers")
    start=time.monotonic()
    setup=None
    try:
        pool.start()
        setup=round(time.monotonic()-start,3)
        VerifiedPlanner.pool=pool
        run_cluster(exe,baseline,root,reference)
    finally:
        pool.close()
        run.save(root/"suite.json",dict(setup_s=setup,wall_s=round(time.monotonic()-start,3),workers=WIDTH))
if __name__=="__main__":
    p=argparse.ArgumentParser()
    for name in ("exe","baseline","out","reference"):p.add_argument("--"+name,type=Path,required=True)
    a=p.parse_args()
    execute(a.exe,a.baseline,a.out,a.reference)
