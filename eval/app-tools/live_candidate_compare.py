"""Paired model-only replay on synthetic session snapshots. No desktop access.
Usage: python live_candidate_compare.py <mixed-session> <ppt-session> <new-output-dir>
"""
import argparse
import concurrent.futures as cf
import hashlib
import json
import os
from pathlib import Path
import subprocess
import sys
import threading
import time

# The same first route serves as the comparison arm. The Director and all
# candidate workers see the same frozen snapshot; none see the other answers.
CASES=[
    (0,2,"简报标题改成二十四磅。",True),
    (0,2,"等一下，大小别改。就换成 #184C88，再加点斜体。",True),
    (0,10,"标题的加粗去掉吧，别动别的。",True),
    (0,13,"第三段最后补一句“每周复盘。”，前面的字都留着。",True),
    (1,4,"刚才改的第一页标题，字号用 22 磅，斜体取消。",True),
    (1,4,"第一张最上面那行再换成“社区交流日”。",True),
    (0,17,"我接手，你先别动。",False),
    (0,10,"切到表格，告诉我哪个产品销售额最低，先不要改。",False)
]
def load_input(root,seq):
    return next(r["request"]["input"] for r in
                map(json.loads,(root/"events.jsonl").read_text(encoding="utf8").splitlines())
                if r["tag"]=="routing" and r["seq"]==seq)

def encode(v):
    return json.dumps(v,ensure_ascii=False,sort_keys=True,separators=(",",":"))

def start(root,role):
    proc=subprocess.Popen([sys.executable,"-u","-B",str(Path(__file__).with_name("live_marathon.py")),role,str(root)],
        stdin=subprocess.PIPE,stdout=subprocess.PIPE,text=True,encoding="utf8",cwd=root.parent,
        creationflags=getattr(subprocess,"CREATE_NO_WINDOW",0))
    if proc.stdout.readline().strip()!="ready":raise RuntimeError(role+" could not start")
    return proc

def one(proc,gate,packet):
    gate.wait(timeout=8)
    start=time.monotonic()
    proc.stdin.write(packet)
    proc.stdin.flush()
    raw=proc.stdout.readline()
    item=json.loads(raw)
    return dict(seconds=round(time.monotonic()-start,3),plan=item.get("plan"),calls=item["calls"],
                error=item.get("error"))

def run(roots,out):
    out.mkdir(exist_ok=False,parents=True)
    workers=[]
    results=[]
    try:
        for i,role in enumerate(["router"]+["opening"]*3):
            workers.append(start(out/str(i),role))
        with cf.ThreadPoolExecutor(4) as pool:
            for index,(session,seq,text,edit) in enumerate(CASES):
                data=load_input(roots[session],seq)
                assert data.get("preview") and "messages" not in data
                data["message"]=text
                packet=json.dumps({"input":data},ensure_ascii=False,separators=(",",":"))+"\n"
                gate=threading.Barrier(4)
                fut=[pool.submit(one,p,gate,packet) for p in workers]
                decision,*drafts=[f.result(timeout=66) for f in fut]
                confirm=(decision.get("plan") or {}).get("confirm_args")
                ready=decision["seconds"]+.120
                matches=[i for i,r in enumerate(drafts)
                         if isinstance(confirm,dict) and confirm and r["seconds"]<=ready
                         and encode((r["plan"] or {}).get("args"))==encode(confirm)]
                winner=min(matches,key=lambda i:drafts[i]["seconds"]) if matches else None
                valid=not any(entry["error"] for entry in [decision]+drafts)
                result=dict(index=index+1,session=session,seq=seq,text=text,edit=edit,valid=valid,
                     request_sha256=hashlib.sha256(packet.encode()).hexdigest(),
                     single=0 in matches,multi=bool(matches),winner=winner,decision=decision,drafts=drafts)
                results.append(result)
                print(index+1,valid,decision["seconds"],[r["seconds"] for r in drafts],matches,winner,flush=True)
                (out/"paired.json").write_text(json.dumps(results,indent=2,ensure_ascii=False),encoding="utf8")
    finally:
        for worker in workers:worker.stdin.close()
        for worker in workers:
            try:worker.wait(timeout=15)
            except subprocess.TimeoutExpired:worker.terminate()

if __name__=="__main__":
    parser=argparse.ArgumentParser()
    for name in ("mixed","slides","output"):parser.add_argument(name,type=Path)
    a=parser.parse_args()
    run([a.mixed,a.slides],a.output.resolve())
