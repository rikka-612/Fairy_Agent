"""Regenerate an auditable timeline without sending screens, model prompts or account information."""
import argparse
import csv
import json
import math
import statistics
from pathlib import Path


def pct(n, m):
    return round(100*n/m,1) if m else None


def stats(values):
    values=sorted(x for x in values if x is not None)
    if not values:return {"n":0}
    return dict(n=len(values),median=round(statistics.median(values),3),
                p90=round(values[math.ceil(len(values)*.9)-1],3),max=round(values[-1],3))


def tokens(rows):
    inp=sum((u.get("inputTokens") or 0) for u in rows)
    cached=sum((u.get("cachedInputTokens") or 0) for u in rows)
    return dict(measured=sum(int(bool(u.get("inputTokens"))) for u in rows),input=inp,cached=cached,
                pct=pct(cached,inp),output=sum(u.get("outputTokens",0) for u in rows))


def read(folder):
    records=[]
    for line in (folder/"events.jsonl").read_text(encoding="utf8").splitlines():
        try:records.append(json.loads(line))
        except ValueError:pass
    return records


def audit(folder):
    rows=read(folder)
    def group(name):return [r for r in rows if r["tag"]==name]
    def keyed(name,k):return {r[k]:r for r in group(name)}
    texts=keyed("say","seq")
    requests=keyed("routing","seq")
    decisions=keyed("decision","seq")
    grouped={n:last for last,r in requests.items() for n in r.get("batch",[last])}
    calls=group("dispatch")
    receipts=group("receipt")
    results=keyed("complete","key")
    started=keyed("start","key")
    final=group("last")
    ready=group("ready")
    t0=next((i for i,r in enumerate(rows) if r["tag"]=="ready"),0)
    final_t=rows[-1]["t"]
    state=None
    cut=0
    idle=[]
    snapshots=[]
    responses={}
    runs=[]
    inputs=[]
    awaiting=None
    latest=0
    assignments={}
    timeline=[]
    for row in rows[t0:]:
        k,t=row["tag"],row["t"]
        if k=="decision":
            latest=awaiting=row["seq"]
        elif k=="view":
            v=row["data"]
            if v["activity"]!=state:
                if state=="waiting":idle.append(round(t-cut,3))
                state,cut=v["activity"],t
            if awaiting and row["source"]=="decision_id":
                responses[awaiting]=dict(current=v["current"],order=v["order"],phase=next(
                    (j["phase"] for j in v["tasks"] if j["id"]==v["current"]),None),
                    stopped=row["stopped"],question=v["question"],pending=v["pending"])
                awaiting=None
        elif k=="start":assignments[row["key"]]=latest
        elif k=="checkpoint":snapshots.append(row)
        if k in ("say","superseded","discarded","decision","blocked","dispatch","receipt","start","complete","manual","skip","checkpoint","close","fatal","approval"):
            event={a:b for a,b in row.items() if a not in ("state","frame","usage","calls")}
            if k=="decision":event["calls"]=row["calls"]
            timeline.append(event)
    if state=="waiting":idle.append(round(final_t-cut,3))
    for n,e in texts.items():
        t=e["t"]
        last=grouped.get(n,n)
        d=decisions.get(last,{})
        p=d.get("plan") or {}
        req=requests.get(last,{})
        r=req.get("request",{}).get("input",{})
        r=r.get("context",r)
        inputs.append(dict(seq=n,batch_end=last,t=t,text=e["text"],trigger=e["trigger"],queued=e["queued"],
                    running=e["running"],current=r.get("current"),foreground=r.get("foreground"),
                    view_available=r.get("view_available",False),browsers=r.get("browsers"),
                    queue_s=round(req["t"]-t,3) if req else None,
                    director_s=d.get("latency"),wall_s=round(d["t"]-t,3) if d else None,
                    ttft_s=round(d["calls"][0]["elapsed_ms"]["first_text"]/1000,3) if d.get("calls") else None,
                    error=d.get("error"),plan=p,after=responses.get(last,{}),
                    usage=tokens([m["usage"] for m in d.get("calls",[])] if n==last else [])))
    proposals=group("proposed")
    for key,e in started.items():
        n=assignments.get(key,0)
        src=texts.get(n)
        t=src["t"] if src else e["t"]
        end=results.get(key,{})
        c=[v for v in calls if v["key"]==key]
        out=[v for v in receipts if v["key"]==key]
        writes=[v for v in c if v["mutating"]]
        first_write=writes[0] if writes else None
        # Match tool receipts in order. Missing acknowledgements stay missing.
        dwell=[]
        last_confirmed=None
        pos=0
        for event in c:
            if pos>=len(out) or out[pos]["name"]!=event["tool"] or out[pos]["t"]<event["t"]:
                continue
            reply=out[pos]
            pos+=1
            if writes and event is writes[-1] and reply["ok"]:
                last_confirmed=reply["t"]
            dwell.append(dict(name=event["tool"],ok=reply["ok"],seconds=round(reply["t"]-event["t"],3)))
        accepted=end.get("status")=="ok" and not end.get("stale",False)
        post_write=round(end["t"]-last_confirmed,3) if accepted and last_confirmed is not None else None
        closes=[x for x in proposals if x.get("key")==key and "finish" in x.get("tools",[])]
        reads=[j for j in dwell if j["name"]=="observe"]
        linked=src and not any(t < user["t"] < end.get("t",float("inf")) for user in texts.values())
        blocked=[x["tool"] for x in group("blocked") if x["key"]==key]
        runs.append(dict(key=key,run=e["run"],decision_before_start=n,task=e["task"],app=e["app"],goal=e["goal"],
                    began=e["t"],ended=end.get("t"),status=end.get("status","active"),stale=end.get("stale",False),
                    summary=end.get("summary",""),usage=end.get("usage",{}),
                    post_write_s=post_write,finish_proposals=len(closes) if proposals else None,
                    finish_after_write=sum(x["t"]>=last_confirmed for x in closes) if proposals and post_write is not None else None,
                    tool_durations=dwell,observe_s=[v["seconds"] for v in reads],
                    repeat_observe_s=round(sum(v["seconds"] for v in reads[1:]),3),
                    total_after_input_s=round(end["t"]-t,3) if linked and end.get("t") and end.get("status")=="ok" else None,
                    first_tool_after_start_s=round(c[0]["t"]-e["t"],3) if c else None,
                    first_action_after_start_s=round(first_write["t"]-e["t"],3) if first_write else None,
                    first_action_after_input_s=round(first_write["t"]-t,3) if first_write and n==first_write["index"] else None,
                    first_action=first_write and first_write["tool"],tools=[s["tool"] for s in c],
                    blocked=blocked,reported_effects=[(s["name"],s["ok"]) for s in out]))
    completed=[j for j in inputs if j["wall_s"] is not None and not j["error"]]
    # Speech-to-decision time is per utterance. Model metrics are per request.
    batches=[j for j in completed if j["seq"]==j["batch_end"]]
    def segment(items):
        return dict(n=len(items),queue=stats([e["queue_s"] for e in items]),
            director=stats([e["director_s"] for e in items]),wall=stats([e["wall_s"] for e in items]),
            input_tokens=stats([e["usage"]["input"] for e in items]))
    end_state=final[-1]["state"] if final else {}
    sessions=sorted({r["data"]["session"] for r in group("view")})
    visible=[r for r in receipts if "front" in r]
    handoffs=[x for x in rows if x["tag"] in ("manual","skip")]
    pauses=[d for d in decisions.values() if (d.get("plan") or {}).get("order")==[]]
    issues=[r for r in rows if r['tag'] in ("setup_error","cleanup_error","fatal")]
    nonread=[x for x in calls if x["mutating"]]
    summary=dict(name=folder.name,seconds=final_t,session_ids=sessions,
        last_activity=end_state.get("activity"),closed=bool(group("close")),
        messages=len(texts),decisions=len(decisions),resolved_inputs=sum(e["wall_s"] is not None for e in inputs),
        in_flight_inputs=sum(bool(t["running"]) for t in texts.values()),
        queued_inputs=sum(bool(t["queued"]) for t in texts.values()),
        max_pending=max([i["data"]["pending"] for i in group("view")]+[0]),
        timeouts=sum("timed out" in d.get("error","").lower() for d in decisions.values()),
        model_errors=sum(bool(d.get("error")) for d in decisions.values()),
        ask=sum(bool(t["plan"].get("ask")) for t in inputs if t["seq"]==t["batch_end"]),
        question_after_decision=sum(bool(r.get("question")) for r in responses.values()),
        tasks=len(end_state.get("tasks",[])),executions=len(runs),
        completed=sum(x["status"]=="ok" and not x["stale"] for x in runs),
        interrupted=sum(x["stale"] for x in runs),failed=sum(x["status"]=="failed" and not x["stale"] for x in runs),
        blocked_groups=len(group("blocked")),pause_orders=len(pauses),manual=handoffs,
        idle_seconds=round(sum(idle),2),longest_idle_s=max(idle+[0]),
        tool_dispatches=len(calls),non_read_dispatches=len(nonread),while_pending=sum(bool(x["pending"]) for x in calls),
        foreground_samples=len(visible),foreground_missed=sum(not x["front"] for x in visible),
        foreground_raises=sum(max([x["raises"] for x in visible if x["key"]==k]+[0]) for k in started),
        first_action_s=stats([s["first_action_after_input_s"] for s in runs]),
        after_start_first_action_s=stats([s["first_action_after_start_s"] for s in runs]),
        observe_s=stats([t for r in runs for t in r["observe_s"]]),
        repeat_observe_s=stats([r["repeat_observe_s"] for r in runs if len(r["observe_s"])>1]),
        total_after_input_s=stats([r["total_after_input_s"] for r in runs]),
        post_write_s=stats([r["post_write_s"] for r in runs]),
        finish_proposals=stats([r["finish_proposals"] for r in runs if r["status"]=="ok" and not r["stale"]]),
        director_output_tokens=stats([r["usage"]["output"] for r in batches]),
        director=segment(batches),all_wall_s=stats([e["wall_s"] for e in inputs]),
        first_10=segment(batches[:10]),last_10=segment(batches[-10:]),
        ttft_s=stats([e['ttft_s'] for e in batches]),
        routing_requests=len(group("routing")),superseded=len(group("superseded")),
        discarded=len(group("discarded")),
        discarded_tokens=tokens([m["usage"] for d in group("discarded") for m in d["calls"]]),
        director_tokens=tokens([m["usage"] for d in decisions.values() for m in d["calls"]]),
        planner_tokens=tokens([e.get("usage",{}) for e in results.values()]),
        issues=issues,sha=ready[0]["sha"] if ready and ready[0].get("sha") else group("prepared")[0]["sha"])
    return dict(summary=summary,inputs=inputs,runs=runs,timeline=timeline,snapshots=snapshots,end=end_state)


def export(folder,out):
    out.mkdir(parents=True,exist_ok=True)
    package=audit(folder)
    if (folder/"artifacts.json").is_file():
        from live_checks import inspect
        package["checks"]=inspect(folder,package)
        package["summary"]["artifact_checks"]={k:sum(c["state"]==k for c in package["checks"])
                                                     for k in ("pass","fail","unavailable")}
    (out/(folder.name+".json")).write_text(json.dumps(package,ensure_ascii=False,indent=2),encoding="utf8")
    with (out/(folder.name+"-inputs.csv")).open("w",encoding="utf-8-sig",newline="") as f:
        rows=csv.writer(f)
        rows.writerow(["序号","相对时间（秒）","用户输入","此前未处理条数","队列等待（秒）","Director 用时（秒）",
                       "收到处理结果（秒）","输入令牌","命中令牌","当前任务","调整后顺序","变更的目标","Director 答复","本句追问",
                       "决定后保留的追问","处理错误","首字时间（秒）","已计量的模型调用数","批次末句序号"])
        for a in package["inputs"]:
            p=a["plan"]
            rows.writerow([a["seq"],a["t"],a["text"],a["queued"],a["queue_s"],a["director_s"],a["wall_s"],
                           a["usage"]["input"],a["usage"]["cached"],a["current"]," → ".join(a["after"].get("order",[])),
                           " / ".join((v.get("app") or "沿用应用")+" · "+v["objective"] for v in p.get("tasks",[])),
                           p.get("reply"), p.get("ask"), a["after"].get("question"), a["error"],
                           a["ttft_s"], a["usage"]["measured"],a["batch_end"]])
    print(json.dumps(package["summary"],ensure_ascii=False))
    return package


if __name__=="__main__":
    ap=argparse.ArgumentParser()
    ap.add_argument("out",type=Path)
    ap.add_argument("rounds",type=Path,nargs="+")
    args=ap.parse_args()
    for folder in args.rounds:
        export(folder,args.out)
