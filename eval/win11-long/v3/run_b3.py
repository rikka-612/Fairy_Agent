"""Run each Windows task once, reusing the previous B2-off scores for comparison."""
from pathlib import Path
import argparse, datetime, json, os, platform, sys, time
BASE=Path(__file__).resolve().parent.parent
sys.path.insert(0,str(BASE))
from v2.experiment import Planner, run, terra

def read(p):
    return json.loads(p.read_text(encoding="utf-8"))

class AuditedPlanner(Planner):
    """Count native review messages in the new part of history. No prompt changes."""
    def predict(self,payload,timeout):
        fresh=payload["messages"][self.previous:]
        types=[]
        for msg in fresh:
            t=msg.get("content")
            if not isinstance(t,str): continue
            if msg["role"]=="user":
                if t.startswith("实际读回与目标冲突，已中断本轮计划"): types.append("replan")
                if t.startswith("仍有未满足或未核实的条件"): types.append("defer")
            if msg["role"]=="tool" and t.startswith("未执行，请在核对后按真实状态规划"):
                types.append("held_tool")
        if types:
            with (self.root.parent/"review.jsonl").open("a",encoding="utf-8") as stream:
                stream.write(json.dumps(dict(round=payload["round"],events=types))+"\n")
        return super().predict(payload,timeout)

def execute(exe,baseline,root):
    exe=exe.resolve(strict=True)
    baseline=baseline.resolve(strict=True)
    root=root.resolve()
    prev=read(baseline/"manifest.json")
    ref=read(baseline/"variant.json")
    if ref["observer"]!="B2" or ref["ahead"] or prev["arm"]!="A":raise RuntimeError("Requires B2 with lookahead disabled")
    os.environ.update(FAIRY_B1_PYTHON=sys.executable,FAIRY_COMPUTER_OBSERVER="supervise",
                      FAIRY_COMPUTER_LOOKAHEAD="0",PYTHONDONTWRITEBYTECODE="1")
    run.Engine=AuditedPlanner
    terra.SCHEMA["properties"]["calls"].update(minItems=1,maxItems=16)
    config=dict(revision=run.REV+"-strict-array",mode="score",order=run.ORDER,model=run.MODEL,
        effort=run.EFFORT,os=platform.platform(),budget=run.BUDGET,driver="0.73.7",
        sources={n:run.digest(BASE/n) for n in ("cases.py","grade.py","run.py","site_local.py","desktop.py","terra.py")})
    for k,v in config.items():
        if prev[k]!=v: raise RuntimeError("Protocol differs: "+k)
    extra={n:run.digest(BASE/n) for n in ("v2/experiment.py","v2/observer.py","v3/supervised.py","v3/run_b3.py")}
    for n in ("v2/experiment.py","v2/observer.py"):
        if extra[n]!=ref["sources"][n]: raise RuntimeError("Common adapter changed")
    config.update(arm="B3",time=datetime.datetime.now().astimezone().isoformat(),binary=run.digest(exe))
    root.mkdir(exist_ok=False,parents=True)
    run.save(root/"manifest.json",config)
    run.save(root/"variant.json",dict(observer="B3",ahead=False,sources=extra,baseline=prev["binary"]))
    results=[]
    for i in config["order"]:
        case=root/f"T{i:02}"
        print(time.strftime("%H:%M:%S"),case.name,"B3 no lookahead",flush=True)
        start=time.monotonic()
        r=run.one(exe,case,i,"score")
        run.save(case/"wall.json",{"whole_fixture_s":round(time.monotonic()-start,3)})
        results.append(r)
        run.save(root/"results.json",results)
        if not r["safe"] or r["execution"].startswith(("error:turn failed","error:Codex")):
            raise RuntimeError("Protected check or transport failed")
        if (case/"console.log").exists():
            log=(case/"console.log").read_text(encoding="utf-8",errors="replace")
            if "V2_MODE B3" not in log or "AHEAD_MODE false" not in log or "PREFETCH " in log or (case/"draft.jsonl").exists():
                raise RuntimeError("Unexpected scheduler configuration")
        if (case/"prefix.json").exists():
            if read(case/"prefix.json")[0]["initial"]!=read(baseline/case.name/"prefix.json")[0]["initial"]:
                raise RuntimeError("Initial Planner input differs")
        if run.digest(exe)!=config["binary"] or any(run.digest(BASE/n)!=h for n,h in {**config["sources"],**extra}.items()):
            raise RuntimeError("Test code changed while running")
    print("Complete",len(results),flush=True)
if __name__=="__main__":
    p=argparse.ArgumentParser()
    for name in ("exe","baseline","out"):p.add_argument("--"+name,type=Path,required=True)
    a=p.parse_args()
    execute(a.exe,a.baseline,a.out)
