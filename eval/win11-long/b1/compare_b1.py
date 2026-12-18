"""Analyze the original A arm and the unmodified 11-task Windows B run.

Count cumulative usage once per observer thread. An interruption can duplicate
the preceding usage event, or return no event at all. Never estimate its tokens.
"""
import argparse
import hashlib
import json
import sys
from collections import Counter
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parent.parent))
from report import compare, load_trial, summarize, validate, write_csv

TOKEN_KEYS = ("inputTokens", "cachedInputTokens", "outputTokens", "totalTokens")
CONDITIONS = ("revision","model","effort","budget","os","driver","order","sources")

def dump(p, obj):
    p.write_text(json.dumps(obj, ensure_ascii=False, indent=2), encoding="utf-8")

def records(path):
    if not path.exists():
        return []
    return [json.loads(s) for s in path.read_text(encoding="utf-8").splitlines() if s.strip()]

def log_calls(folder):
    meta=records(folder/"observer.jsonl")
    metrics=[]
    for line in (folder/"console.log").read_text(encoding="utf-8",errors="replace").splitlines():
        if line.startswith("B1_METRIC "):
            metrics.append(json.loads(line.removeprefix("B1_METRIC ")))
    return metrics,meta

def usage_summary(rows):
    usage={k:sum((r or {}).get(k,0) for r in rows) for k in TOKEN_KEYS}
    n=usage["inputTokens"]
    usage["uncached"]=n-usage["cachedInputTokens"]
    if usage["uncached"]<0:
        raise ValueError("impossible cached token count")
    usage["cachePct"]=round(100*usage["cachedInputTokens"]/n,3) if n else None
    return usage

def observer_record(metrics,meta):
    if len({r["id"] for r in meta})!=len(meta) or len({r["round"] for r in metrics})!=len(metrics):
        raise ValueError("duplicate observer id")
    routes={(r["model"],r["effort"]) for r in meta}
    if routes and routes!={("gpt-6-luna","low")}:
        raise ValueError("observer route changed")
    by_id={r["id"]:r for r in meta}
    latest={}
    ledger=[]
    for m in metrics:
        entry=by_id.get(m["round"],{})
        cum=entry.get("cumulative",{})
        previous=latest.get("totalTokens",0)
        advanced=cum.get("totalTokens",0)>previous
        if advanced:
            latest=cum
        accepted=m["status"] in ("clear","blocked","limited","unknown")
        if accepted and (entry.get("end")!="completed" or entry.get("cancelled")):
            raise ValueError("invalid observer timeline")
        ledger.append({**m,"end":entry.get("end","missing"),"seconds":entry.get("seconds"),
                "cancelled":entry.get("cancelled",False),"usageAdvanced":advanced})
    if set(by_id)-{r["round"] for r in metrics}:
        raise ValueError("unmatched observer result")
    group=Counter(m["status"] for m in metrics)
    return {"parallel":len(metrics),"returned":sum(group[s] for s in ("clear","limited","blocked","unknown")),
            "decisive":sum(group[s] for s in ("clear","limited","blocked")),
            "reconsidered":sum(int(r["reconsider"]) for r in metrics),
            "extraMs":sum(r["extra_ms"] for r in metrics),
            "overlapMs":sum(r["overlap_ms"] for r in metrics),
            "savedBytes":sum(r["saved_bytes"] for r in metrics),
            "usageUpdates":sum(int(r["usageAdvanced"]) for r in ledger),
            "status":dict(group),"end":dict(Counter(r["end"] for r in ledger)),
            "usage":usage_summary([latest]),"timeline":ledger}

def aggregate(rows):
    group=[r["observer"] for r in rows]
    result={k:sum(v[k] for v in group) for k in
            ("parallel","returned","decisive","reconsidered","extraMs","overlapMs","savedBytes","usageUpdates")}
    first=[v["timeline"][0] for v in group if v["timeline"]]
    hits=sum(r["status"] in ("clear","limited","blocked","unknown") for r in first)
    result["first"]={"parallel":len(first),"returned":hits}
    result["later"]={"parallel":result["parallel"]-len(first),"returned":result["returned"]-hits}
    for key in ("status","end"):
        result[key]=dict(sum((Counter(v[key]) for v in group),Counter()))
    result["usage"]=usage_summary([r["usage"] for r in group])
    return result

def metrics(rows):
    active=[r for r in rows if "elapsed_s" in r["metrics"]]
    values=[r["metrics"] for r in active]
    d={k:round(sum(m[k] for m in values),2) for k in
       ("elapsed_s","model_s","rounds","steps","failures","fg_requests","focus_changes","pointer_changes")}
    d.update(tasks=len(rows),timed=len(active),complete=sum(x["complete"] for x in rows),
             safe=sum(x["safe"] for x in rows),checks=sum(x["passed"] for x in rows))
    d["planner"]=usage_summary([v.get("usage",{}) for v in values])
    d["totalUsage"]=d["planner"]
    if rows and "observer" in rows[0]:
        d["observer"]=aggregate(rows)
        d["totalUsage"]=usage_summary([d["planner"],d["observer"]["usage"]])
    return d

def matched(a,b):
    ma,mb=a["manifest"],b["manifest"]
    if ma["arm"]!="A" or mb["arm"]!="B" or ma["binary"]==mb["binary"] or mb["mode"]!="score":
        raise ValueError("expected distinct measured arms")
    for k in CONDITIONS:
        if ma[k]!=mb[k]:
            raise ValueError("protocol changed: "+k)
    idx={x["id"]:x for x in a["rows"]}
    if len({x["id"] for x in b["rows"]})!=len(b["rows"]):
        raise ValueError("duplicate trial")
    for y in b["rows"]:
        x=idx[y["id"]]
        if y["total"]!=len(y["checks"]) or y["passed"]!=sum(y["checks"].values()):
            raise ValueError("invalid grade count")
        if y["complete"]!=(y["delivery"] and y["execution"]=="ok"):
            raise ValueError("invalid verdict")
        if any(x[k]!=y[k] for k in ("name","seed","goal")) or x["checks"].keys()!=y["checks"].keys():
            raise ValueError("input or checks changed")
        yield x,y

def evaluate(a_path,folder,output,partial=False):
    a=load_trial(a_path)
    b=load_trial(folder)
    validate(a)
    for x in b["rows"]:
        x["observer"]=observer_record(*log_calls(folder/f"T{x['id']:02}"))
    pairs=list(matched(a,b))
    if not partial and len(pairs)!=11:
        raise ValueError("all 11 tasks are required")
    if not partial and not any(y["observer"]["usageUpdates"] for _,y in pairs):
        raise ValueError("no recorded observer usage")
    usable=[(x,y) for x,y in pairs if "elapsed_s" in y["metrics"] and not y["execution"].startswith("error:")]
    ok=[(x,y) for x,y in usable if x["complete"] and y["complete"]]
    data={"protocol":b["manifest"]["revision"],"planner":[b["manifest"]["model"],b["manifest"]["effort"]],
          "observer":["gpt-6-luna","low"],"partial":len(pairs)!=11 or len(usable)!=len(pairs),
          "timing_exclusions":[y["id"] for x,y in pairs if (x,y) not in usable],
          "both_pass":[x["id"] for x,y in ok],
          "gained":[x["id"] for x,y in pairs if not x["complete"] and y["complete"]],
          "lost":[x["id"] for x,y in pairs if x["complete"] and not y["complete"]],
          "all":{"A":metrics([x for x,y in pairs]),"B":metrics([y for x,y in pairs])},
          "timed":{"A":metrics([x for x,y in usable]),"B":metrics([y for x,y in usable])},
          "paired":{"A":metrics([x for x,y in ok]),"B":metrics([y for x,y in ok])}}
    if not partial:
        output.mkdir(exist_ok=True,parents=True)
        b["observer"]=aggregate(b["rows"])
        b["observer"]["model"]="gpt-6-luna"
        b["observer"]["effort"]="low"
        b["observer"]["adapter_sha256"]=hashlib.sha256(Path(__file__).with_name("observer.py").read_bytes()).hexdigest()
        b["notes"]="Planner usage and observer usage are separate. Interruptions may lack final usage. Elapsed time covers the Rust task loop. B1 metrics count dispatch decisions, not independent task verification."
        if not data["partial"]:
            _,v=compare(a,b)
            if v["both_complete"]!=len(ok):raise ValueError("paired totals failed")
            summarize(b,output)
        else:
            dump(output/"windows-B-incomplete.json",b)
        dump(output/"comparison.json",data)
        lines=[]
        for x,y in pairs:
            u,v=x["metrics"],y["metrics"]
            side=y["observer"]
            tokens=usage_summary([v.get("usage",{})])
            lines.append([f'T{x["id"]:02}',x["name"],x["passed"],y["passed"],y["total"],x["complete"],y["complete"],
                u["elapsed_s"],v.get("elapsed_s"),round(v["elapsed_s"]-u["elapsed_s"],1) if "elapsed_s" in v else None,
                u["rounds"],v.get("rounds"),u["failures"],v.get("failures"),u["fg_requests"],v.get("fg_requests"),
                side["parallel"],side["returned"],side["status"].get("timeout",0),side["reconsidered"],side["extraMs"],
                usage_summary([u["usage"]])["cachePct"],tokens["cachePct"],side["usage"]["cachePct"],
                usage_summary([u["usage"]])["uncached"],tokens["uncached"] if v.get("usage") else None,
                side["usage"]["uncached"] if side["usageUpdates"] else None,
                y["execution"].split(":")[0],y["safe"]])
        write_csv(output/"windows-A-B1.csv",
            "编号,任务,A检查通过,B检查通过,检查项,A完成,B完成,A秒,B秒,耗时差秒,A轮次,B轮次,A失败步,B失败步,A前台请求,B前台请求,并行轮,按时判断,超时,重规划,额外等待毫秒,A主模型缓存输入率%,B主模型缓存输入率%,B观察缓存输入率%,A未缓存输入,B主模型未缓存输入,B观察已上报未缓存输入,B执行状态,B保护检查".split(","),lines)
    return data

if __name__=="__main__":
    p=argparse.ArgumentParser()
    p.add_argument("baseline",type=Path)
    p.add_argument("trial",type=Path)
    p.add_argument("--out",type=Path,required=True)
    p.add_argument("--partial",action="store_true")
    a=p.parse_args()
    r=evaluate(a.baseline,a.trial,a.out,a.partial)
    for k in ("all","paired"):
        print(k,[(name,row["complete"],row["elapsed_s"],row["totalUsage"]["uncached"]) for name,row in r[k].items()])
    print("observer",r["all"]["B"]["observer"])
    print("gains",r["gained"],"losses",r["lost"],"invalid",r["timing_exclusions"])
