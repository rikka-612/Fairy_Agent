"""Windows v2 comparison. No grading or fixture contents are passed to the observer."""
import argparse
import hashlib
import json
import os
import re
from pathlib import Path
import sys
import time

BASE=Path(__file__).resolve().parent
sys.path.insert(0,str(BASE.parent))
import terra
import run

MODES={"A":"off","B0":"shadow","B1":"verify","B2":"correct"}

class Planner(terra.Engine):
    """Allow Rust to interrupt only a completed task's outstanding speculative turn."""
    active_round=None
    active_id=None
    stopping=False

    def predict(self,payload,timeout):
        # Hash the input actually received by Terra after window scoping. Never
        # hash the wrapper's system instructions alone and call it parity.
        if self.first:
            self.audit=[]
            first=terra.concise({"instructions":terra.INSTRUCTIONS,"tools":payload["tools"],
                                "task":payload["messages"][:2]})
            first=first.replace(terra.concise(str(self.root.parent))[1:-1],"<fixture>")
            first=re.sub(r"127\.0\.0\.1:\d+","127.0.0.1:<port>",first)
            self.template=hashlib.sha256(first.encode()).hexdigest()
            self.previous_digest=None
        history=payload["messages"]
        intact=self.previous_digest is None or self.previous_digest==hashlib.sha256(terra.concise(history[:self.previous]).encode()).hexdigest()
        self.previous_digest=hashlib.sha256(terra.concise(history).encode()).hexdigest()
        self.audit.append({"round":payload["round"],"initial":self.template,"intact":intact})
        run.save(self.root.parent/"prefix.json",self.audit)
        self.active_round=payload["round"]
        self.active_id=None
        self.stopping=False
        try:
            return super().predict(payload,timeout)
        except RuntimeError:
            if not self.stopping:
                raise
            # The Rust caller drains but never dispatches this stdio acknowledgement.
            return [{"name":"abandoned_turn","arguments":"{}"}]
        finally:
            self.active_round=None

    def event(self,deadline):
        while self.active_round is not None:
            if self.active_id and not self.stopping and (self.root.parent/f"stop-{self.active_round}").exists():
                self.stopping=True
                self.send({"method":"turn/interrupt","id":-self.active_round,
                           "params":{"threadId":self.thread,"turnId":self.active_id}})
            try:
                evt=super().event(min(deadline,time.monotonic()+0.1))
            except TimeoutError:
                if time.monotonic()>=deadline:raise
                continue
            if evt.get("method")=="turn/started":
                self.active_id=evt["params"]["turn"]["id"]
            return evt
        return super().event(deadline)

def main():
    p=argparse.ArgumentParser()
    p.add_argument("--out",type=Path,required=True)
    p.add_argument("--exe",type=Path,required=True)
    p.add_argument("--variant",choices=MODES,required=True)
    p.add_argument("--tasks",nargs="+",type=int)
    a=p.parse_args()
    os.environ["FAIRY_B1_PYTHON"]=sys.executable
    os.environ["FAIRY_COMPUTER_OBSERVER"]=MODES[a.variant]
    os.environ["PYTHONDONTWRITEBYTECODE"]="1"
    run.Engine=Planner
    terra.SCHEMA["properties"]["calls"].update(minItems=1,maxItems=16)
    run.REV+="-strict-array"
    sys.argv=[sys.argv[0],"--exe",str(a.exe),"--mode","score","--arm","A" if a.variant=="A" else "B","--out",str(a.out)]
    if a.tasks:sys.argv+=["--tasks",*map(str,a.tasks)]
    print("Windows experiment",a.variant,flush=True)
    run.main()
    manifest=json.loads((a.out/"manifest.json").read_text(encoding="utf-8"))
    for i in manifest["order"]:
        log=(a.out/f"T{i:02}"/"console.log").read_text(encoding="utf-8",errors="replace")
        if f"V2_MODE {a.variant}" not in log:raise RuntimeError(f"T{i:02} wrong or absent native lane")
    run.save(a.out/"variant.json",dict(mode=a.variant,sources={
        s:hashlib.sha256((BASE/s).read_bytes()).hexdigest() for s in ["experiment.py","observer.py"]}))
if __name__=="__main__":main()
