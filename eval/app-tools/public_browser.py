"""Drive the real Fairy planner and visible browser. No CDP, fixture site or web fetch."""
import argparse
import json
import os
from pathlib import Path
import re
import subprocess
import sys
import time

def exchange(proc, data):
    line = json.dumps(data,ensure_ascii=False,separators=(",",":"))
    proc.stdin.write((line+"\n").encode())
    proc.stdin.flush()
    for raw in proc.stdout:
        if b"FAIRY_PACKET " in raw:
            return json.loads(raw.split(b"FAIRY_PACKET ",1)[1])
    raise RuntimeError("test worker exited")

def compact(s):
    return re.sub(r"\s+", "", s.casefold())

def one(desktop,planner,record,brand):
    name,url,title,question,need = record
    goal = f"用我的 {brand} 打开 {url} ，读取该页正文，{question} 请在 finish 摘要中保留对应英文原词或数字。只读这个页面。"
    game = name=="play" and url=="https://play2048.co/"
    if game:
        goal=f"用我的 {brand} 打开 {url} 然后开始玩 2048。请用 send_hotkey 玩至少六步，观察分数变化，然后 finish。"
    payload=exchange(desktop,dict(op="start",url=url,title=title,goal=goal))
    assert payload["browser"]=={"Chrome":"Google Chrome","Edge":"Microsoft Edge"}[brand]
    messages=payload["messages"]
    history=[]
    report=dict(name=name,url=url,browser=brand,goal=goal,trace=history,opened=False,read=False,answer="",passed=False)
    content=""
    try:
        for _ in range(22 if game else 10):
            reply=exchange(planner,payload)
            if "error" in reply:
                report["error"]=reply["error"][:100]
                break
            messages.append(reply)
            calls=reply.get("tool_calls") or []
            if not calls:
                report["answer"]=reply["content"]
                break
            for call in calls:
                tool=call["function"]["name"]
                history.append(tool)
                args=json.loads(call["function"]["arguments"] or "{}")
                if tool=="finish":
                    report["answer"]=args.get("summary") or args.get("result") or str(args)
                    break
                if tool=="open_url" and not report["opened"]:
                    result=exchange(desktop,dict(op=tool,url=args.get("url")))
                    if "opened" in result:
                        report.update(opened=True,title=result["title"])
                    else:
                        report["error"]=result.get("error","navigation")
                        return report
                elif game and tool in ("send_hotkey","run_steps") and report["opened"]:
                    keys = [args.get("key","")] if tool=="send_hotkey" else [
                        s.get("press_key",{}).get("key","") for s in args.get("steps",[]) if isinstance(s,dict)]
                    result=[]
                    for key in keys[:8]:
                        if len(report.get("moves",[]))>=16:break
                        receipt=exchange(desktop,dict(op="arrow",key=key))
                        result.append(receipt)
                        if not receipt.get("ok"):break
                        report.setdefault("moves",[]).append(receipt)
                    if not result:result=dict(error="请用 send_hotkey 单独发送方向键，或结束并总结当前进展")
                elif tool=="wait":
                    time.sleep(min(2,max(.1,float(args.get("seconds",.4)))))
                    result=dict(waited=True)
                elif tool=="note":
                    result=dict(recorded=args)
                elif tool in ("observe","read_text","list_windows","verify_state","find_text") and report["opened"]:
                    result=exchange(desktop,dict(op="read_text" if tool in ("read_text","find_text") else "observe"))
                    if "text" in result:
                        text=result.pop("text")
                        result["text"]=result.pop("receipt",text)
                        if len(text)>len(content):content=text
                        report["read"]=True
                        report["length"]=len(content)
                        if tool=="find_text":
                            query=args.get("text","").casefold()
                            result["text"]="\n".join(row for row in text.splitlines() if query in row.casefold())[:2500]
                        if tool=="observe":
                            result["next"]="使用 send_hotkey 发送方向键，按键结果附带页面数字。" if game else "正文截断或缺失时用 read_text。能作答时立即 finish。"
                else:
                    result=dict(error="本次只授权 open_url 打开指定页面，之后可 observe 或 read_text 读取正文，最后 finish。")
                messages.append(dict(role="tool",tool_call_id=call["id"],content=json.dumps(result,ensure_ascii=False)))
            if report["answer"]:
                break
        report["expected"]=need
        report["matched"]=[k for group in need.split("&") for k in group.split("|")
                           if compact(k) in compact(content) and compact(k) in compact(report["answer"])]
        report["passed"]=bool(report["opened"] and report["read"] and all(
            any(k in report["matched"] for k in group.split("|")) for group in need.split("&")))
        if game:
            moves=report.get("moves",[])
            report["passed"]=bool(report["answer"] and len(moves)>=6 and sum(
                1 for m in moves if m["before"] and m["after"] and m["before"]!=m["after"])>=2)
        return report
    finally:
        report.update(exchange(desktop,dict(op="release")))

def main():
    p=argparse.ArgumentParser()
    p.add_argument("--exe",required=True)
    p.add_argument("--out",type=Path,required=True)
    p.add_argument("--tasks",type=Path,default=Path(__file__).with_name("public_tasks.tsv"))
    p.add_argument("--only",nargs="+")
    p.add_argument("--brand",choices=["Chrome","Edge"],default="Chrome")
    p.add_argument("--model-command",nargs="+")
    a=p.parse_args()
    records=[line.split("\t") for line in a.tasks.read_text("utf8").splitlines() if line.strip()]
    assert len({r[0] for r in records})==len(records) and all(len(r)==5 for r in records)
    pipe=dict(stdin=subprocess.PIPE,stdout=subprocess.PIPE,creationflags=getattr(subprocess,"CREATE_NO_WINDOW",0))
    desktop=subprocess.Popen([a.exe,"live_browser_desktop","--ignored","--nocapture"],**pipe)
    planner=subprocess.Popen(a.model_command or [a.exe,"live_browser_planner","--ignored","--nocapture"],**pipe)
    try:
        with a.out.open("x",encoding="utf8") as log:
            for row in records:
                if a.only and row[0] not in a.only:continue
                start=time.monotonic()
                r=one(desktop,planner,row,a.brand)
                r["elapsed"]=round(time.monotonic()-start,2)
                print(json.dumps(r,ensure_ascii=False),file=log,flush=True)
                print(row[0],r["passed"],r.get("error",""),r["elapsed"],r["trace"],flush=True)
    finally:
        for proc in [planner,desktop]:
            proc.stdin.close()
            try:proc.wait(6)
            except subprocess.TimeoutExpired:proc.terminate()

if __name__=="__main__":main()
