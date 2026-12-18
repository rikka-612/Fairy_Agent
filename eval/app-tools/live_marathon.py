"""Real-time Live tests. Scheduler, Director and desktop worker have separate lifetimes.
Only synthetic, explicitly bound test windows. No task-specific answers enter the model.
"""
import argparse
from pathlib import Path
import json
import os
import queue
import subprocess
import sys
import threading
import time
import traceback


def encoded(value):
    return json.dumps(value, ensure_ascii=False, separators=(",", ":"))


def router(folder, opening=False):
    from director_cases import ROOT, predict, terra
    from live_routing import requests, Cancellable
    if not opening:
        terra.MODEL, terra.EFFORT = "gpt-6-luna", "low"
    live = ROOT / "app/src-tauri/src/live"
    system = (live / ("opening.txt" if opening else "director.txt")).read_text(encoding="utf8")
    check = (live / "confirm.txt").read_text(encoding="utf8")
    worker = Cancellable(folder)
    print("ready", flush=True)
    try:
        for req, worker.cancelled in requests():
            info = []
            try:
                data = req["input"]
                terra.INSTRUCTIONS = system+("\n"+check if not opening and data.get("context",data).get("preview") else "")
                for i in range(2):
                    worker.measure()
                    plan = predict(worker, data)
                    worker.mark("parsed")
                    info.append(dict(elapsed_ms=worker.times, usage=worker.usage))
                    if opening or i or not plan.get("inspect") or not req.get("observations"):
                        break
                    data = dict(request=data, inspect=plan["inspect"], observations=req["observations"])
                print(encoded(dict(plan=plan, calls=info)), flush=True)
            except Exception as e:
                if worker.cancelled.is_set():
                    info.append(dict(elapsed_ms=worker.times, usage=worker.usage))
                    print(encoded(dict(plan=None, calls=info, interrupted=worker.interrupted)), flush=True)
                else:
                    print(encoded(dict(plan=None, calls=info, error=str(e)[:190])), flush=True)
    finally:
        worker.close()


if __name__ == "__main__" and sys.argv[1] in ("router","opening"):
    router(Path(sys.argv[2]), sys.argv[1]=="opening")
    raise SystemExit(0)

import suite
from live_workflows import configure
from suite import VerifiedPlanner, Pool, NATIVE, run, save, load, terra
from live_planner import LivePlanner as DeltaPlanner
from live_desks import Desk
from live_stories import STORIES

CREATE = subprocess.CREATE_NO_WINDOW
READ = {"finish","wait","note","observe","read_text","list_windows","verify_state"}
SCOPE = ("仅限当前绑定的测试窗口和工作副本。禁止脚本、剪贴板、终端、其他程序、外部服务和实际发送。"
         "遇到无法完成的要求，如实说明缺口。")


def pipe(args, root):
    return subprocess.Popen(args, cwd=root, text=True, encoding="utf-8", stdin=subprocess.PIPE,
                            stdout=subprocess.PIPE, creationflags=CREATE)


def send(proc, data):
    proc.stdin.write(encoded(data) + "\n")
    proc.stdin.flush()


class Session:
    def __init__(self, exe, name, folder):
        self.exe, self.name, self.root = exe, name, folder
        folder.mkdir(exist_ok=False, parents=True)
        self.timeline = (folder/"events.jsonl").open("w", encoding="utf8", buffering=1)
        self.lock = threading.Condition(threading.RLock())
        self.origin = time.monotonic()
        self.index = self.nonce = 0
        self.actor = self.route = self.pool = self.desk = None
        self.openings = []
        self.pending_jobs = {}
        self.opening_locks = []
        self.refresh_timer = None
        self.latest_request = None
        self.sent_request = None
        self.state = {}
        self.requests, self.runs = queue.Queue(), queue.Queue()
        self.background = []
        self.events = []
        self.done = False
        self.fault = None
        self.active = None
        self.pending = []
        self.last_emit = 0

    def now(self):
        return round(time.monotonic() - self.origin, 3)

    def log(self, tag, **fields):
        with self.lock:
            row = dict(t=self.now(), tag=tag, **fields)
            self.timeline.write(encoded(row)+"\n")
            self.events.append(row)
            if tag in ("say","start","complete","close","fatal","prepared","manual","skip","setup_error","ready"):
                print(time.strftime("%H:%M:%S"), self.name, encoded(row)[:280], flush=True)
            self.lock.notify_all()
            return row

    def begin(self):
        self.desk = Desk(self.root, self.name, self.log)
        self.desk.prepare()
        self.pool = Pool(self.root/"lanes")
        self.pool.start()
        VerifiedPlanner.pool = self.pool
        self.route = pipe([sys.executable,"-B","-u",str(Path(__file__).resolve()),"router",str(self.root/"director")],self.root)
        if self.route.stdout.readline().strip() != "ready":
            raise RuntimeError("Director transport unavailable")
        if os.environ.get("FAIRY_LIVE_PARALLEL")=="1":
            width=3 if os.environ.get("FAIRY_LIVE_CANDIDATES")=="3" else 1
            for lane in range(width):
                worker=pipe([sys.executable,"-B","-u",str(Path(__file__).resolve()),"opening",str(self.root/f"opening-{lane}")],self.root)
                self.openings.append(worker)
                self.opening_locks.append(threading.Lock())
            for worker in self.openings:
                if worker.stdout.readline().strip()!="ready":
                    raise RuntimeError("Planner preview transport unavailable")
        self.actor = pipe([str(self.exe),"--exact","live::tests::model_dialogue","--ignored","--nocapture"],self.root)
        self.log("prepared", files=self.desk.describe(),sha=suite.sha(self.exe))
        self.origin = time.monotonic()
        self.event(foreground=self.desk.first)
        self.log("ready", session=self.state["view"]["session"], director="gpt-6-luna/low",
                 planner=f"{terra.MODEL}/{terra.EFFORT}", foreground=self.desk.first)
        for q, fn in ((self.requests, self.direct), (self.runs, self.execute)):
            thread = threading.Thread(target=self.work, args=(q,fn),daemon=True)
            self.background.append(thread)
            thread.start()

    def work(self, q, fn):
        import pythoncom
        pythoncom.CoInitialize()
        try:
            while (item := q.get()) is not None:
                fn(*item)
        except BaseException:
            self.fault = traceback.format_exc()
            self.log("fatal", error=self.fault)
        finally:
            pythoncom.CoUninitialize()

    def event(self, **ev):
        with self.lock:
            if self.done:
                return
            send(self.actor, dict(ev, live_payload=True))
            while line := self.actor.stdout.readline():
                if "LIVE_JSON " in line:
                    self.state = json.loads(line.split("LIVE_JSON ",1)[1])
                    break
            else:
                raise RuntimeError("Rust Live session ended unexpectedly")
            state = self.state
            if state.get("closed"):
                self.done = True
                self.log("close", closed=True)
                return
            view = state["view"]
            if view["session"]!=1:
                raise RuntimeError("session was restarted")
            if not any(k in ev for k in ("begin_step","end_step")):
                self.log("view", source=next(iter(ev),"poll"), data=view,
                         stopped=state["stopped"], dispatch=state["dispatch_ready"])
            self.lock.notify_all()
            if ticket := state.get("refresh"):
                if self.refresh_timer:
                    self.refresh_timer.cancel()
                self.refresh_timer = threading.Timer(ticket["delay_ms"]/1000, self.wake, args=(ticket,))
                self.refresh_timer.daemon = True
                self.refresh_timer.start()
            if state.get("request"):
                req = state["request"]
                previous = req.pop("replaces", None)
                if previous is not None:
                    if previous != self.latest_request:
                        raise RuntimeError("mismatched replacement")
                    self.log("superseded", previous=previous, request=req["id"], seq=self.index)
                    if previous == self.sent_request:
                        send(self.route, {"cancel":previous})
                    for proc in self.openings:
                        send(proc, {"cancel":previous})
                self.latest_request = req["id"]
                context = req["input"].get("context", req["input"])
                size = len(req["input"].get("messages") or [req["input"]["message"]])-context.get("replayed",0)
                seq = self.pending[:size]
                if len(seq)!=size: raise RuntimeError("model request lost a turn")
                context["browsers"] = self.desk.browser_context()
                pin=req.pop("pin",None)
                if "preview" in context:
                    active=self.desk.foreground()
                    if not active or pin!=list(self.desk.windows[active].bound[active]):
                        del context["preview"]
                self.requests.put((seq,req))
            current = next((j for j in view["tasks"] if j["id"]==view["current"]),None)
            if current and current["phase"]=="approval":
                # Authorize only the isolated test window. Unknown apps have no route to the desktop.
                self.log("approval", task=current["id"], app=current["app"],
                         fixture=self.desk.match(current["app"]))
                self.event(approve=current["id"])
                return
            key = state.get("run_key")
            if key and key != self.active:
                self.active = key
                job = next(j for j in view["tasks"] if j["id"]==view["executing"])
                self.nonce += 1
                self.runs.put((self.nonce,key,job,state["goal"],state.get("contract")))

    def wake(self, ticket):
        try:
            with self.lock:
                if not self.done and self.latest_request == ticket["id"]:
                    self.event(refresh=ticket)
        except BaseException:
            self.fault = traceback.format_exc()
            self.log("fatal", error=self.fault)

    def say(self, message, planned, trigger):
        with self.lock:
            self.index += 1
            self.pending.append(self.index)
            self.log("say", seq=self.index, text=message, offset=planned, trigger=trigger,
                     running=self.state.get("run_key"), queued=self.state["view"]["pending"])
            active = self.desk.foreground()
            current = next((j for j in self.state["view"]["tasks"] if j["id"]==self.state["view"]["current"]),None)
            self.event(message=message,active_app=active,
                       active_target=self.desk.windows[active].bound[active] if active else None,
                       same_window=bool(current and active and active==self.desk.match(current["app"])))

    def speculative(self,seq,req,lane,started,results):
        try:
            worker=self.openings[lane]
            with self.opening_locks[lane]:
                with self.lock:
                    if self.done or self.latest_request != req["id"]:
                        return
                    send(worker,req)
                item=json.loads(worker.stdout.readline())
            args=(item.get("plan") or {}).get("args")
            if not isinstance(args,dict) or not args:args=None
        except Exception as e:
            item,args={"error":type(e).__name__},None
        elapsed=round(self.now()-started,3)
        results.put((lane,args,elapsed))
        self.log("draft_result",seq=seq,lane=lane,elapsed=elapsed,proposed=args is not None,
                 calls=item.get("calls",[]),error=item.get("error"),interrupted=item.get("interrupted",False))

    def direct(self,seq,req):
        with self.lock:
            if self.done or self.latest_request != req["id"]:
                return
            start=self.now()
            results=queue.Queue()
            count=0
            context = req["input"].get("context", req["input"])
            if "preview" in context:
                for lane in range(len(self.openings)):
                    worker=threading.Thread(target=self.speculative,args=(seq[-1],req,lane,start,results),daemon=True)
                    self.pending_jobs[lane]=worker
                    worker.start()
                    count+=1
                if not count:del context["preview"]
            self.log("routing",seq=seq[-1],batch=seq,request=req)
            self.sent_request=req["id"]
            send(self.route,req)
        response=self.route.stdout.readline()
        if not response:raise RuntimeError("Director transport ended unexpectedly")
        out=json.loads(response)
        draft=None
        if count and self.latest_request == req["id"]:
            confirm=(out.get("plan") or {}).get("confirm_args")
            valid=isinstance(confirm,dict) and bool(confirm)
            deadline=time.monotonic()+(.12 if valid else 0)
            settled=offered=0
            winner=None
            elapsed=None
            while settled<count:
                try:lane,proposal,elapsed=results.get(timeout=max(0,deadline-time.monotonic()))
                except queue.Empty:break
                settled+=1
                if proposal is None:continue
                offered+=1
                if valid and json.dumps(proposal,sort_keys=True)==json.dumps(confirm,sort_keys=True):
                    winner,draft=lane,proposal
                    break
            self.log("parallel",seq=seq[-1],width=count,settled=settled,confirmed=valid,
                offered=offered,equal=draft is not None,winner=winner,elapsed=elapsed)
        with self.lock:
            if self.done: return
            self.sent_request=None
            if self.latest_request != req["id"]:
                self.log("discarded",seq=seq[-1],batch=seq,latency=round(self.now()-start,3),
                         calls=out.get("calls",[]),interrupted=out.get("interrupted",False))
                return
            if self.refresh_timer:self.refresh_timer.cancel()
            self.latest_request=None
            if self.pending[:len(seq)] != seq:
                raise RuntimeError("decision lost or reordered speech")
            del self.pending[:len(seq)]
            self.log("decision",seq=seq[-1],batch=seq,latency=round(self.now()-start,3), **out)
            self.event(decision_id=req["id"], decision=out["plan"],draft=draft)

    def ready(self, key):
        with self.lock:
            while not self.done and self.state.get("run_key")==key and not self.state["stopped"]:
                if self.state["dispatch_ready"]:
                    return True
                if self.fault: return False
                self.lock.wait(1)
        return False

    def gated(self, p, key, item, app):
        with self.lock:
            if not self.ready(key):
                self.log("blocked",key=key,app=app, tool=item["name"], stage=item["stage"])
                raise InterruptedError("superseded before dispatch")
            self.desk.check(app)
            if item["stage"]=="ready":
                self.event(begin_step=item["label"], invalidate=item["invalidate"])
                self.log("dispatch",key=key,app=app,tool=item["name"],index=self.index,
                         mutating=item["name"] not in READ,pending=self.state["view"]["pending"])
            p.stdin.write(b"proceed\n")
            p.stdin.flush()

    def native(self, key, root, spec, engine, app):
        q = queue.Queue()
        def pump():
            for line in p.stdout:
                q.put(line)
            q.put(None)
        end = time.monotonic()+spec["timeout_s"]+30
        with (root/"native.err").open("wb") as err, (root/"console.log").open("wb") as console:
            p = subprocess.Popen([str(self.exe),"--exact",run.TEST,"--ignored","--nocapture","--test-threads=1"],
                cwd=root,env={**os.environ,"FAIRY_WIN11_SPEC":str(root/"spec.json")},
                stdin=subprocess.PIPE,stdout=subprocess.PIPE,stderr=err,creationflags=CREATE)
            threading.Thread(target=pump, daemon=True).start()
            try:
                while True:
                    raw = q.get(timeout=max(.05,end-time.monotonic()))
                    if raw is None: break
                    if b"FAIRY_LIVE_GATE " in raw:
                        self.gated(p,key,json.loads(raw.split(b"FAIRY_LIVE_GATE ",1)[1]),app)
                    elif b"FAIRY_LIVE_CANDIDATE " in raw:
                        self.log("candidate",key=key,**json.loads(raw.split(b"FAIRY_LIVE_CANDIDATE ",1)[1]))
                    elif b"FAIRY_LIVE_RECEIPT " in raw:
                        item = json.loads(raw.split(b"FAIRY_LIVE_RECEIPT ",1)[1])
                        with self.lock:
                            self.log("receipt",key=key,app=app,**{k:v for k,v in item.items() if k not in ("frame","source")})
                            self.event(end_step=item["ok"],frame=item.get("frame"),native_source=item.get("source"))
                    elif b"FAIRY_MODEL " in raw:
                        req = json.loads(raw.split(b"FAIRY_MODEL ",1)[1])
                        if not self.ready(key):
                            raise InterruptedError("user changed the task")
                        self.desk.check(app)
                        t = self.now()
                        self.log("planning",key=key,n=req["round"],app=app)
                        calls = run.unpack(engine.predict(run.scoped_view(req,spec),min(75,max(1,end-time.monotonic()))))
                        self.log("proposed",key=key,n=req["round"],seconds=round(self.now()-t,3),tools=[c["name"] for c in calls])
                        with self.lock:
                            if not self.ready(key):
                                self.log("blocked",key=key,app=app,tool=[c["name"] for c in calls],stage="prediction")
                                raise InterruptedError("stale prediction")
                            self.desk.check_calls(app,calls)
                            p.stdin.write((encoded(dict(round=req["round"],calls=calls))+"\n").encode())
                            p.stdin.flush()
                    else:
                        console.write(raw)
                        console.flush()
                if p.wait(timeout=6):
                    raise RuntimeError("native worker failed: "+(root/"native.err").read_text(encoding="utf8",errors="replace")[-250:])
                return load(root/"metrics.json")
            finally:
                if p.poll() is None:
                    p.stdin.close()
                    try: p.wait(timeout=16)
                    except subprocess.TimeoutExpired:
                        p.terminate()
                        p.wait(timeout=8)
                p.stdout.close()

    def execute(self, num, key, job, goal, contract=None):
        label = self.desk.match(job["app"])
        folder = self.root/("run-%03d" % num)
        folder.mkdir()
        engine = None
        result = {}
        status = "failed"
        error = ""
        start = self.now()
        self.log("start",key=key,run=num,app=label,task=job["id"],goal=goal)
        try:
            if not self.ready(key): raise InterruptedError("changed while waiting")
            if not label: raise ValueError("未提供该应用的测试窗口")
            self.desk.check(label)
            fixture = self.desk.windows[label]
            pid, hwnd = fixture.bound[label]
            spec = dict(task_id=1 if label=="Explorer" else 77,goal=goal+"\n"+SCOPE,
                        transport="codex-stdio",allow_script=False,save_paths=[],
                        out_json=str(folder/"metrics.json"),out_csv=str(folder/"steps.csv"),
                        max_rounds=10,max_steps=30,timeout_s=150, allowed_apps=[label],pinned_pids={label:pid},
                        fixture_windows=[dict(pid=pid,id=hwnd)],opened_documents=fixture.allowed,
                        live_visible=True,live_timeline=True,contract=contract,
                        live_discover=getattr(self,"discover",False) and label in ("Word","PowerPoint","Excel","Explorer"))
            if contract and contract.get("opening"):
                proposal=contract["opening"]
                self.desk.check_calls(label,[dict(name=proposal["name"],arguments=proposal["args"])])
            save(folder/"spec.json",spec)
            engine = DeltaPlanner(folder/"transport")
            engine.start()
            result = self.native(key,folder,spec,engine,label)
            if result.get("finished_cleanly"): status="ok"
        except InterruptedError as e:
            status,error = "interrupted",str(e)
        except Exception as e:
            error = str(e)[:300]
            (folder/"error.log").write_text(traceback.format_exc(),encoding="utf8")
        finally:
            if engine is not None:
                try: engine.close()
                except Exception: error = error or traceback.format_exc()[-200:]
        with self.lock:
            stale = self.done or self.state.get("stopped") or self.state.get("run_key")!=key
            summary = result.get("summary") or error or "执行器未报告完成"
            self.log("complete",key=key,run=num,app=label,status=status,stale=stale,
                     elapsed=round(self.now()-start,3),summary=summary,usage=engine.usage if engine else {})
            if not self.done and self.state.get("run_key")==key:
                self.event(**{("finish" if status=="ok" else "failed"):summary})

    def wait_until(self, deadline):
        with self.lock:
            while self.now()<deadline and not self.fault:
                self.lock.wait(min(2,deadline-self.now()))
            if self.fault: raise RuntimeError(self.fault)

    def schedule(self):
        last = 0
        for step in STORIES[self.name]:
            offset, text, *parts = step
            self.wait_until(offset)
            cond = parts[0] if parts else ""
            if cond:
                # Triggers are anchored to a real observed event, bounded by the next input window.
                with self.lock:
                    deadline = offset+parts[1]
                    while self.now()<deadline:
                        if cond=="idle" and self.state["view"]["activity"]=="waiting": break
                        if cond=="plan" and any(r["tag"]=="planning" and r["t"]>=last and r["n"]>=2 for r in self.events[-70:]): break
                        if cond=="written" and any(r["tag"]=="receipt" and r["t"]>=last and r["name"] not in READ and r["ok"] for r in self.events[-70:]): break
                        self.lock.wait(.1)
            if text.startswith("@"):
                self.action(text[1:])
            else:
                self.say(text,offset,cond)
                last = self.now()
        self.wait_until(max(1200,STORIES[self.name][-1][0]+15))
        with self.lock:
            deadline = self.now()+150
            while self.state["view"]["activity"]!="waiting" and self.now()<deadline:
                self.lock.wait(.5)

    def action(self, what):
        with self.lock:
            if what.startswith("check "):
                self.log("checkpoint",label=what[6:],state=self.desk.snapshot(),
                         activity=self.state["view"]["activity"],session=self.state["view"]["session"])
            else:
                if self.state["view"]["activity"]!="waiting":
                    self.log("skip",reason="busy during scheduled handoff",action=what)
                else:
                    try: self.log("manual",action=what,result=self.desk.manual(what))
                    except Exception as e: self.log("skip",action=what,reason=str(e)[:160])

    def close(self):
        with self.lock:
            if self.refresh_timer:self.refresh_timer.cancel()
            if self.actor and self.actor.poll() is None and self.state:
                self.log("last",state=self.state["view"])
                self.event(close=True)
            else: self.done = True
            self.lock.notify_all()
        for q in (self.requests,self.runs): q.put(None)
        for t in self.background: t.join(100)
        for worker in self.pending_jobs.values():worker.join(35)
        for proc in (self.actor,self.route,*self.openings):
            if proc is not None and proc.poll() is None:
                proc.stdin.close()
                try: proc.wait(timeout=15)
                except subprocess.TimeoutExpired: proc.terminate()
        if self.pool: self.pool.close()
        if self.desk:
            try: save(self.root/"artifacts.json",self.desk.snapshot())
            finally: self.desk.release()
        self.timeline.close()


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("exe",type=Path)
    ap.add_argument("folder",type=Path)
    ap.add_argument("name",choices=list(STORIES))
    args = ap.parse_args()
    configure()
    NATIVE.update({"folder_copy","folder_organize","slides_update","illustrator_update","photoshop_update"})
    live = Session(args.exe.resolve(strict=True),args.name,args.folder.resolve())
    try:
        live.begin()
        live.schedule()
    except BaseException:
        live.log("fatal",error=traceback.format_exc())
        raise
    finally:
        live.close()


if __name__ == "__main__":
    main()
