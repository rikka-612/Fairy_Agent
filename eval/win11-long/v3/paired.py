"""Frozen B2, with one independent lookahead bit. Single attempt per arm, task blocks AB/BA."""
from pathlib import Path
import argparse, datetime, os, platform, sys, time
HERE=Path(__file__).resolve().parent
ROOT=HERE.parent
sys.path.insert(0,str(ROOT))
from v2.experiment import Planner, run, terra

def execute(exe,root):
    exe=exe.resolve(strict=True)
    root=root.resolve()
    root.mkdir(exist_ok=False,parents=True)
    os.environ.update(FAIRY_B1_PYTHON=sys.executable,FAIRY_COMPUTER_OBSERVER="correct",PYTHONDONTWRITEBYTECODE="1")
    run.Engine=Planner
    terra.SCHEMA["properties"]["calls"].update(minItems=1,maxItems=16)
    plan=[{"id":i,"arms":list("AB" if j%2==0 else "BA")} for j,i in enumerate(run.ORDER)]
    run.save(root/"order.json",plan)
    sources={n:run.digest(ROOT/n) for n in ("cases.py","grade.py","run.py","site_local.py","desktop.py","terra.py")}
    extra={n:run.digest(ROOT/n) for n in ("v2/experiment.py","v2/observer.py","v3/draft.py","v3/paired.py")}
    config=dict(revision=run.REV+"-strict-array",mode="score",order=run.ORDER,model=run.MODEL,
        effort=run.EFFORT,time=datetime.datetime.now().astimezone().isoformat(),os=platform.platform(),
        budget=run.BUDGET,binary=run.digest(exe),driver="0.73.7",sources=sources)
    results={"A":[],"B":[]}
    for arm in results:
        folder=root/arm
        folder.mkdir()
        run.save(folder/"manifest.json",{**config,"arm":arm})
        run.save(folder/"variant.json",dict(observer="B2",ahead=arm=="B",sources=extra))
    for group in plan:
        i=group["id"]
        for arm in group["arms"]:
            folder=root/arm
            case=folder/f"T{i:02}"
            print(time.strftime("%H:%M:%S"),case.name,arm,flush=True)
            os.environ["FAIRY_COMPUTER_LOOKAHEAD"]="1" if arm=="B" else "0"
            t=time.monotonic()
            result=run.one(exe,case,i,"score")
            run.save(case/"wall.json",{"whole_fixture_s":round(time.monotonic()-t,3)})
            results[arm].append(result)
            run.save(folder/"results.json",results[arm])
            if not result["safe"] or result["execution"].startswith(("error:turn failed","error:Codex")):
                raise RuntimeError("Protected check or transport failed")
            if (case/"console.log").exists():
                log=(case/"console.log").read_text(encoding="utf-8",errors="replace")
                if "V2_MODE B2" not in log or "AHEAD_MODE "+str(arm=="B").lower() not in log:
                    raise RuntimeError("Unexpected mode")
            if run.digest(exe)!=config["binary"] or any(run.digest(ROOT/n)!=h for n,h in {**sources,**extra}.items()):
                raise RuntimeError("Benchmark changed while running")
    print("Complete",sum(map(len,results.values())),flush=True)
if __name__=="__main__":
    p=argparse.ArgumentParser()
    p.add_argument("--exe",required=True,type=Path)
    p.add_argument("--out",required=True,type=Path)
    a=p.parse_args()
    execute(a.exe,a.out)
