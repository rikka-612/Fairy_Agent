"""Aggregate without retaining model proposals, UI text, file contents or credentials."""
import sys, csv, json, statistics as st, collections as co, argparse
from pathlib import Path
cli=argparse.ArgumentParser(description="Audit five Windows trials and build the local comparison")
cli.add_argument("--out",type=Path,default=Path("outputs"))
cli.add_argument("--race-study",type=Path,default=Path("work/race/ledger/windows-b2-to-b8.json"))
cli.add_argument("--show",choices=["B8R","B9"],default="B9")
cli.add_argument("runs",nargs=5,help="B7, B7-off, B8, B8R, B9 in that order")
args=cli.parse_args()
out=args.out
def j(p):
    return json.loads(p.read_text(encoding="utf8"))
ab=j(out/"windows-b2-to-b9.json")["arms"]
off=j(out/"windows-b7-observer.json")["arms"]
race=j(args.race_study)["arms"]["B8"]
assert race["config"]["experiment"]=="B8R" and race["config"]["binary"]==ab["B8"]["config"]["binary"]
assert all(race["config"][k]==ab["B8"]["config"][k] for k in ("sources","model","effort","ahead","driver","order","budget"))
variants={"B7":off["on"],"B7-off":off["off"],"B8":ab["B8"],"B8R":race,"B9":ab["B9"]}
def trial(tag,arm,root):
    m=arm["all"]
    raw=arm["rows"]
    rows={}
    delays=[]
    assert m["valid"]==m["safe"]==len(raw)==11
    nt=co.Counter()
    for i in map(str,range(1,12)):
        case=root/f"T{int(i):02}"
        row=raw[i]
        assert row["first_hash"]==ab["B7"]["rows"][i]["first_hash"]
        timing=j(case/"timing.json")
        assert len(timing)==row["rounds"] and len(j(case/"prefix.json"))==len(timing)
        assert all(q["intact"] for q in j(case/"prefix.json"))
        delays.extend([t["model_s"] for t in timing])
        op=row["native_ops"]
        d={k:row[k] for k in "name wall first_s rounds steps complete passed total status unmet observer_turns on_time grace_s foreground safe valid".split()}
        d.update(after_first_s=round(row["wall"]-row["first_s"],3),fixture_s=row["fixture_s"],
            tried=op["attempted"],verified=op["verified"],ready=op["ready"],editor_saved=op.get("editor_saved",0),
            tokens=row["all_usage"],miss=row["all_usage"]["miss"],post_failure_rounds=row["after_finish_rounds"])
        if tag in ("B8R","B9"):
            branches=j(case/"branches.json")
            count=co.Counter()
            for t in timing:
                turns=[z for z in branches if z["round"]==t["round"]]
                winner=[z for z in turns if z["won"]]
                assert len({z["snapshot"] for z in turns})==1
                if t["round"]==1:
                    assert len(turns)==3 and len({z["request"] for z in turns})==1
                elif tag=="B9":
                    assert len(turns)==1 and turns[0]["primary"]
                if not winner:
                    assert t["tools"]==["abandoned_turn"]
                    continue
                assert len(winner)==1 and t["tools"]==winner[0]["tools"]
                w=winner[0]
                if not w["primary"]:
                    assert w["eligible"]
                    if t["round"]!=1:
                        assert sum(z.get("proposal")==w["proposal"] for z in turns)>=2
                count["raced"]+=int(len(turns)>1)
                count["alternate_won"]+=int(not w["primary"])
                count["opening_alternate_won"]+=int(not w["primary"] and t["round"]==1)
                count["mutating_alternate_won"]+=int(not w["primary"] and t["round"]!=1)
                count["leader_always"]+=int(w["primary"] and len(turns)==1)
                count["extra_predictions"]+=sum(int(z["started"]) for z in turns)-1
            for z in branches:
                if z["started"]:
                    count["predicts"]+=1
                    count["interrupts"]+=int(z.get("interrupt",False))
                    count["unknown_usage"]+=int(not z["usage"].get("inputTokens"))
                    for k in ("inputTokens","cachedInputTokens","outputTokens"):
                        count[k]+=z["usage"].get(k,0)
            nt.update(count)
            d["branches"]=dict(count)
        rows[i]=d
    def total(k):return sum(r[k] for r in rows.values())
    data={k:m[k] for k in "complete passed total safe valid rounds steps wall first_s after_first_s on_time observer_turns grace_s conflicts undo replans defers failures verdicts primary side all_usage observer_missing_usage".split()}
    data.update(median_round_s=round(st.median(delays),3),fixture_s=round(total("fixture_s"),3),
        verified=total("verified"),tried=total("tried"),ready=total("ready"))
    if nt:
        data["branches"]=dict(nt)
        data["setup"]=j(root/"suite.json")
        # Drained losers can publish usage after the executor took its last timing sample.
        data["all_recorded_misses"]=nt["inputTokens"]-nt["cachedInputTokens"]+data["side"]["miss"]
        assert data["all_recorded_misses"]>=data["all_usage"]["miss"]
    return dict(all=data,rows=rows)
def group(a,b,indices):
    def sums(arm):return {k:round(sum(arm["rows"][i][k] for i in indices),3) for k in ["wall","first_s","after_first_s","rounds","steps","passed","complete"]}
    base,new=map(sums,[a,b])
    return dict(ids=indices,base=base,trial=new)
arms={tag:trial(tag,arm,Path(p)) for (tag,arm),p in zip(variants.items(),args.runs,strict=True)}
pairs={}
for tag in ("B7","B7-off","B8","B8R"):
    b=arms["B9"]
    a=arms[tag]
    pairs[tag]={name:group(a,b,[i for i in b["rows"] if fn(a["rows"][i],b["rows"][i])]) for name,fn in
      {"all":lambda x,y:True,"both_complete":lambda x,y:x["complete"] and y["complete"],
       "new_wins":lambda x,y:not x["complete"] and y["complete"],
       "regressions":lambda x,y:x["complete"] and not y["complete"],
       "faster":lambda x,y:x["wall"]>y["wall"]}.items()}
stem="windows-terra-cluster"
(out/f"{stem}.json").write_text(json.dumps(dict(binary=ab["B9"]["config"]["binary"],adapter=ab["B9"]["config"]["adapters"],binary_b8r=race["config"]["binary"],adapter_b8r=race["config"]["adapters"],
    arms=arms,pairs=pairs),ensure_ascii=False,indent=2),encoding="utf8")
with (out/f"{stem}.csv").open("w",encoding="utf-8-sig",newline="") as f:
    writer=csv.writer(f)
    fields="name complete passed total wall first_s after_first_s fixture_s rounds steps status safe tried verified editor_saved observer_turns on_time miss".split()
    writer.writerow(["arm","task"]+fields+["raced","alternate_won","unmet"])
    for k,v in arms.items():
        m=v["all"]
        print(k,*[m[field] for field in "complete passed wall first_s after_first_s rounds steps verified on_time observer_turns median_round_s".split()])
        for i,row in v["rows"].items():
            c=row.get("branches",{})
            writer.writerow([k,f"T{int(i):02}"]+[row[field] for field in fields]+[c.get("raced",0),c.get("alternate_won",0),"、".join(row["unmet"])])
print(arms["B9"]["all"]["branches"],pairs["B7"]["both_complete"])
html=Path(__file__).with_name("dashboard.html").read_text(encoding="utf-8")
data=json.dumps(arms,ensure_ascii=False,separators=(",",":")).replace("<","\\u003c")
assert html.count("__DATA__")==1 and html.count("__LAST__")==1
(out/f"{stem}.html").write_text(html.replace("__DATA__",data).replace("__LAST__",args.show),encoding="utf-8")
