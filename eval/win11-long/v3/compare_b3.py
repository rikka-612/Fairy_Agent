"""Compare the previous Windows B2 (A) and one B3 run, both without lookahead.
This offline audit only reads fixture logs and reports aggregate counts and check names.
"""
import argparse, csv, hashlib, json, sys
from collections import Counter
from pathlib import Path
ROOT=Path(__file__).resolve().parents[1]
sys.path.insert(0,str(ROOT))
from report import load_trial,read
from v2.analyze import changed_source_cells,usage,total
from v3.audit import once,lines

def require(value,msg):
    if not value:raise ValueError(msg)

def inspect(folder,arm,r):
    i=r["id"]
    case=folder/f"T{i:02}"
    m=r["metrics"]
    valid=not r["execution"].startswith("error:") and "elapsed_s" in m
    require(r["complete"]==(r["delivery"] and r["execution"]=="ok"),"grade")
    require(r["passed"]==sum(r["checks"].values()) and r["total"]==len(r["checks"]),"checks")
    prefix=read(case/"prefix.json") if (case/"prefix.json").exists() else []
    timing=read(case/"timing.json") if (case/"timing.json").exists() else []
    h=prefix[0]["initial"] if prefix else None
    require(all(p["initial"]==h and p["intact"] for p in prefix),"planner input history")
    if valid:require(h and len(prefix)==len(timing)==m["rounds"],"rounds")
    raw=(case/"console.log").read_text(encoding="utf-8",errors="replace") if (case/"console.log").exists() else ""
    if valid:require("V2_MODE "+arm in raw and "AHEAD_MODE false" in raw,"runtime mode")
    require("PREFETCH " not in raw and not (case/"draft.jsonl").exists(),"lookahead active")
    trace=[json.loads(s[10:]) for s in raw.splitlines() if s.startswith("V2_METRIC ")]
    events=lines(case/"observer.jsonl")
    byid={e["id"]:e for e in events}
    require(len(byid)==len(events) and len({x["round"] for x in trace})==len(trace),"duplicate observer")
    require(all((e["model"],e["effort"])==("gpt-6-luna","low") for e in events),"observer model")
    for x in trace:
        require(x["mode"]==arm and not x.get("lookahead"),"wrong observer")
        if x["status"] not in ("late","unavailable"):
            e=byid.get(x["round"],{})
            require(e.get("end")=="completed" and not e.get("cancelled"),"stale reply")
        if x.get("interrupted"):require(arm in ("B3","B4","B5","B6","B7","B8","B9") and x["status"]=="mismatch" and x["confidence"]>=90,"interrupt")
    primary=usage(m.get("usage",timing[-1]["usage"] if timing else {}))
    side=usage(max((e.get("cumulative") or {} for e in events),key=lambda v:v.get("totalTokens",0),default={}))
    reviews=Counter(k for row in lines(case/"review.jsonl") for k in row["events"])
    finishing=[t["round"] for t in timing if "finish" in t["tools"]]
    after=[t for t in timing if finishing and t["round"]>finishing[0]]
    unused=[byid.get(t["round"],{}) for t in trace if t["status"]=="unavailable"]
    # load_trial strips free text. Classify only the two native terminal
    # markers before exporting, without persisting any summary text.
    summary=read(case/"metrics.json").get("summary","") if (case/"metrics.json").is_file() else ""
    status=r["execution"].split(":")[0]
    reason=("evidence" if status=="stopped" and summary.startswith("未取得足够证据") else
            "contradiction" if status=="stopped" and summary.startswith("多次核对仍有明确偏差") else status)
    row=dict(id=i,name=r["name"],complete=r["complete"],delivery=r["delivery"],
        passed=r["passed"],total=r["total"],safe=r["safe"],unmet=[k for k,v in r["checks"].items() if not v],
        status=status,reason=reason,valid=valid,wall=m.get("elapsed_s"),model=m.get("model_s"),
        first_s=timing[0]["model_s"] if timing else None,rounds=m.get("rounds"),steps=m.get("steps"),
        failures=m.get("failures"),foreground=m.get("fg_requests"),first_hash=h,
        primary=primary,side=side,all_usage=total([primary,side]),observer_turns=len(trace),
        on_time=sum(t["status"] not in ("late","unavailable") for t in trace),
        corrections=sum(t["reconsider"] for t in trace),early=sum(t["early"] for t in trace),
        verdicts=dict(Counter(t["status"] for t in trace)),changed_source_cells=changed_source_cells(case),
        grace_s=round(sum(t.get("grace_ms",0) for t in trace)/1000,3),
        rejected_reply=sum(e.get("end")=="completed" and not e.get("error") and not e.get("cancelled") for e in unused),
        finish_rounds=len(finishing),after_finish_rounds=len(after),
        after_finish_model_s=round(sum(t["model_s"] for t in after),3),
        conflicts=sum(t.get("interrupted",False) for t in trace),
        aborted=sum("abandoned_turn" in t["tools"] for t in timing),
        stops=len(list(case.glob("stop-*"))),replans=reviews["replan"],defers=reviews["defer"],
        held=reviews["held_tool"],undo=sum(s["tool"]=="scoped_undo" for s in r["timeline"]),
        undone=sum(s["tool"]=="scoped_undo" and s["ok"] for s in r["timeline"]),
        evidence_stop=int(reason=="evidence"),conflict_stop=int(reason=="contradiction"),
        ok_incomplete=int(status=="ok" and not r["delivery"]),
        delivered_stopped=int(r["delivery"] and status!="ok"),
        observer_missing_usage=sum(not e.get("usage") for e in events))
    if arm=="B2":
        old=once(folder,"A",r)
        require(not old["launches"] and all(row[k]==old[k] for k in row.keys() & old.keys()),"B2 audit")
    return row

def aggregate(rows):
    valid=[r for r in rows if r["valid"]]
    z=dict(tasks=len(rows),valid=len(valid))
    for k in ("passed","total","safe","complete","delivery","observer_turns","on_time","corrections",
              "early","conflicts","aborted","stops","replans","defers","held","undo","undone",
              "evidence_stop","conflict_stop","ok_incomplete","delivered_stopped","observer_missing_usage",
              "finish_rounds","after_finish_rounds","rejected_reply"):
        z[k]=sum(r[k] for r in rows)
    for k in ("wall","model","first_s","steps","rounds","failures","foreground","grace_s","after_finish_model_s"):
        z[k]=round(sum(r[k] for r in valid),3)
    for k in ("primary","side","all_usage"): z[k]=total([r[k] for r in rows])
    z["verdicts"]=dict(sum((Counter(r["verdicts"]) for r in rows),Counter()))
    z["status"]=dict(Counter(r["status"] for r in rows))
    z["other_s"]=round(z["wall"]-z["model"]-z["grace_s"],3)
    z["after_first_s"]=round(z["wall"]-z["first_s"],3)
    return z

def compare(b2,b3,partial):
    arms={}
    items={}
    for key,folder in (("B2",b2),("B3",b3)):
        trial=load_trial(folder)
        m=trial["manifest"]
        v=read(folder/"variant.json")
        require(m["arm"]==("A" if key=="B2" else "B3") and v["observer"]==key and not v["ahead"],"arm")
        require((m["model"],m["effort"])==("gpt-6.1-terra","medium"),"planner")
        require(sorted(m["order"])==list(range(1,12)),"order")
        raw=[r["id"] for r in read(folder/"results.json")]
        require(raw==m["order"][:len(raw)] and (len(raw)==11 or (key=="B3" and partial)),"not one attempt per task")
        for p,h in {**m["sources"],**v["sources"]}.items():
            require(hashlib.sha256((ROOT/p).read_bytes()).hexdigest()==h,"changed adapter "+p)
        items[key]={r["id"]:r for r in trial["rows"]}
        rows={r["id"]:inspect(folder,key,r) for r in trial["rows"]}
        arms[key]=dict(config={**m,**v,"sources":m["sources"],"adapters":v["sources"]},rows=rows,all=aggregate(list(rows.values())))
    c,d=(v["config"] for v in arms.values())
    require(c["binary"]==d["baseline"]!=d["binary"],"wrong baseline")
    for name in ("revision","mode","order","model","effort","os","budget","driver","sources","ahead"):
        require(c[name]==d[name],"protocol "+name)
    for name in ("v2/observer.py","v2/experiment.py"):
        require(c["adapters"][name]==d["adapters"][name],"adapter "+name)
    a,b=arms["B2"]["rows"],arms["B3"]["rows"]
    ids=sorted(b)
    for i in ids:
        x,y=items["B2"][i],items["B3"][i]
        require(x["checks"].keys()==y["checks"].keys() and x["seed"]==y["seed"] and x["name"]==y["name"],"fixture differs")
        require(a[i]["first_hash"]==b[i]["first_hash"] or not b[i]["valid"],"initial input")
    paired=[i for i in ids if a[i]["valid"] and b[i]["valid"]]
    def subset(which):
        return dict(ids=which,B2=aggregate([a[i] for i in which]),B3=aggregate([b[i] for i in which]))
    return dict(arms=arms,comparison=dict(checked=ids,matching_first_hash=[i for i in ids if a[i]["first_hash"]==b[i]["first_hash"]],
        paired=subset(paired),delivered_both=subset([i for i in paired if a[i]["delivery"] and b[i]["delivery"]]),
        passed_both=subset([i for i in paired if a[i]["complete"] and b[i]["complete"]]),
        gain=[i for i in ids if b[i]["passed"]>a[i]["passed"]],
        loss=[i for i in ids if b[i]["passed"]<a[i]["passed"]],
        new_delivery=[i for i in ids if b[i]["delivery"] and not a[i]["delivery"]],
        lost_delivery=[i for i in ids if a[i]["delivery"] and not b[i]["delivery"]]))

def main():
    p=argparse.ArgumentParser(description=__doc__)
    for k in ("b2","b3","out"):p.add_argument("--"+k,type=Path,required=True)
    p.add_argument("--partial",action="store_true")
    a=p.parse_args()
    obj=compare(a.b2,a.b3,a.partial)
    a.out.mkdir(exist_ok=True,parents=True)
    basename="partial-b2-b3" if a.partial else "windows-b2-b3"
    (a.out/(basename+".json")).write_text(json.dumps(obj,ensure_ascii=False,indent=2)+"\n",encoding="utf-8")
    fields=("complete","delivery","passed","status","reason","wall","model","rounds","steps","failures","safe",
            "observer_turns","on_time","grace_s","conflicts","aborted","replans","defers","held","undo","undone",
            "finish_rounds","after_finish_rounds","after_finish_model_s","rejected_reply","miss","cache_pct","unmet")
    with (a.out/(basename+".csv")).open("w",encoding="utf-8-sig",newline="") as stream:
        w=csv.writer(stream)
        w.writerow(["task","name","total"]+[arm+"_"+k for k in fields for arm in ("B2","B3")])
        for i in obj["comparison"]["checked"]:
            x,y=[v["rows"][i] for v in obj["arms"].values()]
            def cell(r,k):
                if k=="unmet":return "、".join(r[k])
                if k in ("miss","cache_pct"):return r["all_usage"]["miss" if k=="miss" else "rate"]
                return r[k]
            w.writerow([f"T{i:02}",x["name"],x["total"]]+[cell(r,k) for k in fields for r in (x,y)])
    for name,arm in obj["arms"].items():
        z=arm["all"]
        print(name,{k:z[k] for k in ("tasks","valid","complete","delivery","passed","total","wall","model","grace_s","conflicts","replans","defers","undo","all_usage")})
    print("matched",len(obj["comparison"]["matching_first_hash"]))

if __name__=="__main__":main()
