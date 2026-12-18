"""Offline B2/B3/B4 audit. Never opens UI or calls a model."""
from pathlib import Path
import argparse, csv, json, hashlib, sys
ROOT=Path(__file__).resolve().parents[1]
sys.path.insert(0,str(ROOT))
from v3.compare_b3 import compare as previous, inspect, aggregate, read, load_trial, require
from collections import Counter

def build(b2,b3,b4,archive,partial):
    baseline=previous(b2,b3,False)
    require(json.loads(json.dumps(baseline))==read(archive),"historical data differs from archived B2 and B3")
    t=load_trial(b4)
    ref=load_trial(b2)
    manifest=t["manifest"]
    variant=read(b4/"variant.json")
    require(manifest["arm"]=="B4" and variant["observer"]=="B4" and not variant["ahead"],"B4 settings")
    require(variant["baseline"]==ref["manifest"]["binary"]!=manifest["binary"],"incorrect binaries")
    for k in ("revision","mode","order","model","effort","os","budget","driver","sources"):
        require(manifest[k]==ref["manifest"][k],"protocol mismatch "+k)
    for name,h in {**manifest["sources"],**variant["sources"]}.items():
        require(hashlib.sha256((ROOT/name).read_bytes()).hexdigest()==h,"changed adapter "+name)
    for name,h in read(b3/"variant.json")["sources"].items():
        require(variant["sources"][name]==h,"B3 shared source mismatch "+name)
    order=[r["id"] for r in read(b4/"results.json")]
    require(order==manifest["order"][:len(order)] and (partial or len(order)==11),"single ordered run required")
    refs={r["id"]:r for r in ref["rows"]}
    arms=baseline["arms"]
    rows={}
    for r in t["rows"]:
        i=r["id"]
        require(r["checks"].keys()==refs[i]["checks"].keys() and r["seed"]==refs[i]["seed"] and r["name"]==refs[i]["name"],"fixture")
        v=inspect(b4,"B4",r)
        case=b4/f"T{i:02}"
        raw=(case/"console.log").read_text(encoding="utf-8",errors="replace") if (case/"console.log").exists() else ""
        stats=[json.loads(x[9:]) for x in raw.splitlines() if x.startswith("B4_STATS ")]
        if v["valid"]:
            require(len(stats)==1 and v["first_hash"]==arms["B2"]["rows"][i]["first_hash"]==arms["B3"]["rows"][i]["first_hash"],"missing diagnostics or unequal prompt")
            require(bool(stats[0]["halt"])==(v["reason"] in ("evidence","contradiction") or v["status"]=="stopped"),"stop reason")
            require(stats[0]["conflicts"]==v["conflicts"],"conflict log mismatch")
        v["receipts"]=stats[0] if stats else {}
        spec=read(case/"spec.json") if (case/"spec.json").exists() else {}
        targets={(w["pid"],w["id"]) for w in spec.get("fixture_windows",[])}
        scope=Path(read(case/"fixture.json")["work"]).resolve()
        for doc in spec.get("opened_documents",[]):
            require((doc["pid"],doc["hwnd"]) in targets and Path(doc["path"]).resolve().is_relative_to(scope),"document outside fixture")
        v["opened_documents"]=len(spec.get("opened_documents",[]))
        rows[i]=v
    arms["B4"]=dict(config={**manifest,**variant,"sources":manifest["sources"],"adapters":variant["sources"]},rows=rows,all=aggregate(list(rows.values())))
    keys=sorted(rows)
    paired=[i for i in keys if all(a["rows"][i]["valid"] for a in arms.values())]
    def group(ids):
        return dict(ids=ids,**{k:aggregate([v["rows"][i] for i in ids]) for k,v in arms.items()})
    def changes(k):
        old=arms[k]["rows"]
        return dict(gain=[i for i in keys if rows[i]["passed"]>old[i]["passed"]],
                    loss=[i for i in keys if rows[i]["passed"]<old[i]["passed"]],
                    new_delivery=[i for i in keys if rows[i]["delivery"] and not old[i]["delivery"]],
                    lost_delivery=[i for i in keys if old[i]["delivery"] and not rows[i]["delivery"]],
                    new_complete=[i for i in keys if rows[i]["complete"] and not old[i]["complete"]],
                    lost_complete=[i for i in keys if old[i]["complete"] and not rows[i]["complete"]])
    checks=[i for i in keys if rows[i]["first_hash"] and rows[i]["first_hash"]==arms["B2"]["rows"][i]["first_hash"]]
    return dict(arms=arms,comparison=dict(checked=keys,matching_first_hash=checks,paired=group(paired),
        delivered_all=group([i for i in paired if all(a["rows"][i]["delivery"] for a in arms.values())]),
        previous_successes=group([i for i in paired if arms["B2"]["rows"][i]["delivery"] and arms["B3"]["rows"][i]["delivery"]]),
        passed_all=group([i for i in paired if all(a["rows"][i]["complete"] for a in arms.values())]),
        versus_b2=changes("B2"),versus_b3=changes("B3")))

def export(data,out,partial):
    out.mkdir(exist_ok=True,parents=True)
    base="partial-b4" if partial else "windows-b2-b3-b4"
    (out/(base+".json")).write_text(json.dumps(data,ensure_ascii=False,indent=2)+"\n",encoding="utf-8")
    fields=("passed","complete","delivery","reason","wall","model","grace_s","first_s","rounds","steps","failures","safe",
        "observer_turns","on_time","conflicts","aborted","replans","defers","undo","undone","finish_rounds","after_finish_rounds",
        "after_finish_model_s","rejected_reply","miss","cache_pct","unmet")
    signals=("matches","different","ui_matches","verified","objects")
    arms=data["arms"]
    with (out/(base+".csv")).open("w",encoding="utf-8-sig",newline="") as fp:
        w=csv.writer(fp)
        w.writerow(["task","name","total"]+[k+"_"+f for f in fields for k in arms]+["B4_"+k for k in signals])
        def get(row,f):
            if f in ("miss","cache_pct"):return row["all_usage"]["miss" if f=="miss" else "rate"]
            if f=="unmet":return "、".join(row[f])
            return row[f]
        for i in data["comparison"]["checked"]:
            v=arms["B4"]["rows"][i]
            w.writerow([f"T{i:02}",v["name"],v["total"]]+[get(a["rows"][i],f) for f in fields for a in arms.values()]
                       +[v["receipts"].get(k) for k in signals])
    for k,a in arms.items():
        z=a["all"]
        print(k,{key:z[key] for key in ("tasks","valid","safe","complete","delivery","passed","total","wall","model","grace_s","conflicts","defers","status")})
    print("Matched prompts",len(data["comparison"]["matching_first_hash"]))

if __name__=="__main__":
    p=argparse.ArgumentParser(description=__doc__)
    for opt in ("b2","b3","b4","archive","out"):p.add_argument("--"+opt,type=Path,required=True)
    p.add_argument("--partial",action="store_true")
    a=p.parse_args()
    export(build(a.b2,a.b3,a.b4,a.archive,a.partial),a.out,a.partial)
