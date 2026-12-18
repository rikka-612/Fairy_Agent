"""One isolated Terra medium forecasting lane per fixture. Only Rust may dispatch."""
import json, os, sys, time
from pathlib import Path
sys.path.insert(0, str(Path(__file__).resolve().parent.parent))
from terra import Engine, MODEL, EFFORT, SCHEMA, concise, INSTRUCTIONS
from run import scoped_view, unpack

class Draft(Engine):
    current = None
    def event(self,deadline):
        while self.current is not None:
            if self.active and not self.cancelled and self.marker.exists():
                self.cancelled=True
                self.send({"method":"turn/interrupt","id":-self.current,
                           "params":{"threadId":self.thread,"turnId":self.active}})
            try: event=super().event(min(deadline,time.monotonic()+.08))
            except TimeoutError:
                if time.monotonic()>=deadline:raise
                continue
            if event.get("method")=="turn/started":
                self.active=event["params"]["turn"]["id"]
            if event.get("method")=="thread/tokenUsage/updated":
                p=event.get("params",{})
                if p.get("threadId")==self.thread:
                    self.last=(p.get("tokenUsage") or {}).get("last",{})
            return event
        return super().event(deadline)

    def forecast(self,pkt):
        root=self.root.parent
        self.current=pkt["id"]
        self.marker=root/f"discard-{self.current}"
        self.active=None
        self.cancelled=False
        self.last={}
        t=time.monotonic()
        entry={"round":self.current,"model":MODEL,"effort":EFFORT,"status":"skipped"}
        try:
            if self.marker.exists():return []
            if not self.thread: self.start()
            if self.marker.exists():return []
            msgs=pkt["messages"]
            boundary=len(msgs)-1
            while boundary>0 and msgs[boundary-1]["role"]=="tool":
                boundary-=1
            # Only committed turns are sent as incremental history. No prediction
            # ever becomes a receipt on the main or the speculative thread.
            real=msgs[:boundary]
            if not real or real[-1]["role"]!="assistant": raise ValueError("fork boundary")
            scoped_view({"messages":real},{"task_id":int(os.environ["FAIRY_OBSERVER_CASE"])})
            if self.first:
                payload={"instructions":INSTRUCTIONS,"tools":pkt["tools"],"task":real[:2],
                         "history":real[2:]}
            else:
                payload={"actual_updates":real[self.previous:],
                         "allowed_tools":[t["function"]["name"] for t in pkt["tools"]]}
            payload["hypothesis"]=msgs[boundary:]
            payload["rule"]="Past forecasts are void. Use only actual updates. Forecast exactly the next plan assuming success. Return calls=[] to abstain."
            self.previous=len(real)
            self.first=False
            entry["status"]="started"
            result=self.answer(concise(payload),timeout=16)
            entry["status"]="returned"
            return unpack(result)
        except Exception as exc:
            if self.cancelled: entry["status"]="cancelled"
            elif str(exc)=="empty model response":entry["status"]="abstain"
            else: entry["status"]=type(exc).__name__
            return []
        finally:
            self.current=None
            entry.update(seconds=round(time.monotonic()-t,3),usage=self.last,cumulative=self.usage)
            with (root/"draft.jsonl").open("a",encoding="utf-8") as log:log.write(concise(entry)+"\n")

def main():
    SCHEMA["properties"]["calls"].update(minItems=0,maxItems=16)
    worker=Draft(Path.cwd()/"ahead-transport")
    try:
        for raw in sys.stdin.buffer:
            try: pkt=json.loads(raw)
            except (UnicodeError,ValueError): continue
            calls=worker.forecast(pkt)
            print(concise({"id":pkt["id"],"calls":calls}),flush=True)
    finally:worker.close()
if __name__=="__main__":main()
