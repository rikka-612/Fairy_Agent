"""Check protocol parity and export only measurements. This never replays any tools."""
from pathlib import Path
from collections import Counter
import argparse, csv, hashlib, json, sys

HERE=Path(__file__).resolve().parent
BASE=HERE.parent
sys.path.insert(0,str(BASE))
from report import read, load_trial
from v2.analyze import observer, total, usage, changed_source_cells

def lines(p):
    if not p.is_file():return []
    return [json.loads(s) for s in p.read_text(encoding="utf-8").splitlines() if s]

def count(events,key):
    return dict(Counter(e[key] for e in events))

def once(folder,arm,r):
    i=r["id"]
    case=folder/f"T{i:02}"
    m=r["metrics"]
    error=r["execution"].startswith("error:") or "elapsed_s" not in m
    assert r["complete"]==(r["execution"]=="ok" and r["delivery"])
    assert r["passed"]==sum(r["checks"].values()) and r["total"]==len(r["checks"])
    prefix=read(case/"prefix.json") if (case/"prefix.json").is_file() else []
    initial=prefix[0]["initial"] if prefix else None
    assert all(p["intact"] and p["initial"]==initial for p in prefix)
    if not error:assert len(prefix)==m["rounds"] and initial
    steps=read(case/"timing.json") if (case/"timing.json").exists() else []
    lead=steps[0]["model_s"] if steps else None
    raw=(case/"console.log").read_text(encoding="utf-8",errors="replace") if (case/"console.log").exists() else ""
    if not error:assert "AHEAD_MODE "+str(arm=="B").lower() in raw
    tickets=[json.loads(line[9:]) for line in raw.splitlines() if line.startswith("PREFETCH ")]
    assert len({t["id"] for t in tickets})==len(tickets)<=12
    jobs=lines(case/"draft.jsonl")
    assert len({j["round"] for j in jobs})==len(jobs)
    if arm=="A":assert not jobs and not tickets
    assert all((j["model"],j["effort"])==("gpt-6.1-terra","medium") for j in jobs)
    last=max((j.get("cumulative") or {} for j in jobs),key=lambda u:u.get("totalTokens",0),default={})
    draft=usage(last)
    side=observer(case,"B2",error)
    allowed=[v for v in side["trace"] if v.get("lookahead")]
    if not error:assert len(allowed)==sum(t["end"]=="accepted" for t in tickets)
    assert all(t["status"]=="partial" and t["confidence"]>=85 and not t["early"] for t in allowed)
    promotions=[]
    for t in allowed:
        n=t["round"]
        executed=[s for s in r["timeline"] if s["round"]==n]
        prediction=[j for j in jobs if j["round"]==n-1]
        if not error:
            assert (case/f"stop-{n}").is_file() and len(executed)==len(prediction)==1
            assert prediction[0]["status"]=="returned"
            assert executed[0]["tool"] in ("read_text","observe","browser_observe","browser_read_text","verify_state","ax_set_value","browser_set_value")
        if executed:
            promotions.append(dict(round=n,tool=executed[0]["tool"],ok=executed[0]["ok"],
                observer_ms=t["side_ms"],decision_ms=t["wall_ms"]))
    primary=usage(m.get("usage",steps[-1]["usage"] if steps else {}))
    result=dict(id=i,name=r["name"],complete=r["complete"],passed=r["passed"],total=r["total"],
        safe=r["safe"],unmet=[k for k,v in r["checks"].items() if not v],
        status=r["execution"].split(":")[0],valid=not error,
        wall=m.get("elapsed_s"),model=m.get("model_s"),first_s=lead,
        rounds=m.get("rounds"),steps=m.get("steps"),failures=m.get("failures"),
        foreground=m.get("fg_requests"),first_hash=initial,
        primary=primary,side=side["usage"],draft=draft,all_usage=total([primary,side["usage"],draft]),
        launches=len(tickets),accepted=len(allowed),ends=count(tickets,"end"),
        jobs=len(jobs),job_status=count(jobs,"status"),
        without_usage=sum(not j.get("usage") and j["status"]!="skipped" for j in jobs),
        observer_turns=side["dispatched"],on_time=side["timely"],
        corrections=side["hints"],early=side["early"],verdicts=count(side["trace"],"status"),
        accepted_ok=sum(x["ok"] for x in promotions),promotions=promotions,
        changed_source_cells=changed_source_cells(case))
    return result

def summary(rows):
    good=[r for r in rows if r["valid"]]
    z={k:sum(x[k] for x in rows) for k in ("passed","total","safe","complete","launches","accepted","accepted_ok","observer_turns","on_time","corrections","early","jobs","without_usage")}
    z.update({k:round(sum(x[k] for x in good),3) for k in ("wall","model","first_s","steps","rounds","failures","foreground")})
    z.update({k:total([x[k] for x in rows]) for k in ("primary","side","draft","all_usage")})
    z.update({k:dict(sum((Counter(x[k]) for x in rows),Counter())) for k in ("ends","job_status","verdicts")})
    z.update(valid=len(good),attempts=len(rows),after_first=round(z["wall"]-z["first_s"],3),
             other_s=round(z["wall"]-z["model"],3),discarded=z["launches"]-z["accepted"])
    return z

def audit(root,partial=False):
    plan=read(root/"order.json")
    assert len(plan)==11 and sorted(g["id"] for g in plan)==list(range(1,12))
    assert all(g["arms"]==list("AB" if n%2==0 else "BA") for n,g in enumerate(plan))
    sides={}
    for arm in "AB":
        d=root/arm
        tr=load_trial(d)
        v=read(d/"variant.json")
        m=tr["manifest"]
        assert m["arm"]==arm and m["order"]==[x["id"] for x in plan]
        assert v["ahead"]==(arm=="B") and v["observer"]=="B2"
        assert (m["model"],m["effort"])==("gpt-6.1-terra","medium")
        for name,h in {**m["sources"],**v["sources"]}.items():assert hashlib.sha256((BASE/name).read_bytes()).hexdigest()==h
        ids=[x["id"] for x in read(d/"results.json")]
        assert ids==m["order"][:len(ids)]
        if not partial:assert len(ids)==11
        sides[arm]=dict(config={**m,"observer":v["observer"],"ahead":v["ahead"],"adapters":v["sources"]},rows={r["id"]:once(d,arm,r) for r in tr["rows"]})
    a,b=sides.values()
    assert all(a["config"][k]==b["config"][k] for k in a["config"] if k not in ("arm","ahead"))
    pairs=sorted(set(a["rows"]) & set(b["rows"]))
    for i in pairs:
        x,y=a["rows"][i],b["rows"][i]
        assert x["name"]==y["name"]
        if x["valid"] and y["valid"]: assert x["first_hash"]==y["first_hash"]
        if x["first_hash"] and y["first_hash"]: assert x["first_hash"]==y["first_hash"]
        for name in ("seed","goal"):
            assert read(root/"A"/f"T{i:02}"/"fixture.json")[name]==read(root/"B"/f"T{i:02}"/"fixture.json")[name]
    comparable=[i for i in pairs if a["rows"][i]["valid"] and b["rows"][i]["valid"]]
    common=[i for i in comparable if a["rows"][i]["complete"] and b["rows"][i]["complete"]]
    for side in sides.values():
        rows=side["rows"]
        side["all"]=summary(list(rows.values()))
        side["timed_pairs"]=summary([rows[i] for i in comparable])
        side["both_pass"]=summary([rows[i] for i in common])
    return dict(order=plan,pairs=pairs,comparable=comparable,both_pass=common,arms=sides)

def publish(data,out):
    assert len(data["pairs"])==11
    out.mkdir(exist_ok=True,parents=True)
    (out/"lookahead-windows.json").write_text(json.dumps(data,ensure_ascii=False,indent=2),encoding="utf-8")
    with (out/"lookahead-windows.csv").open("w",newline="",encoding="utf-8-sig") as fp:
        writer=csv.writer(fp)
        writer.writerow("任务,名称,组,结果,检查通过,检查总数,保护检查,执行秒,主模型秒,首轮秒,模型轮数,操作步数,失败步数,发起提前规划,采用,采用且工具成功,放弃,未单独报告用量,主路未缓存输入,观察未缓存输入,预规划未缓存输入,合计未缓存输入,未通过检查".split(","))
        for i in data["pairs"]:
            for arm,trial in data["arms"].items():
                r=trial["rows"][i]
                writer.writerow([f"T{i:02}",r["name"],arm,"通过" if r["complete"] else "未通过" if r["valid"] else "计时无效",
                    r["passed"],r["total"],int(r["safe"]),r["wall"],r["model"],r["first_s"],r["rounds"],r["steps"],r["failures"],
                    r["launches"],r["accepted"],r["accepted_ok"],r["launches"]-r["accepted"],r["without_usage"],
                    *(r[k]["miss"] for k in ("primary","side","draft","all_usage"))," / ".join(r["unmet"])])

if __name__=="__main__":
    ap=argparse.ArgumentParser()
    ap.add_argument("root",type=Path)
    ap.add_argument("--out",type=Path)
    args=ap.parse_args()
    data=audit(args.root,partial=args.out is None)
    for arm,s in data["arms"].items():
        print(arm,s["all"])
        print("Joint pass",data["both_pass"],s["both_pass"]["wall"])
    if args.out:publish(data,args.out)
