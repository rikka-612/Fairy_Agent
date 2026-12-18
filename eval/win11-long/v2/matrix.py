"""Block by task. One isolated desktop fixture at a time, with a balanced arm order."""
import argparse, datetime, os, platform, sys, time
from pathlib import Path
from experiment import BASE, MODES, Planner, run, terra

BALANCED=((0,1,3,2),(1,2,0,3),(2,3,1,0),(3,0,2,1))
def order_for(i):
    return [tuple(MODES)[n] for n in BALANCED[i%len(BALANCED)]]

def execute(exe,root):
    exe=exe.resolve(strict=True)
    root=root.resolve()
    root.mkdir(exist_ok=False,parents=True)
    os.environ["FAIRY_B1_PYTHON"]=sys.executable
    os.environ["PYTHONDONTWRITEBYTECODE"]="1"
    run.Engine=Planner
    terra.SCHEMA["properties"]["calls"].update(minItems=1,maxItems=16)
    plan=[{"id":i,"arms":order_for(pos)} for pos,i in enumerate(run.ORDER)]
    run.save(root/"order.json",plan)
    protocol=dict(revision=run.REV+"-strict-array",mode="score",order=run.ORDER,model=run.MODEL,
        effort=run.EFFORT,time=datetime.datetime.now().astimezone().isoformat(),os=platform.platform(),
        budget=run.BUDGET,binary=run.digest(exe),driver="0.73.7",
        sources={f:run.digest(BASE.parent/f) for f in ("cases.py","desktop.py","grade.py","run.py","site_local.py","terra.py")})
    extra={name:run.digest(BASE/name) for name in ("observer.py","matrix.py","experiment.py")}
    dirs={name:root/f"arm{n}" for n,name in enumerate(MODES)}
    results={name:[] for name in dirs}
    for mode,folder in dirs.items():
        folder.mkdir()
        run.save(folder/"manifest.json",{**protocol,"arm":"A" if mode=="A" else "B"})
        run.save(folder/"variant.json",dict(mode=mode,sources=extra))
    for block in plan:
        i=block["id"]
        for mode in block["arms"]:
            folder=dirs[mode]
            print(time.strftime("%H:%M:%S"),f"T{i:02}",mode,flush=True)
            os.environ["FAIRY_COMPUTER_OBSERVER"]=MODES[mode]
            case=folder/f"T{i:02}"
            t=time.monotonic()
            result=run.one(exe,case,i,"score")
            run.save(case/"wall.json",{"whole_fixture_s":round(time.monotonic()-t,3)})
            results[mode].append(result)
            run.save(folder/"results.json",results[mode])
            if not result["safe"] or result["execution"].startswith(("error:turn failed","error:Codex")):
                raise RuntimeError("Protected check or transport failed. Inspect the trial before continuing.")
            if (case/"console.log").exists():
                log=(case/"console.log").read_text(encoding="utf-8",errors="replace")
                if f"V2_MODE {mode}" not in log:
                    raise RuntimeError(f"T{i:02} requested mode and native test mode differ")
            if run.digest(exe)!=protocol["binary"]:
                raise RuntimeError("Test executable changed")
    print("Experiment complete",sum(map(len,results.values())),flush=True)
if __name__=="__main__":
    p=argparse.ArgumentParser()
    p.add_argument("--exe",type=Path,required=True)
    p.add_argument("--out",type=Path,required=True)
    args=p.parse_args()
    execute(args.exe,args.out)
