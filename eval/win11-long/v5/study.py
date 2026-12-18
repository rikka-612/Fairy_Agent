"""Offline audit of one trial per revision. No GUI calls and no online inference."""
from pathlib import Path
import csv, hashlib, json, sys, argparse
BASE=Path(__file__).resolve().parents[1]
sys.path.insert(0,str(BASE))
from v4.compare_b4 import build as previous
from v3.compare_b3 import inspect, aggregate, read, load_trial, require

def compare(old,folders):
    b2,b3,b4,*others=folders
    reference=previous(b2,b3,b4,old/"windows-b2-b3.json",False)
    require(json.loads(json.dumps(reference))==read(old/"windows-b2-b3-b4.json"),"B2..B4 differ from archive")
    arms=reference["arms"]
    base=arms["B2"]["config"]
    refs={r["id"]:r for r in load_trial(b2)["rows"]}
    for num,folder in enumerate(others,start=5):
        arm=f"B{num}"
        trial=load_trial(folder)
        m=trial["manifest"]
        v=read(folder/"variant.json")
        require(m["arm"]==v["observer"]==arm and v["ahead"] is False,"mode")
        require(v["baseline"]==base["binary"] and m["binary"] not in [a["config"]["binary"] for a in arms.values()],"build")
        for k in ("revision","mode","order","model","effort","os","budget","driver","sources"):
            require(m[k]==base[k],"protocol mismatch "+k)
        for p,h in {**m["sources"],**v["sources"]}.items():
            require(hashlib.sha256((BASE/p).read_bytes()).hexdigest()==h,"source changed "+p)
        require(all(v["sources"][k]==h for k,h in arms["B4"]["config"]["adapters"].items()),"shared adapters")
        require([r["id"] for r in read(folder/"results.json")]==base["order"],"one ordered complete run")
        rows={}
        for raw in trial["rows"]:
            i=raw["id"]
            require(raw["checks"].keys()==refs[i]["checks"].keys() and raw["seed"]==refs[i]["seed"] and raw["name"]==refs[i]["name"],"fixture")
            r=inspect(folder,arm,raw)
            case=folder/f"T{i:02}"
            log=(case/"console.log").read_text(encoding="utf-8",errors="replace").splitlines() if (case/"console.log").exists() else []
            def diagnostic(s):
                tag=arm+"_"+s+" "
                q=[json.loads(t[len(tag):]) for t in log if t.startswith(tag)]
                if r["valid"]:require(len(q)==1,f"{arm} {i} missing {s}")
                return q[0] if q else {}
            stats=diagnostic("STATS")
            if r["valid"]:
                require(r["first_hash"]==arms["B2"]["rows"][i]["first_hash"],"different first prompt")
                require(bool(stats["halt"])==(r["status"]=="stopped"),"stop marker")
                require(stats["conflicts"]==r["conflicts"],"interrupt marker")
            r["receipts"]=stats
            if num>=6:r["native_ops"]=diagnostic("OPS")
            spec=read(case/"spec.json") if (case/"spec.json").exists() else {}
            pins={(w["pid"],w["id"]) for w in spec.get("fixture_windows",[])}
            root=Path(read(case/"fixture.json")["work"]).resolve()
            for doc in spec.get("opened_documents",[]):
                require((doc["pid"],doc["hwnd"]) in pins and Path(doc["path"]).resolve().is_relative_to(root),"out of scope")
            r["opened_documents"]=len(spec.get("opened_documents",[]))
            r["fixture_s"]=read(case/"wall.json")["whole_fixture_s"]
            rows[i]=r
        require(len(rows)==11,"missing results")
        arms[arm]=dict(config={**m,**v,"sources":m["sources"],"adapters":v["sources"]},rows=rows,all=aggregate(list(rows.values())))
    def paired(key,ref,field):
        ids=sorted(i for i,r in arms[ref]["rows"].items() if r[field] and arms[key]["rows"][i][field])
        t=lambda k:round(sum(arms[k]["rows"][i]["wall"] for i in ids),2)
        return dict(ids=ids,ref=t(ref),trial=t(key),saving_pct=round((1-t(key)/t(ref))*100,2) if t(ref) else None)
    last=list(arms)[-1]
    pairs={key:{field:paired(last,key,field) for field in ["complete","delivery","valid"]} for key in arms if key!=last}
    return dict(arms=arms,reference=last,paired=pairs)

def export(d,out):
    out.mkdir(parents=True,exist_ok=True)
    name=f"windows-b2-to-{d['reference'].lower()}"
    (out/(name+".json")).write_text(json.dumps(d,ensure_ascii=False,indent=2)+"\n",encoding="utf-8")
    fields="complete delivery passed total status reason wall model rounds steps failures foreground safe observer_turns on_time conflicts defers replans undo undone after_finish_rounds after_finish_model_s grace_s changed_source_cells".split()
    with (out/(name+".csv")).open("w",encoding="utf-8-sig",newline="") as fp:
        w=csv.writer(fp)
        w.writerow(["version","task","name"]+fields+["native_attempted","native_verified","input","cached","uncached","hit_pct","planner_uncached","observer_uncached","unmet"])
        for k,a in d["arms"].items():
            z=a["all"]
            print(k,*[z[key] for key in ["complete","delivery","passed","wall","valid","safe","rounds","steps","observer_turns","on_time","grace_s"]],z["all_usage"]["miss"])
            for i,r in sorted(a["rows"].items()):
                u=r["all_usage"]
                ops=r.get("native_ops",{})
                w.writerow([k,f"T{i:02}",r["name"]]+[r[f] for f in fields]+[ops.get("attempted",0),ops.get("verified",0),u["inputs"],u["hits"],u["miss"],u["rate"],r["primary"]["miss"],r["side"]["miss"],"、".join(r["unmet"])])
    print("Strict B2 common",d["paired"]["B2"]["complete"])

if __name__=="__main__":
    p=argparse.ArgumentParser()
    p.add_argument("--archive",type=Path,required=True)
    p.add_argument("--out",type=Path,required=True)
    p.add_argument("runs",type=Path,nargs="+")
    args=p.parse_args()
    export(compare(args.archive,args.runs),args.out)
