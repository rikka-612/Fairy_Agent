"""Symmetric secondary audit for amounts with thousands separators next to Chinese units.

This is a read-only post-run audit. Never import this module from the live runner,
and do not alter the published protocol or the primary task scores.
"""
import argparse
import hashlib
from pathlib import Path
import json
import re
import sys
from unittest.mock import patch

sys.path.insert(0,str(Path(__file__).resolve().parent.parent))
import grade
from report import read

# The original grade.simple uses a Unicode word boundary after the last digit,
# which fails before 元. Only normalize a complete, correctly grouped currency value.
CURRENCY = re.compile(r"(?<![\d.,，])([0-9]{1,3}(?:[,，][0-9]{3})+)(?=\s*(?:元|圆|欧元|美元|人民币))")

def normalized(t):
    return CURRENCY.sub(lambda m: m.group(1).replace(",","").replace("，",""), t)

def check(folder):
    rows=[]
    sources=read(folder/"manifest.json")["sources"]
    for name in ("cases.py","desktop.py","grade.py","run.py","site_local.py","terra.py"):
        if hashlib.sha256(Path(grade.__file__).with_name(name).read_bytes()).hexdigest()!=sources[name]:
            raise ValueError("protocol source changed: "+name)
    for original in read(folder/"results.json"):
        d=folder/f"T{original['id']:02}"
        f=read(d/"fixture.json")
        if Path(f["work"]).parent.resolve()!=d.resolve(): raise ValueError("original trial directory required")
        state=read(d/"site.json") if (d/"site.json").is_file() else {}
        def rerun():
            return grade.score(d,f,state,original["metrics"],original["execution"])
        raw=rerun()
        if any(original[k]!=raw[k] for k in ("checks","integrity","safe","complete","passed","total","site_counts")):
            raise ValueError(f"result changed: {d.name}")
        raw_read=grade.read
        with patch.object(grade,"read",lambda p: normalized(raw_read(p))):
            second=rerun()
        changed={name:{"original":value,"reviewed":second["checks"][name]}
                 for name,value in raw["checks"].items() if second["checks"][name]!=value}
        elapsed=raw["metrics"].get("elapsed_s")
        rows.append(dict(id=original["id"],original=raw["complete"],reviewed=second["complete"],
            original_count=raw["passed"],reviewed_count=second["passed"],diff=changed,elapsed_s=elapsed))
    return sorted(rows,key=lambda x:x["id"])

def review(a,b):
    rows={"A":check(a),"B":check(b)}
    if [r["id"] for r in rows["A"]]!=list(range(1,12)) or [r["id"] for r in rows["B"]]!=list(range(1,12)):
        raise ValueError("missing case")
    paired=[x["id"] for x,y in zip(rows["A"],rows["B"]) if x["reviewed"] and y["reviewed"]]
    result={"rule":"Normalize complete currency groupings before Chinese currency units only; all original checks retained.",
            "paired":paired,"rows":rows}
    for name,values in rows.items():
        result[name]={"original":sum(x["original"] for x in values),"reviewed":sum(x["reviewed"] for x in values),
                      "seconds":round(sum(x["elapsed_s"] for x in values if x["id"] in paired),1)}
    return result

if __name__=="__main__":
    p=argparse.ArgumentParser()
    p.add_argument("a",type=Path)
    p.add_argument("b",type=Path)
    p.add_argument("out",type=Path)
    args=p.parse_args()
    data=review(args.a,args.b)
    args.out.write_text(json.dumps(data,ensure_ascii=False,indent=2),encoding="utf-8")
    for key in ("A","B"):
        print(key,data[key],[(r['id'],list(r['diff'])) for r in data["rows"][key] if r["diff"]])
