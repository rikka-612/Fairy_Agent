"""Audit the blocked Windows experiment. Does not admit reruns or substitute missing times."""
import argparse,csv,hashlib,json,sys
from pathlib import Path
from collections import Counter
BASE=Path(__file__).resolve().parent
sys.path.insert(0,str(BASE.parent))
from report import load_trial,read
from b1.numeric_review import check
from cases import ROWS, load_workbook

ARMS=("A","B0","B1","B2")
def digest(path):
    return hashlib.sha256(path.read_bytes()).hexdigest()

def usage(u):
    n=u.get("inputTokens",0)
    h=u.get("cachedInputTokens",0)
    if not 0<=h<=n:raise ValueError("Impossible cache counts")
    return dict(inputs=n,hits=h,miss=n-h,outputs=u.get("outputTokens",0),
                rate=round(100*h/n,2) if n else None)

def total(items):
    return usage({"inputTokens":sum(x["inputs"] for x in items),
                  "cachedInputTokens":sum(x["hits"] for x in items),
                  "outputTokens":sum(x["outputs"] for x in items)})

def changed_source_cells(case):
    """Additional diagnostic only. Same source columns as the frozen grader."""
    if case.name!="T03":return []
    path=Path(read(case/"fixture.json")["files"][0])
    try:
        wb=load_workbook(path,data_only=False)
        try:
            ws=wb.active
            return [ws.cell(k,j).coordinate for k,row in enumerate(ROWS,2)
                    for j,v in enumerate(row,1) if ws.cell(k,j).value!=v]
        finally: wb.close()
    except (OSError,ValueError,KeyError):
        return None

def observer(folder,mode,failed):
    logs=folder/"console.log"
    raw=logs.read_text(encoding="utf-8",errors="replace") if logs.exists() else ""
    if not failed and f"V2_MODE {mode}" not in raw:raise ValueError("wrong native lane")
    trace=[json.loads(s[10:]) for s in raw.splitlines() if s.startswith("V2_METRIC ")]
    meta=folder/"observer.jsonl"
    events=[json.loads(s) for s in meta.read_text(encoding="utf-8").splitlines()] if meta.exists() else []
    if mode=="A" and (events or trace): raise ValueError("observer leaked into A")
    if len({e["round"] for e in trace})!=len(trace) or len({e["id"] for e in events})!=len(events):
        raise ValueError("Duplicate dispatch")
    ids={x["id"]:x for x in events}
    last={}
    updates=0
    for x in events:
        if (x["model"],x["effort"])!=("gpt-6-luna","low"):raise ValueError("observer switched models")
        u=x.get("cumulative") or {}
        if u.get("totalTokens",0)>last.get("totalTokens",0):
            updates+=1
            last=u
    for x in trace:
        if x["mode"]!=mode or (x["reconsider"] and mode!="B2"):raise ValueError("wrong correction lane")
        if x["early"] and (mode not in ("B1","B2") or not x["native"] or x["status"]!="complete"):
            raise ValueError("early without native proof")
        if x.get("grace_ms",0):raise ValueError("unexpected grace period")
        if x["status"] not in ("late","unavailable"):
            e=ids.get(x["round"],{})
            if e.get("end")!="completed" or e.get("cancelled"):raise ValueError("not a current reply")
    return dict(dispatched=len(trace),timely=sum(x["status"] not in ("late","unavailable") for x in trace),
        verified=sum(x["native"] for x in trace),early=sum(x["early"] for x in trace),
        hints=sum(x["reconsider"] for x in trace),updates=updates,usage=usage(last),
        replies=dict(Counter(x.get("end","unavailable") for x in events)),trace=trace)

def audit_folder(folder,arm,plan):
    trial=load_trial(folder)
    manifest=trial["manifest"]
    variant=read(folder/"variant.json")
    if variant["mode"]!=arm or manifest["arm"]!=("A" if arm=="A" else "B"):raise ValueError("mode")
    if manifest["order"]!=[r["id"] for r in plan] or [r["id"] for r in read(folder/"results.json")]!=manifest["order"]:
        raise ValueError("ordered 11 tasks required")
    for name in ("experiment.py","observer.py","matrix.py"):
        if digest(BASE/name)!=variant["sources"][name]:raise ValueError(name+" changed")
    review={x["id"]:x for x in check(folder)}
    rows=[]
    for r in trial["rows"]:
        i=r["id"]
        case=folder/f"T{i:02}"
        metrics=r["metrics"]
        error=r["execution"].startswith("error:") or "elapsed_s" not in metrics
        stamps=read(case/"prefix.json") if (case/"prefix.json").exists() else []
        initial=stamps[0]["initial"] if stamps else None
        stable=all(s["intact"] and s["initial"]==initial for s in stamps)
        if not error and (not initial or len(stamps)!=metrics["rounds"] or not stable):
            raise ValueError(f"T{i:02} history inconsistency")
        if r["complete"]!=(r["execution"]=="ok" and r["delivery"]):raise ValueError("invalid grade")
        obs=observer(case,arm,error)
        timing=read(case/"timing.json") if (case/"timing.json").exists() else []
        proposals={z["round"]:z["tools"] for z in timing}
        for x in obs["trace"]:
            calls=proposals.get(x["round"],[])
            x["first_proposal"]=calls[0] if calls and calls[0].isascii() and calls[0].isidentifier() else None
            # Only an eligibility count on the frozen proposal. Never infer what
            # the model would have chosen after a correction.
            x["mismatch_at_finish"]=x["status"]=="mismatch" and x["confidence"]>=90 and x["first_proposal"]=="finish"
            if x["reconsider"] and not x["mismatch_at_finish"]:
                raise ValueError("unexpected intervention")
        main=usage(metrics.get("usage",{}))
        first=usage(timing[0]["usage"]) if timing else usage({})
        request_log=case/"transport/transport.log"
        connection=request_log.read_text(encoding="utf-8",errors="ignore").lower() if request_log.exists() else ""
        rv=review[i]
        rows.append(dict(id=i,name=r["name"],safe=r["safe"],complete=r["complete"],reviewed=rv["reviewed"],
            passed=r["passed"],total=r["total"],review_count=rv["reviewed_count"],corrections=list(rv["diff"]),
            unmet=[key for key,value in r["checks"].items() if not value],
            status=r["execution"].split(":")[0],error=error,
            seconds=metrics.get("elapsed_s"),model=metrics.get("model_s"),rounds=metrics.get("rounds"),
            first_s=timing[0]["model_s"] if timing else None,
            retry_messages=connection.count("retry"),changed_source_cells=changed_source_cells(case),
            steps=metrics.get("steps"),failures=metrics.get("failures"),foreground=metrics.get("fg_requests"),
            fixture=read(case/"wall.json")["whole_fixture_s"],
            main=main,first=first,observer=obs,combined=total([main,obs["usage"]]),
            initial=initial,history_stable=stable,tool_counts=r["tool_counts"],seed=r["seed"]))
    return dict(variant=variant,manifest=manifest,rows=rows)

def summarize(rows):
    good=[r for r in rows if not r["error"]]
    observers=[r["observer"] for r in rows]
    seq=[q for r in observers for q in r["trace"]]
    return dict(n=len(rows),timed=len(good),complete=sum(x["complete"] for x in rows),
        reviewed=sum(x["reviewed"] for x in rows),checks=sum(x["passed"] for x in rows),
        possible=sum(x["total"] for x in rows),safe=sum(x["safe"] for x in rows),
        **{k:round(sum(x[k] for x in good),3) for k in ("seconds","model","rounds","steps","failures","foreground","fixture")},
        **{k:total([r[k] for r in good]) for k in ["main","first","combined"]},
        after_first_miss=sum(x["main"]["miss"]-x["first"]["miss"] for x in good),
        first_s=round(sum(x["first_s"] for x in good),3),
        after_first_s=round(sum(x["seconds"]-x["first_s"] for x in good),3),
        **{k:sum(r[k] for r in observers) for k in ("dispatched","timely","updates","verified","early","hints")},
        conflicts_at_close=sum(x["mismatch_at_finish"] for x in seq),
        side=total([r["usage"] for r in observers]),verdicts=dict(Counter(x["status"] for x in seq)))

def common(data,arms,flag):
    return [i for i in range(1,12) if all(data[a]["rows"][i-1][flag] and not data[a]["rows"][i-1]["error"] for a in arms)]

def subset(data,arms,ids):
    return dict(ids=ids,results={a:summarize([x for x in data[a]["rows"] if x["id"] in ids]) for a in arms})

def evaluate(root,out):
    plan=read(root/"order.json")
    if len(plan)!=11 or sorted(x["id"] for x in plan)!=list(range(1,12)) or any(set(x["arms"])!=set(ARMS) for x in plan):
        raise ValueError("unbalanced comparison")
    data={arm:audit_folder(root/f"arm{k}",arm,plan) for k,arm in enumerate(ARMS)}
    base=data["A"]
    for arm,test in data.items():
        for k in ("revision","model","effort","order","binary","driver","budget","os","sources"):
            if test["manifest"][k]!=base["manifest"][k]:raise ValueError(k+" not matched")
        if arm!="A" and not any(x["observer"]["updates"] for x in test["rows"]):
            raise ValueError(arm+" no observer usage")
        for i,(x,y) in enumerate(zip(base["rows"],test["rows"]),1):
            if x["id"]!=i or any(x[k]!=y[k] for k in ("id","name","total","seed")):
                raise ValueError(f"T{i:02} inputs differ")
            if x["initial"] and y["initial"] and x["initial"]!=y["initial"]:
                raise ValueError(f"T{i:02} initial messages or tools differ")
    full={mode:summarize(t["rows"]) for mode,t in data.items()}
    report=dict(order=plan,arms=data,summary=full)
    for flag in ("complete","reviewed"):
        report[flag]={"all":subset(data,ARMS,common(data,ARMS,flag))}
        for a in ARMS[1:]:
            report[flag][a]=subset(data,("A",a),common(data,("A",a),flag))
    out.mkdir(parents=True,exist_ok=True)
    (out/"windows-v2.json").write_text(json.dumps(report,ensure_ascii=False,indent=2),encoding="utf-8")
    with (out/"windows-v2.csv").open("w",encoding="utf-8-sig",newline="") as stream:
        w=csv.writer(stream)
        w.writerow("编号,题名,组,原评分通过,金额复核通过,通过项,总项,耗时秒,主路秒,轮次,工具步,失败步,前台请求,保护条件,并行次数,按时返回,有执行器回执,提前结束,纠错,主路输入,主路缓存,首轮未缓存,后续未缓存,观察输入,观察缓存,已知合计未缓存,原评分未通过项,主路首轮秒,Excel原始列变动单元格,后续历史完整,相同题目首轮输入摘要".split(","))
        for i in range(11):
            for a in ARMS:
                r=data[a]["rows"][i]
                v=r["observer"]
                w.writerow([f"T{i+1:02}",r["name"],a,*[r[k] for k in ("complete","reviewed","passed","total","seconds","model","rounds","steps","failures","foreground","safe")],
                    *[v[k] for k in ("dispatched","timely","verified","early","hints")],
                    r["main"]["inputs"] if not r["error"] else None,r["main"]["hits"] if not r["error"] else None,
                    r["first"]["miss"] if not r["error"] else None,r["main"]["miss"]-r["first"]["miss"] if not r["error"] else None,
                    v["usage"]["inputs"] if v["updates"] or not v["dispatched"] else None,
                    v["usage"]["hits"] if v["updates"] or not v["dispatched"] else None,
                    r["combined"]["miss"] if not r["error"] else None,"、".join(r["unmet"]),r["first_s"],
                    "、".join(r["changed_source_cells"] or []),r["history_stable"],r["initial"]])
    return report

if __name__=="__main__":
    p=argparse.ArgumentParser()
    p.add_argument("root",type=Path)
    p.add_argument("out",type=Path)
    a=p.parse_args()
    z=evaluate(a.root,a.out)
    for arm,v in z["summary"].items():
        print(arm,{k:v[k] for k in ("complete","reviewed","seconds","safe","timely","dispatched","verified","early","hints")})
    print("paired",z["complete"]["all"]["ids"])
