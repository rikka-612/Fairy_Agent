"""Windows benchmark only. A read-only Codex thread per task. Each answer must echo the current turn."""
from pathlib import Path
import sys, os, json, time, threading, queue
sys.path.insert(0, str(Path(__file__).resolve().parent.parent))
from terra import Engine, concise
from run import scoped_view

MODEL, EFFORT = "gpt-6-luna", "low"
SCHEMA = {"type":"object","additionalProperties":False,"properties":{"turn":{"type":"integer"},
    "status":{"type":"string","enum":["complete","mismatch","partial","unknown"]},
    "refs":{"type":"array","items":{"type":"integer","minimum":0},"maxItems":6},
    "confidence":{"type":"integer","minimum":0,"maximum":100}
},"required":["turn","status","refs","confidence"]}

def record(path, data):
    with path.open("a",encoding="utf-8") as stream:
        stream.write(concise(data)+"\n")

def observe(worker, req, cancel, meta):
    # Only the same task's allowed labels can leave the disposable Explorer.
    task=int(os.environ["FAIRY_OBSERVER_CASE"])
    frame=json.loads(req["messages"][2]["content"])
    if task==1:
        for el in frame["rows"]:
            for k in (2,3):
                text=el[k]
                if scoped_view({"messages":[{"role":"tool","content":text}]},{"task_id":1})["messages"][0]["content"]!=text:
                    el[k]=""
    if not worker.thread:
        started=worker.rpc("thread/start",{"cwd":str(worker.root),"model":MODEL,
            "allowProviderModelFallback":False,"sandbox":"read-only","ephemeral":True,
            "developerInstructions":req["messages"][0]["content"]+"\n"+req["messages"][1]["content"],
            "config":{"model_reasoning_effort":EFFORT}},15)
        if started.get("model")!=MODEL: raise RuntimeError("observer model mismatch")
        worker.thread=started["thread"]["id"]
    thread=worker.thread
    if cancel.is_set(): return
    r=worker.rpc("turn/start",{"threadId":thread,"model":MODEL,"effort":EFFORT,
        "input":[{"type":"text","text":concise(frame)}],"outputSchema":SCHEMA},12)
    turn=r["turn"]["id"]
    start=time.monotonic()
    deadline=start+16
    final=None
    interrupted=False
    while time.monotonic()<deadline:
        # Never dispatch an expired reply. Let a single cold prefix finish in the
        # background (bounded, joined at shutdown). Otherwise every early timeout
        # discards the cache before it can be reused. Skip expired queued frames.
        if cancel.is_set() and not interrupted and (
                worker.warm or worker.closing.is_set() or time.monotonic()-start>=11):
            worker.send({"id":-req["id"],"method":"turn/interrupt","params":{"threadId":thread,"turnId":turn}})
            interrupted=True
        try: v=worker.event(min(deadline,time.monotonic()+.08))
        except TimeoutError: continue
        p=v.get("params",{})
        if p.get("threadId")!=thread:continue
        m=v.get("method")
        if m=="thread/tokenUsage/updated":
            meta["usage"]=(p.get("tokenUsage") or {}).get("last",{})
            meta["cumulative"]=(p.get("tokenUsage") or {}).get("total",{})
        if p.get("turnId",turn)!=turn:continue
        if m in ("item/started","item/completed"):
            item=p["item"]
            if item.get("type") in ("commandExecution","fileChange","mcpToolCall","dynamicToolCall","collabAgentToolCall","webSearch","imageGeneration"):
                raise RuntimeError("observer attempted tool")
            if m=="item/completed" and item.get("type")=="agentMessage":
                final=item.get("text","")
        if m=="turn/completed" and p["turn"]["id"]==turn:
            meta["end"]=p["turn"].get("status","unknown")
            if meta["end"]=="completed":
                worker.warm=True
            if meta["end"]!="completed" or interrupted: return
            verdict=json.loads(final)
            if verdict.get("turn")!=frame["turn"]: raise ValueError("stale turn")
            return verdict
    raise TimeoutError("observer did not finish")

def main():
    base=Path.cwd()
    reqs=queue.Queue()
    stops={}
    closing=threading.Event()
    def reader():
        try:
            for line in sys.stdin.buffer:
                data=json.loads(line)
                if "cancel" in data:
                    flag=stops.get(data["cancel"])
                    if flag: flag.set()
                else:
                    # Discard obsolete work before accepting another frame. The
                    # single response reader in Rust also verifies its round ID.
                    for flag in list(stops.values()): flag.set()
                    stops[data["id"]]=threading.Event()
                    reqs.put(data)
        finally:
            closing.set()
            for flag in list(stops.values()): flag.set()
            reqs.put(None)
    threading.Thread(target=reader,daemon=True).start()
    engine=None
    try:
        engine=Engine(base/"observer-transport")
        engine.warm=False
        engine.closing=closing
        while (req:=reqs.get()) is not None:
            start=time.monotonic()
            meta=dict(id=req["id"],model=MODEL,effort=EFFORT,end="unavailable")
            reply=None
            try:
                if stops[req["id"]].is_set():meta["end"]="skipped"
                else:reply=observe(engine,req,stops[req["id"]],meta)
            except Exception as error:
                meta["error"]=type(error).__name__
            meta["cancelled"]=stops.pop(req["id"]).is_set()
            meta["seconds"]=round(time.monotonic()-start,3)
            record(base/"observer.jsonl",meta)
            if not meta["cancelled"]:
                print(concise({"id":req["id"],"report":reply}),flush=True)
    finally:
        if engine: engine.close()

if __name__=="__main__": main()
