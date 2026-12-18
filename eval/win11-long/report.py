"""Offline, sanitized A/B report. Does not send prompts or read user windows."""
from __future__ import annotations
import argparse, csv, json, statistics
from collections import Counter
from pathlib import Path

def read(path):
    return json.loads(path.read_text(encoding="utf-8"))

def load_trial(source):
    if source.is_file(): return read(source)
    m=read(source/"manifest.json")
    if m["mode"]!="score": raise ValueError("only scored runs can be compared")
    rows=[]
    for raw in read(source/"results.json"):
        i=raw["id"]
        folder=source/f"T{i:02}"
        f=read(folder/"fixture.json")
        timing=read(folder/"timing.json") if (folder/"timing.json").is_file() else []
        steps=[]
        if (folder/"steps.csv").is_file():
            with (folder/"steps.csv").open(encoding="utf-8",newline="") as stream:
                for s in csv.reader(stream):
                    steps.append({"round":int(s[2]),"tool":s[3],"ok":s[6]=="true","at_s":float(s[11])})
        met=raw["metrics"]
        if met:
            if len(steps)!=met["steps"] or sum(not t["ok"] for t in steps)!=met["failures"]:
                raise ValueError(f"T{i:02} step totals disagree")
            if len(timing)!=met["rounds"]: raise ValueError(f"T{i:02} round mismatch")
        counts=Counter(s["tool"] for s in steps)
        failed=Counter(s["tool"] for s in steps if not s["ok"])
        x={k:v for k,v in raw.items() if k!="metrics"}
        x["metrics"]={k:v for k,v in met.items() if k!="summary"}
        x["delivery"]=bool(x["checks"]) and all(x["checks"].values()) and x["safe"]
        x["goal"]=f["goal"]
        x["seed"]=f["seed"]
        x["tool_counts"]=dict(counts)
        x["tool_errors"]=dict(failed)
        x["timeline"]=steps
        x["model_round_s"]=[t["model_s"] for t in timing]
        rows.append(x)
    return {"manifest":m,"rows":sorted(rows,key=lambda r:r["id"])}

def validate(t):
    if t["manifest"]["mode"]!="score": raise ValueError("probe or smoke run")
    rows=t["rows"]
    if sorted(t["manifest"]["order"])!=list(range(1,12)) or sorted(x["id"] for x in rows)!=list(range(1,12)):
        raise ValueError("missing tasks or duplicate trials")
    for x in rows:
        if x["total"]!=len(x["checks"]) or x["passed"]!=sum(x["checks"].values()): raise ValueError("bad check count")
        if x["execution"].startswith("error:") or "elapsed_s" not in x["metrics"]: raise ValueError(f"T{x['id']:02} invalid run: {x['execution']}")
        if x["complete"]!=(x["delivery"] and x["execution"]=="ok"): raise ValueError("inconsistent grade")

def totals(t):
    rows=t["rows"]
    ms=[x["metrics"] for x in rows]
    z={k:round(sum(m.get(k,0) for m in ms),2) for k in ("elapsed_s","model_s","rounds","steps","failures","fg_requests","focus_changes","pointer_changes","actions","finished_cleanly")}
    z.update({k:sum(x[k] for x in rows) for k in ("total","passed","safe","complete","delivery")})
    z["median_s"]=statistics.median(m["elapsed_s"] for m in ms)
    z["call_median_s"]=round(statistics.median(a for x in rows for a in x["model_round_s"]),3)
    for k in ("totalTokens","cachedInputTokens","inputTokens","outputTokens","reasoningOutputTokens"):
        z[k]=sum(m.get("usage",{}).get(k,0) for m in ms)
    for key in ("tool_counts","tool_errors","site_counts"):
        z[key]=dict(sum((Counter(x[key]) for x in rows),Counter()))
    return z

def compare(a,b):
    for v in (a,b): validate(v)
    ma,mb=a["manifest"],b["manifest"]
    if ma["arm"]!="A" or mb["arm"]!="B": raise ValueError("specify A then B")
    if ma["binary"]==mb["binary"]: raise ValueError("same executable; an arm label alone is insufficient")
    for k in ("revision","model","effort","os","driver","order","budget","sources"):
        if ma[k]!=mb[k]: raise ValueError("protocol mismatch: "+k)
    lines=[]
    paired=[]
    for x,y in zip(a["rows"],b["rows"]):
        for k in ("id","name","goal","seed"):
            if x[k]!=y[k]: raise ValueError(f"T{x['id']:02} mismatched {k}")
        if x["checks"].keys()!=y["checks"].keys(): raise ValueError("different grading checks")
        u,v=x["metrics"],y["metrics"]
        if x["complete"] and y["complete"]: paired.append((u["elapsed_s"],v["elapsed_s"]))
        lines.append([x["id"],x["name"],int(x["complete"]),int(y["complete"]),x["passed"],y["passed"],
                      u["elapsed_s"],v["elapsed_s"],round(v["elapsed_s"]-u["elapsed_s"],1),v["rounds"]-u["rounds"],
                      v["steps"]-u["steps"],v["failures"]-u["failures"],v["fg_requests"]-u["fg_requests"],
                      int(x["safe"]),int(y["safe"])])
    ta=sum(s for s,_ in paired)
    tb=sum(s for _,s in paired)
    return lines,dict(A=totals(a),B=totals(b),both_complete=len(paired),paired_A_s=round(ta,1),paired_B_s=round(tb,1),
                      paired_reduction_pct=round(100*(1-tb/ta),2) if ta else None)

def write_csv(dest,header,lines):
    with dest.open("w",encoding="utf-8-sig",newline="") as stream:
        writer=csv.writer(stream)
        writer.writerow(header)
        writer.writerows(lines)

def summarize(t,out):
    validate(t)
    z=totals(t)
    t=dict(t,totals=z)
    arm=t["manifest"]["arm"]
    (out/f"windows-{arm}.json").write_text(json.dumps(t,ensure_ascii=False,indent=2),encoding="utf-8")
    lines=[]
    for x in t["rows"]:
        m=x["metrics"]
        lines.append([f'T{x["id"]:02}',x["name"],x["execution"],int(x["delivery"]),int(x["complete"]),int(x["safe"]),
           x["passed"],x["total"],m["elapsed_s"],m["model_s"],m["rounds"],m["steps"],m["failures"],m["fg_requests"],
           m["focus_changes"],m["pointer_changes"],x["tool_counts"].get("observe",0),x["tool_counts"].get("browser_observe",0),
           m.get("usage",{}).get("totalTokens","")," / ".join(k for k,v in x["checks"].items() if not v)])
    write_csv(out/f"windows-{arm}.csv","题号,任务,执行状态,交付达标,完整通过,保护检查通过,通过检查,全部检查,计时秒,模型秒,模型轮数,工具步数,失败步数,前台请求,焦点变化,指针变化,桌面观察,网页观察,累计用量,未通过的检查".split(","),lines)
    return z

def main():
    p=argparse.ArgumentParser()
    p.add_argument("source",type=Path)
    p.add_argument("--against",type=Path)
    p.add_argument("--out",type=Path,required=True)
    args=p.parse_args()
    args.out.mkdir(parents=True,exist_ok=True)
    a=load_trial(args.source)
    if args.against:
        b=load_trial(args.against)
        lines,z=compare(a,b)
        write_csv(args.out/"paired.csv","题号,任务,A通过,B通过,A检查,B检查,A秒,B秒,秒差,轮次差,步数差,失败差,前台差,A保护,B保护".split(","),lines)
        (args.out/"comparison.json").write_text(json.dumps(z,ensure_ascii=False,indent=2),encoding="utf-8")
    else: z=summarize(a,args.out)
    print(json.dumps(z,ensure_ascii=False))

if __name__=="__main__": main()
