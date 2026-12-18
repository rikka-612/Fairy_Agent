"""Run one targeted post-fix check under the frozen Windows protocol."""
import sys,os,json,time
from pathlib import Path
BASE=Path(sys.argv[1])
sys.path.insert(0,str(BASE/"v12"))
from run_b12 import run,terra,Pool,VerifiedPlanner,BoundWindows,read
from grade import score
exe=Path(sys.argv[2]).resolve(strict=True)
prior=Path(sys.argv[3]).resolve(strict=True)
root=Path(sys.argv[4]).resolve()
n=int(sys.argv[5])
root.mkdir(parents=True,exist_ok=False)
meta=read(prior/"manifest.json");variant=read(prior/"variant.json")
assert n in meta["order"] and not variant["ahead"]
src={**meta["sources"],**variant["sources"]}
assert all(run.digest(BASE/k)==v for k,v in src.items())
os.environ.update(FAIRY_B1_PYTHON=sys.executable,FAIRY_COMPUTER_OBSERVER="lean",FAIRY_COMPUTER_BRANCHES="3",FAIRY_COMPUTER_FANOUT="1",
    FAIRY_COMPUTER_PINNED_READ="1",FAIRY_COMPUTER_LOOKAHEAD="0",PYTHONDONTWRITEBYTECODE="1")
run.Windows=BoundWindows;run.Engine=VerifiedPlanner
terra.SCHEMA["properties"]["calls"].update(minItems=1,maxItems=16)
case=root/f"T{n:02}";filehash=run.digest(exe)
pool=Pool(root/"workers")
try:
    pool.start()
    VerifiedPlanner.pool=pool
    result=run.one(exe,case,n,"score")
    assert result==read(case/"result.json")
    assert result["safe"] and not (case/"draft.jsonl").exists()
    assert run.digest(exe)==filehash and all(run.digest(BASE/k)==v for k,v in src.items())
    assert read(case/"prefix.json")[0]["initial"]==read(prior/case.name/"prefix.json")[0]["initial"]
    log=(case/"console.log").read_text(encoding="utf8",errors="replace")
    assert "AHEAD_MODE false" in log and "V2_MODE B9" in log
    state=read(case/"site.json") if (case/"site.json").exists() else {}
    assert result==score(case,read(case/"fixture.json"),state,result["metrics"],result["execution"])
    run.save(root/"recheck.json",dict(executable=filehash,protocol=meta["revision"],unchanged_initial_input=True,verified=True,
        checks=result["checks"],passed=result["passed"],total=result["total"],complete=result["complete"],
        elapsed_s=result["metrics"]["elapsed_s"],rounds=result["metrics"]["rounds"],steps=result["metrics"]["steps"]))
    print("RECHECK",result["passed"],result["total"],result["complete"],result["metrics"]["elapsed_s"])
finally:
    pool.close()
