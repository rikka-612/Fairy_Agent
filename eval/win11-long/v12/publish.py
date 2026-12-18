"""Create a self-contained aggregate without UI contents or model text."""
from pathlib import Path
from collections import Counter
import json,csv,argparse
p=argparse.ArgumentParser()
p.add_argument("--study",type=Path,required=True)
p.add_argument("--race",type=Path,required=True)
p.add_argument("--out",type=Path,required=True)
p.add_argument("roots",nargs="+",type=Path)
args=p.parse_args()
def read(p):return json.loads(p.read_text(encoding="utf8"))
study=read(args.study)
last=study["reference"]
arms=study["arms"]
out=args.out
observer=read(out/"windows-b7-observer.json")["arms"]
race=read(args.race)["arms"]["B8"]
assert race["config"]["binary"]==arms["B8"]["config"]["binary"]
variants={"B7":observer["on"],"B7-off":observer["off"],"B8":arms["B8"],"B8R":race}
variants.update({k:v for k,v in arms.items() if int(k[1:])>=9})
db={}
for (tag,v),folder in zip(variants.items(),args.roots,strict=True):
    assert len(v["rows"])==11
    data={}
    counters=Counter()
    for index in range(1,12):
        i=str(index)
        item=v["rows"][i]
        assert item["safe"] and item["first_hash"]==arms["B7"]["rows"][i]["first_hash"]
        task=folder/f"T{index:02}"
        time=read(task/"timing.json")
        if item["valid"]:assert len(time)==item["rounds"]
        assert all(p["intact"] for p in read(task/"prefix.json"))
        d={k:item[k] for k in "name wall first_s complete passed total status unmet valid steps observer_turns on_time grace_s foreground safe fixture_s".split()}
        d["decisions"]=len(time)
        d["inference_s"]=round(sum(t["model_s"] for t in time),3)
        d["uncached"]=item["all_usage"]["miss"]
        d["scheduler"]=item.get("scheduler",{})
        for name in ("verified","attempted","editor_saved"):d[name]=item.get("native_ops",{}).get(name,0)
        if (task/"branches.json").exists():
            bb=read(task/"branches.json")
            n=Counter(predicts=0,unknown=0,alt=0,raced=0)
            for t in time:
                group=[b for b in bb if b["round"]==t["round"]]
                if not group:
                    assert t["round"]==1 and (task/"bootstrap.json").exists()
                    continue
                assert len({b["snapshot"] for b in group})==1
                winners=[b for b in group if b["won"]]
                if t["tools"]==["abandoned_turn"]:continue
                assert len(winners)==1 and t["tools"]==winners[0]["tools"]
                n["alt"]+=int(not winners[0]["primary"])
                n["raced"]+=int(len({b["lane"] for b in group})>1)
            for b in bb:
                if b["started"]:
                    n["predicts"]+=1
                    n["unknown"]+=int(not b["usage"].get("inputTokens"))
                    n["cached"]+=b["usage"].get("cachedInputTokens",0)
                    n["input"]+=b["usage"].get("inputTokens",0)
            d["branches"]=dict(n)
            counters.update(n)
        data[i]=d
    total={k:sum(r[k] for r in data.values()) for k in "passed total complete valid decisions on_time observer_turns verified attempted".split()}
    total["tried"]=total.pop("attempted")
    total["steps"]=sum(r["steps"] for r in data.values()) if total["valid"]==11 else "—"
    total["wall"]=round(sum(r["wall"] for r in data.values()),3) if total["valid"]==11 else None
    total["environment"]=read(folder/"suite.json")["wall_s"] if (folder/"suite.json").exists() else round(sum(r["fixture_s"] for r in data.values()),3)
    total["fixture_sum"]=round(sum(r["fixture_s"] for r in data.values()),3)
    for k in ("complete","passed","total","valid","on_time","observer_turns"):
        assert total[k]==v["all"][k],(tag,k)
    assert total["valid"]!=11 or total["wall"]==v["all"]["wall"]
    if counters:total["branches"]=dict(counters)
    db[tag]=dict(all=total,rows=data)
    print(tag,total["complete"],total["passed"],total["wall"],total["environment"],dict(counters))
stem="windows-terra-cluster"
html=Path(__file__).with_name("dashboard.html").read_text(encoding="utf8")
data=json.dumps(db,ensure_ascii=False,separators=(",",":")).replace("<","\\u003c")
(out/f"{stem}.html").write_text(html.replace("__DATA__",data).replace("__LAST__",last),encoding="utf8")
(out/f"{stem}.json").write_text(json.dumps(dict(arms=db,reference=last),ensure_ascii=False,indent=2),encoding="utf8")
with (out/f"{stem}.csv").open("w",encoding="utf-8-sig",newline="") as stream:
    w=csv.writer(stream)
    keys="name complete passed total status valid wall fixture_s inference_s decisions steps verified editor_saved observer_turns on_time foreground safe".split()
    w.writerow(["arm","task"]+keys+["raced","alternate_won","model_calls","unknown_usage","unmet"])
    for tag,v in db.items():
        for i,r in v["rows"].items():
            br=r.get("branches",{})
            w.writerow([tag,f"T{int(i):02}"]+[r[k] for k in keys]+[br.get(k,"") for k in ("raced","alt","predicts","unknown")]+["、".join(r["unmet"])])
