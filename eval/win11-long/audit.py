"""Re-evaluate final disk state without running a model or operating any app."""
from pathlib import Path
import argparse,hashlib
from grade import score
from report import read, load_trial, validate

def verify(root):
    trial=load_trial(root)
    m=trial['manifest']
    if len(m['order'])==11: validate(trial)
    for name in ("cases.py","desktop.py","grade.py","run.py","site_local.py","terra.py"):
        if hashlib.sha256(Path(__file__).with_name(name).read_bytes()).hexdigest()!=m["sources"][name]:
            raise ValueError("protocol source changed: "+name)
    for row in trial['rows']:
        i=row["id"]
        p=root/f"T{i:02}"
        f=read(p/"fixture.json")
        if Path(f["work"]).parent.resolve()!=p.resolve(): raise ValueError("not an original local trial directory")
        s=read(p/"site.json") if (p/"site.json").exists() else {}
        result=score(p,f,s,row["metrics"],row["execution"])
        for k in ("checks","integrity","safe","complete","passed","total","site_counts"):
            if result[k]!=row[k]: raise ValueError(f"T{i:02} changed {k}")
        print(f'T{i:02} reproduced {result["passed"]}/{result["total"]}')
    # Diagnostic trials may have stopped before timing was finalized.
    return sum(row["complete"] for row in trial["rows"])
if __name__=="__main__":
    ap=argparse.ArgumentParser()
    ap.add_argument("dir",type=Path)
    print("Verified",verify(ap.parse_args().dir),"complete")
