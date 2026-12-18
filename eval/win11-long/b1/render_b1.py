"""Render a local, self-contained comparison from sanitized benchmark exports."""
from pathlib import Path
import argparse
from html import escape
import json

def load(p):
    return json.loads(p.read_text(encoding="utf-8"))

def pct(v):
    return "—" if v is None else f"{v:.1f}%"

def duration(x):
    return "—" if x is None else f"{x:.1f} s"

def change(a,b):
    return f"{(b/a-1)*100:+.1f}%" if a else "—"

def block(title,note,x,y):
    return (f'<div class="card"><small>{title}</small><div class="num">{x}<i>→</i><b>{y}</b>'
            f'</div><span>{note}</span></div>')

def token_row(name,stats):
    return f'<tr><td>{name}</td>'+''.join(f'<td>{stats[k]:,}</td>' for k in
        ('inputTokens','cachedInputTokens','uncached','outputTokens'))+f'<td>{pct(stats["cachePct"])}</td></tr>'

def badge(row,review):
    label='通过' if row['complete'] else '未通过'
    if not row["metrics"]:label='中断'
    if review["reviewed"]!=row["complete"]:label='格式复核'
    return f'<span class="status s{int(row["complete"])}">{label} {row["passed"]}/{row["total"]}</span>'

def render(base,folder):
    a=load(base)
    data=load(folder/"comparison.json")
    b=load(folder/("windows-B-incomplete.json" if data["partial"] else "windows-B.json"))
    aux=load(folder/"numeric-review.json")
    ref,test=data["all"]["A"],data["all"]["B"]
    sa,sb=data["paired"]["A"],data["paired"]["B"]
    obs=test["observer"]
    page=Path(__file__).with_name("report-template.html").read_text(encoding="utf-8")
    summary=block('完整通过 · 原评分','共 11 题，每题首轮',ref['complete'],test['complete'])
    summary+=block('金额格式复核后','同样规则复核两组文件',aux['A']['reviewed'],aux['B']['reviewed'])
    summary+=block('双方均通过题耗时',f'原评分共同通过 {sa["tasks"]} 题，变化 {change(sa["elapsed_s"],sb["elapsed_s"])}',
                   duration(sa["elapsed_s"]),duration(sb["elapsed_s"]))
    summary+=block('主模型缓存输入率','双方均通过题，按输入 token 加权',pct(sa['planner']['cachePct']),pct(sb['planner']['cachePct']))
    def cache_rows(group):
        a,b=group['A'],group['B']
        return ''.join(token_row(n,z) for n,z in [('A · Terra',a["planner"]),('B1 · Terra',b["planner"]),
            ('B1 · Luna',b["observer"]["usage"]),('B1 · 合计',b["totalUsage"])])
    cache=cache_rows(data["paired"])
    cache_all=cache_rows(data["timed"])
    uncache=change(sa["totalUsage"]["uncached"],sb["totalUsage"]["uncached"])
    ceiling=max(x["metrics"].get("elapsed_s",0) for x in a["rows"]+b["rows"]) or 1
    rows=[]
    for u,v,rv in zip(a["rows"],b["rows"],aux["rows"]["B"]):
        assert u['id']==v['id']==rv['id']
        f,g=u["metrics"],v["metrics"]
        x,y=f["elapsed_s"],g.get("elapsed_s")
        d=v["observer"]
        def bar(t,k):
            if t is None:return '<div>无完整计时</div>'
            return f'<div class="track"><em class="arm{k}" style="width:{100*t/ceiling:.3f}%"></em></div>'
        controls='、'.join(escape(k) for k,val in v["checks"].items() if not val) or "全部通过"
        review_info=''
        if rv["diff"]:
            review_info=f'<div>金额复核后　{rv["reviewed_count"]}/{v["total"]}　仅统一数字分隔符，表中仍列出原评分。</div>'
        if v["execution"].startswith("error:"):
            review_info+='<div>运行中断　'+escape(v["execution"].removeprefix("error:"))+'。原始记录保留，诊断复测未计入。</div>'
        runs=d["status"]
        left=' · '.join(f'{escape(k)} {n}' for k,n in runs.items()) or '没有适用快照'
        title=f'<span class="idx">T{u["id"]:02}</span>{escape(u["name"])}'
        rows.append(f'''<details><summary><div class="name">{title}</div><div>{badge(u,aux["rows"]["A"][u["id"]-1])}</div>
<div>{badge(v,rv)}</div><div class="tracks">{bar(x,"A")}{bar(y,"B")}</div>
<div class="times">{x:.1f} → {f"{y:.1f}" if y is not None else "—"}</div><div>{d["returned"]} / {d["parallel"]}</div></summary>
<section class="detail"><p>{escape(u["goal"])}</p>
<div>模型轮次　{f["rounds"]} → {g.get("rounds","—")}　　失败步数　{f["failures"]} → {g.get("failures","—")}　　前台请求　{f["fg_requests"]} → {g.get("fg_requests","—")}</div>
<div>观察器　{left}　　额外等待 {d["extraMs"]} ms　　重新规划 {d["reconsidered"]} 次</div>
<div>B1 未通过的检查　{controls}</div>{review_info}</section></details>''')
    m=data["timed"]
    notes=f'按原评分共同通过 {len(data["both_pass"])} 题。按金额复核后共同通过 {len(aux["paired"])} 题，合计耗时 {aux["A"]["seconds"]:.1f} → {aux["B"]["seconds"]:.1f} 秒。'
    if data["partial"]:
        notes+=' '+ '、'.join(f'T{i:02}' for i in data["timing_exclusions"])+' 中断，两组均从耗时和输入对照中排除该题。'
    lost=[v["name"] for v,x,y in zip(a["rows"],aux["rows"]["A"],aux["rows"]["B"]) if x["reviewed"] and not y["reviewed"]]
    if lost:
        notes+=' 复核后仍有回退的任务包括'+'、'.join(map(escape,lost))+'。'
    sums=[('有完整计时的题数','tasks'),('总耗时（秒）','elapsed_s'),('主模型等待（秒）','model_s'),('主模型轮次','rounds'),
          ('工具步骤','steps'),('失败步骤','failures'),('前台请求','fg_requests'),('焦点变化','focus_changes')]
    table="".join(f'<tr><td>{n}</td><td>{m["A"][k]}</td><td>{m["B"][k]}</td></tr>' for n,k in sums)
    obs_list=[('启动的并行轮',obs['parallel']),('按时返回的有效判断',obs["returned"]),('超时',obs["status"].get("timeout",0)),
        ('每题首次观察按时返回',f'{obs["first"]["returned"]} / {obs["first"]["parallel"]}'),
        ('后续观察按时返回',f'{obs["later"]["returned"]} / {obs["later"]["parallel"]}'),
        ('触发重新规划',obs["reconsidered"]),('合计额外等待',f'{obs["extraMs"]/1000:.2f} s'),
        ('压缩的控件元数据',f'{obs["savedBytes"]:,} B')]
    monitor="".join(f"<li><span>{n}</span><b>{v}</b></li>" for n,v in obs_list)
    for k,v in dict(summary=summary,notes=notes,monitor=monitor,rows=''.join(rows),cache=cache,cache_all=cache_all,table=table,
            uncache=uncache,obs_rate=pct(obs['usage']['cachePct']),paired=str(sa["tasks"]),timed=str(m["A"]["tasks"]),
            date=b['manifest']['time'][:10],sample=str(obs['usageUpdates']),starts=str(obs['parallel'])).items():
        page=page.replace('@@'+k+'@@',v)
    if "@@" in page:raise ValueError("unexpanded template field")
    (folder/"windows-A-B1.html").write_text(page,encoding="utf-8")

if __name__=="__main__":
    p=argparse.ArgumentParser()
    p.add_argument("baseline",type=Path)
    p.add_argument("output",type=Path)
    a=p.parse_args()
    render(a.baseline,a.output)
