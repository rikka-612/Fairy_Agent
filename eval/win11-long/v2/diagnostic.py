"""One fresh T07 after a malformed model argument. Never replace a matrix entry."""
from analyze import observer,load_trial,read,usage
from pathlib import Path
import json,sys

trial=Path(sys.argv[1])
dest=Path(sys.argv[2])
t=load_trial(trial)
x,=t["rows"]
original=read(trial.parent/"v2-formal"/"arm3"/"manifest.json")
for k in ("revision","model","effort","budget","binary","sources","driver","os"):
    assert t["manifest"][k]==original[k]
assert x["id"]==7 and read(trial/"variant.json")["mode"]=="B2"
obs=observer(trial/"T07","B2","elapsed_s" not in x["metrics"])
out={"note":"Single B2 T07 repeat, excluded from every formal comparison.",
     "id":7,"formal":False,"manifest":t["manifest"],"passed":x["passed"],"total":x["total"],
     "complete":x["complete"],"status":x["execution"].split(":")[0],"safe":x["safe"],
     "checks":x["checks"],"seconds":x["metrics"].get("elapsed_s"),"observer":obs}
dest.write_text(json.dumps(out,ensure_ascii=False,indent=2),encoding="utf-8")
print(out["status"],x["passed"],x["total"],out["seconds"],obs["early"],obs["hints"])
