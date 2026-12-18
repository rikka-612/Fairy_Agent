"""Windows planner with a deterministic, read-only opening and concurrent candidates.
No credentials, answers, task numbers, document paths or desktop actions live here.
The caller owns authorization and supplies an explicit list of pinned applications.
"""
import concurrent.futures as cf
import hashlib,json,re,threading,time
from v8.cluster import RacingPlanner, BOUND, READS, eligible, exact
from v2.experiment import terra,run

NATIVE=BOUND|{"form_fill"}
POLICY="""You are receiving actual results, not a hypothetical plan. Use current window-bound tools where applicable.
Do not repeat reads that already show the needed content. Return independent calls together. After changes check the receipt.
For form_fill supply all authorized fields on this visible page together by exact label; append observe for the same app in the same turn. Do not activate any button as part of filling.
For browser tools group independent fields from the same live page into one response. When an action is authorized, include its readback in the same response; wait for fresh state after navigation or changes to available controls. Never guess references. Never assume an unconfirmed operation succeeded.
For a file mutation use the dedicated method directly if available. Use complete, valid JSON strings and preserve unrelated content.
A receipt is scoped to the specific operation. Check all user requirements before finish. No terminal, scripts or clipboard."""
def digest(obj):
    return hashlib.sha256(terra.concise(obj).encode()).hexdigest()

def opening(messages,tools):
    # At this bridge the first two messages are server-constructed envelopes.
    # Only their mutually confirmed application lists authorize pre-reading.
    if len(messages)!=2 or [m.get("role") for m in messages]!=["system","user"]:return []
    line=messages[1]["content"].splitlines()[0]
    if not line.startswith("允许应用："):return []
    names=line.removeprefix("允许应用：")
    if "本题允许操作的应用仅限："+names+"。" not in messages[0]["content"].splitlines()[0]:return []
    apps=names.split("、") if names else []
    if len(set(apps))!=len(apps) or len(apps)>4 or any(not re.fullmatch(r"[\w. -]{1,60}",a) or not a.strip() for a in apps):return []
    if apps and "observe" not in tools:return []
    calls=[dict(name="observe",arguments={"app_name":a,"include_screenshot":False}) for a in apps]
    if {"browser_observe","browser_read_text"}<=tools:
        calls.extend([dict(name="browser_observe",arguments={}),dict(name="browser_read_text",arguments={})])
    return calls

def choose(answers,names,owner):
    # An alternate cannot win an action by being faster. Require two identical
    # authorized, bounded mutations. Otherwise leave mutations to the leader.
    if owner in answers:return owner
    agreeing={}
    for lane,calls in answers.items():
        if eligible(calls,names,False):
            key=exact(calls)
            if key in agreeing:return agreeing[key]
            agreeing[key]=lane
    if not names.intersection(NATIVE):
        for lane,calls in answers.items():
            if eligible(calls,names,True):return lane
    return None

def validated(answer,names):
    norm=run.unpack(answer)
    if not all(isinstance(c["name"],str) and c["name"] in names for c in norm):
        raise ValueError("unavailable tool")
    return norm

class CurrentPlanner(RacingPlanner):
    def answer(self,text,timeout):
        p=self.snapshot
        turn=p["round"]
        names={t["function"]["name"] for t in p["tools"]}
        if turn==1 and not self.receipts:
            calls=opening(p["messages"],names)
            if calls:
                self.base=json.loads(text)
                run.save(self.root.parent/"bootstrap.json",dict(round=turn,tools=[c["name"] for c in calls],snapshot=digest(p)))
                return calls
        first=not self.receipts
        context=json.loads(text)
        # Let the first actual model turn see the ENTIRE history including the
        # auto-read. Prefix first, newly discovered capabilities and outputs last.
        if first and hasattr(self,"base"):
            context={**self.base,"results":p["messages"][2:]}
        if self.rebuild or not first and not self.audit[-1]["intact"]:
            self.rebuild=True
            context=dict(instructions=terra.INSTRUCTIONS,tools=p["tools"],task=p["messages"][:2],results=p["messages"][2:])
        context["allowed_tools"]=[t["function"]["name"] for t in p["tools"]]
        if first or self.rebuild:context["execution_policy"]=POLICY
        if names&NATIVE:context["window_bound_tools"]=[t for t in p["tools"] if t["function"]["name"] in NATIVE]
        deadline=time.monotonic()+timeout
        for attempt in range(2):
            try:return self.propose(context,p,names,deadline,first and not attempt)
            except (TypeError,ValueError,KeyError):
                if attempt or deadline-time.monotonic()<1:raise
                self.rebuild=True
                context=dict(instructions=terra.INSTRUCTIONS,tools=p["tools"],task=p["messages"][:2],results=p["messages"][2:],
                    execution_policy=POLICY,repair="The prior response was malformed; nothing from it was dispatched. Return strictly valid arguments JSON.")
        raise RuntimeError("no prediction")

    def propose(self,context,p,names,deadline,parallel):
        pending={}
        answers={}
        errors=[]
        stop=self.root.parent/f"stop-{p['round']}"
        prompt=terra.concise(context)
        stamp=digest(p)
        owner=self.leader
        for w in self.pool.workers:
            if not parallel and w.i!=owner:continue
            if w.job and not w.job.done():
                cf.wait([w.job],timeout=max(0,deadline-time.monotonic()))
                if not w.job.done():raise TimeoutError("worker did not drain")
            trace=dict(round=p["round"],lane=w.i,primary=w.i==owner,snapshot=stamp,
                request=digest(context),started=False,won=False,rebuild=self.rebuild)
            token=threading.Event()
            self.receipts.append(trace)
            job=dict(trace=trace,cwd=self.root/str(w.i))
            fut=self.pool.executor.submit(w.predict,job,prompt,deadline,self.rebuild,token)
            w.job=fut
            self.jobs.append((fut,token))
            pending[fut]=(w.i,token,trace)
        try:
            while pending:
                if stop.exists():
                    self.rebuild=True
                    self.stopping=True
                    return [{"name":"abandoned_turn","arguments":"{}"}]
                if time.monotonic()>=deadline:raise TimeoutError("planner deadline")
                ready,_=cf.wait(pending,timeout=.06,return_when=cf.FIRST_COMPLETED)
                for f in ready:
                    lane,_,r=pending.pop(f)
                    try:
                        a=f.result()
                        norm=validated(a,names)
                        r.update(tools=[x["name"] for x in norm],proposal=hashlib.sha256(exact(a).encode()).hexdigest())
                        answers[lane]=a
                    except Exception as e:
                        r["exception"]=type(e).__name__
                        if lane==owner:errors.insert(0,e)
                        else:errors.append(e)
                winner=choose(answers,names,owner)
                if winner is None:continue
                if stop.exists():
                    self.rebuild=True
                    return [{"name":"abandoned_turn","arguments":"{}"}]
                self.leader=winner
                self.rebuild=False
                row=next(r for r in reversed(self.receipts) if r["round"]==p["round"] and r["lane"]==winner)
                row["won"]=True
                return answers[winner]
            if errors:raise errors[0]
            raise ValueError("no validated planner")
        finally:
            for _,token,_ in pending.values():token.set()
            run.save(self.root.parent/"branches.json",self.receipts)
