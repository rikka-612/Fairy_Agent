"""Audit the preliminary repeats separately. Never mix them into the formal comparison."""
import argparse
from analyze import ARMS,load_trial,read,observer,usage,changed_source_cells
from pathlib import Path
import hashlib,json

def audit(root):
    result={}
    for k,arm in enumerate(ARMS):
        folder=root/f"v2-p{k}"
        trial=load_trial(folder)
        src=trial["manifest"]["sources"]
        if trial["manifest"]["order"]!=[2,3,5] or any(hashlib.sha256((Path(__file__).resolve().parent.parent/name).read_bytes()).hexdigest()!=digest for name,digest in src.items()):
            raise ValueError("pilot mismatch")
        entries=[]
        for item in trial["rows"]:
            case=folder/f"T{item['id']:02}"
            receipt=read(case/"result.json")
            if receipt["checks"]!=item["checks"] or item["execution"]!="ok":raise ValueError("unstable pilot")
            m=item["metrics"]
            entries.append(dict(id=item["id"],name=item["name"],safe=item["safe"],complete=item["complete"],
                passed=item["passed"],total=item["total"],unmet=[name for name,v in item["checks"].items() if not v],
                elapsed=m["elapsed_s"],rounds=m["rounds"],foreground=m["fg_requests"],main=usage(m["usage"]),
                changed_source_cells=changed_source_cells(case),
                observer=observer(case,arm,k==0)))
        result[arm]=dict(manifest=trial["manifest"],rows=entries)
    return {"formal":False,"notes":"A pilot used the previous executable with observer off. B pilots used the first v2 build. The final matrix uses a common rebuilt binary. Pilot scores are never pooled with that matrix.","arms":result}
if __name__=="__main__":
    p=argparse.ArgumentParser()
    p.add_argument("root",type=Path)
    p.add_argument("out",type=Path)
    a=p.parse_args()
    data=audit(a.root)
    a.out.write_text(json.dumps(data,ensure_ascii=False,indent=2),encoding="utf-8")
    for name,v in data["arms"].items():
        print(name,[r["passed"] for r in v["rows"]],sum(r["observer"]["hints"] for r in v["rows"]))
