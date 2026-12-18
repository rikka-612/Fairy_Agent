"""Offline audit of one trial per revision. No GUI calls and no online inference."""
from pathlib import Path
import csv, hashlib, json, sys, argparse
BASE=Path(__file__).resolve().parents[1]
sys.path.insert(0,str(BASE))
from v4.compare_b4 import build as previous
from v3.compare_b3 import inspect, aggregate, read, load_trial, require

def audit_race(case,row,num):
    timings=read(case/"timing.json")
    b=read(case/"branches.json")
    records=read(case/"bootstrap.json") if (case/"bootstrap.json").is_file() else None
    counts={"deterministic_reads":0,"contested":0,"alternate":0,"missing_usage":0,"model_calls":0,"extra":0,"repaired":0,"uncached":0,"cached":0}
    if records:
        require(records["round"]==timings[0]["round"]==1 and records["tools"]==timings[0]["tools"],"opening")
        require(set(records["tools"])<={"observe","browser_read_text","browser_observe"},"unauthorized opening")
        counts["deterministic_reads"]=len(records["tools"])
    for index,t in enumerate(timings[1 if records else 0:]):
        contenders=[r for r in b if r["round"]==t["round"]]
        winners=[r for r in contenders if r["won"]]
        require(len({r["snapshot"] for r in contenders})==1,"same state")
        if index==0:
            group=[r for r in contenders if not r.get("rebuild")]
            if num==10:
                require(len(group)==3 and len({r["request"] for r in group})==1,"shared first model input")
            else:
                initial=[r for r in group if r["request"]==group[0]["request"]]
                require(len(initial) in (1,3) and len({r["lane"] for r in initial})==len(initial),"branch width")
                if len(group)>len(initial):require(any(r.get("held_for_review") for r in initial),"untracked second proposal")
        if t["tools"]==["abandoned_turn"]:
            require(not winners,"abandoned winner")
            continue
        require(len(winners)==1 and winners[0]["tools"]==t["tools"],"multiple dispatch")
        win=winners[0]
        if not win["primary"]:
            counts["alternate"]+=1
            if not set(win["tools"])<={"observe","list_apps","list_windows","browser_read_text","browser_observe"}:
                require(sum(1 for r in contenders if r.get("proposal")==win["proposal"])>=2,"alternate mutation lacked consensus")
        counts["contested"]+=int(len({r["lane"] for r in contenders})>1)
        counts["extra"]+=sum(r["started"] for r in contenders)-1
    for r in b:
        if r["started"]:
            counts["model_calls"]+=1
            u=r["usage"]
            counts["missing_usage"]+=int(not u.get("inputTokens"))
            counts["uncached"]+=u.get("inputTokens",0)-u.get("cachedInputTokens",0)
            counts["cached"]+=u.get("cachedInputTokens",0)
            counts["repaired"]+=int(r.get("rebuild",False))
            counts["boundary_review"]=counts.get("boundary_review",0)+int(r.get("held_for_review",False))
    return counts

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
        runtime=v["observer"]
        require(m["arm"]==arm and v["ahead"] is False,"mode")
        if num>=10:
            require(v["scheduler"]==m["experiment"]==arm and runtime==m["observer"]=="B9","native mode")
        else:require(runtime==arm,"observer")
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
            r=inspect(folder,runtime,raw)
            case=folder/f"T{i:02}"
            log=(case/"console.log").read_text(encoding="utf-8",errors="replace").splitlines() if (case/"console.log").exists() else []
            def diagnostic(s):
                tag=runtime+"_"+s+" "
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
            if num>=10: r["scheduler"]=audit_race(case,r,num)
            rows[i]=r
        require(len(rows)==11,"missing results")
        arms[arm]=dict(config={**m,**v,"sources":m["sources"],"adapters":v["sources"]},rows=rows,all=aggregate(list(rows.values())))
        if num>=9:
            arms[arm]["suite"]=read(folder/"suite.json")
            require(arms[arm]["suite"]["wall_s"]+.01>=sum(r["fixture_s"] for r in rows.values()),"suite time")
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
