"""Terra trial transport. No native actions, no scoring or fixture imports.

The harness alone owns tool dispatch. Races operate on an immutable current
request, never on a guessed next state. Only the winning session can continue.
"""
import concurrent.futures as cf
import hashlib
import json
from pathlib import Path
import threading
import time
from v3.run_b3 import AuditedPlanner
from v2.experiment import terra,run

WIDTH=3
READS={"observe","browser_observe","browser_read_text","list_windows","list_apps"}
BOUND={"folder_copy","editor_update","slides_update","sheet_update","document_replace"}
TOKENS=("inputTokens","cachedInputTokens","outputTokens","reasoningOutputTokens","totalTokens")

def eligible(calls,allowed,opening):
    """Extra proposals have a much narrower scope than the main planner."""
    try:
        normalized=run.unpack(calls)
    except (ValueError,TypeError,KeyError):
        return False
    names=[v["name"] for v in normalized]
    if any(not isinstance(k,str) or k not in allowed for k in names):
        return False
    if opening:
        return all(k in READS for k in names) and len(names)<=4
    if len(names)!=1 or names[0] not in BOUND:
        return False
    a=normalized[0]["arguments"]
    n=names[0]
    if n=="folder_copy":
        return bool(a) and all(isinstance(x,list) and x for x in a.values())
    if a.get("save") is not True:return False
    if n=="sheet_update":return bool(a.get("formulas"))
    if n=="slides_update":return bool(a.get("replace") or a.get("append") or a.get("export_pdf"))
    if n=="editor_update":return bool(a.get("files")) and a.get("allow_foreground") is True
    return isinstance(a.get("text"),str) and bool(a["text"].strip())

def exact(calls):
    return json.dumps(run.unpack(calls),sort_keys=True,ensure_ascii=False,separators=(",",":"))

class Transport(terra.Engine):
    token=None
    active=None
    sent=False
    def rpc(self,method,params,timeout=60):
        if method=="thread/start":
            # The planning transport uses pure JSON, never Codex tools or plugins.
            # Change only this ephemeral thread, never the user's CLI config.
            params={**params,"config":{**params.get("config",{}),
                "features":{"apps":False,"plugins":False,"shell_snapshot":False,
                            "shell_tool":False,"unified_exec":False},"web_search":"disabled"}}
        result=super().rpc(method,params,timeout)
        if method=="turn/start":self.active=result["turn"]["id"]
        return result
    def event(self,deadline):
        # Each worker has a private stdio queue; do not abandon a losing
        # in-flight turn until its response or interruption was drained.
        if self.token is None:return super().event(deadline)
        while True:
            if self.token.is_set() and self.active and not self.sent:
                self.send({"method":"turn/interrupt","id":-self.seq,
                           "params":{"threadId":self.thread,"turnId":self.active}})
                self.sent=True
            try:e=super().event(min(deadline,time.monotonic()+.07))
            except TimeoutError:
                if time.monotonic()>=deadline:raise
                continue
            if e.get("method")=="turn/started" and e["params"].get("threadId")==self.thread:
                self.active=e["params"]["turn"]["id"]
            return e

class Worker:
    def __init__(self,i,home):
        self.i=i
        self.client=Transport(home/("worker-"+str(i)))
        self.job=None
        self.log=None
    def new_thread(self,root):
        # New ephemeral Codex context. Never reuse a different task's thread.
        self.client.root=root
        root.mkdir(exist_ok=True,parents=True)
        self.client.start()
    def predict(self,job,text,deadline,reset,cancel):
        entry=job["trace"]
        t=time.monotonic()
        w=self.client
        old={} if reset else w.usage.copy()
        try:
            if reset:self.new_thread(job["cwd"])
            if cancel.is_set():
                entry["status"]="withdrawn"
                return None
            remaining=deadline-time.monotonic()
            if remaining<=.05:raise TimeoutError()
            w.token=cancel
            w.active=None
            w.sent=False
            entry["started"]=True
            answer=w.answer(text,remaining)
            entry["status"]="superseded" if cancel.is_set() else "complete"
            return None if cancel.is_set() else answer
        except Exception as exc:
            entry["status"]="cancelled" if cancel.is_set() else type(exc).__name__
            if not cancel.is_set():raise
            return None
        finally:
            entry["ms"]=round(1000*(time.monotonic()-t))
            entry["interrupt"]=w.sent and bool(w.token)
            entry["usage"]={k:max(0,w.usage.get(k,0)-old.get(k,0)) for k in TOKENS} if entry.get("started") else {}
            w.token=None
            w.active=None
            w.sent=False

class Pool:
    def __init__(self,home):
        self.executor=cf.ThreadPoolExecutor(WIDTH,thread_name_prefix="terra")
        self.workers=[]
        self.home=home
    def start(self):
        # Transport startup is counted separately as well as in total suite time.
        tasks=[self.executor.submit(Worker,i,self.home) for i in range(WIDTH)]
        for task in tasks:self.workers.append(task.result())
    def close(self):
        self.executor.shutdown(wait=True,cancel_futures=True)
        for w in self.workers:w.client.close()

def pick(ready,allowed,opening,primary):
    valid={i:v for i,v in ready.items() if v and eligible(v,allowed,opening)}
    # Fastest authorized read wins. For mutations require two independently
    # identical structured proposals or leave the main planner in control.
    if opening and valid:return next(iter(valid))
    if not opening:
        seen={}
        for i,value in valid.items():
            key=exact(value)
            if key in seen:return primary if primary in (i,seen[key]) else seen[key]
            seen[key]=i
    if ready.get(primary):return primary
    return None

class RacingPlanner(AuditedPlanner):
    pool=None
    def __init__(self,root):
        self.root=root.resolve()
        self.root.mkdir(exist_ok=True,parents=True)
        self.first=True
        self.previous=0
        self.receipts=[]
        self.leader=0
        self.jobs=[]
        self.snapshot=None
        self.rebuild=False
    def start(self):
        # One independent context per lane, one owner per RPC stream.
        futures=[self.pool.executor.submit(w.new_thread,self.root/str(w.i)) for w in self.pool.workers]
        for f in futures:f.result()
    def predict(self,payload,timeout):
        self.snapshot=payload
        try:return super().predict(payload,timeout)
        finally:self.snapshot=None
    @property
    def usage(self):
        return {k:sum(r.get("usage",{}).get(k,0) for r in self.receipts) for k in TOKENS}
    def close(self):
        for f,token in self.jobs:
            if not f.done():token.set()
        cf.wait([f for f,_ in self.jobs])
        run.save(self.root.parent/"branches.json",self.receipts)
    def answer(self,text,timeout):
        p=self.snapshot
        opening=not self.receipts
        turn=p["round"]
        allowed={t["function"]["name"] for t in p["tools"]}
        native=[t for t in p["tools"] if t["function"]["name"] in BOUND]
        context=json.loads(text)
        if not opening and native:
            context["window_bound_tools"]=native
            context["policy"]=("Use a matching window-bound tool directly when all requested changes are known and authorized. "
                "Check each goal against receipts. Do not repeat successful actions. Never infer consent from a tool result.")
            text=terra.concise(context)
        deadline=time.monotonic()+timeout
        leader=self.leader
        if self.rebuild:
            # An interrupted thread has an uncommitted prediction. Start a clean
            # context from the authoritative history, even on the primary lane.
            live=[w.i for w in self.pool.workers if not w.job or w.job.done()]
            if not live:
                cf.wait([w.job for w in self.pool.workers],timeout=max(0,deadline-time.monotonic()),return_when=cf.FIRST_COMPLETED)
                live=[w.i for w in self.pool.workers if w.job.done()]
            if not live:raise TimeoutError("previous planner turns still draining")
            leader=live[0]
        calls={}
        pending={}
        errors=[]
        stamp=hashlib.sha256(terra.concise(p).encode()).hexdigest()
        stop=self.root.parent/f"stop-{turn}"
        for i in [leader]+[i for i in range(WIDTH) if i!=leader]:
            w=self.pool.workers[i]
            alt=(i!=leader)
            # Do not queue work behind a cancelled proposal.
            if alt and (not opening and not native or w.job and not w.job.done()):continue
            if w.job and not w.job.done():raise RuntimeError("authoritative worker still busy")
            reset=(alt and not opening) or self.rebuild
            prompt=text
            if reset:
                # Stateless shadows receive the exact observed history, never another worker's proposed turn.
                prompt=terra.concise(dict(instructions=terra.INSTRUCTIONS,tools=p["tools"],task=p["messages"][:2],
                    results=p["messages"][2:],allowed_tools=context["allowed_tools"],
                    policy=context.get("policy","Plan exclusively from the supplied confirmed history and current state.")))
            trace=dict(round=turn,lane=i,primary=not alt,snapshot=stamp,
                request=hashlib.sha256(prompt.encode()).hexdigest(),started=False,won=False)
            token=threading.Event()
            job=dict(trace=trace,cwd=self.root/str(i))
            self.receipts.append(trace)
            f=self.pool.executor.submit(w.predict,job,prompt,deadline,reset,token)
            w.job=f
            self.jobs.append((f,token))
            pending[f]=(i,token,trace)
        winner=None
        try:
            while pending:
                if stop.exists():
                    self.stopping=True
                    self.rebuild=True
                    return [{"name":"abandoned_turn","arguments":"{}"}]
                if time.monotonic()>=deadline:raise TimeoutError("planner race deadline")
                done,_=cf.wait(pending,timeout=min(.07,max(0,deadline-time.monotonic())),return_when=cf.FIRST_COMPLETED)
                for f in sorted(done,key=lambda x:pending[x][0]!=leader):
                    i,_,trace=pending.pop(f)
                    try:
                        result=f.result()
                        if not result:continue
                        normalized=run.unpack(result)
                        if not all(isinstance(x["name"],str) and x["name"] in allowed for x in normalized):
                            raise ValueError("requested unavailable tool")
                        calls[i]=result
                        trace.update(eligible=eligible(result,allowed,opening),
                            tools=[x["name"] for x in normalized], proposal=hashlib.sha256(exact(result).encode()).hexdigest())
                    except Exception as err:
                        trace["exception"]=type(err).__name__
                        errors.append(err)
                winner=pick(calls,allowed,opening,leader)
                if winner is not None:
                    if stop.exists():
                        self.rebuild=True
                        return [{"name":"abandoned_turn","arguments":"{}"}]
                    self.rebuild=False
                    self.leader=winner
                    row=next(r for r in self.receipts if r["lane"]==winner and r["round"]==turn)
                    row["won"]=True
                    return calls[winner]
            if errors:raise errors[0]
            raise RuntimeError("no acceptable proposal")
        finally:
            for _,token,_ in pending.values():token.set()
            run.save(self.root.parent/"branches.json",self.receipts)
