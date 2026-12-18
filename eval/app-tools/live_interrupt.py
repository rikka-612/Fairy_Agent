"""Race a real Live Director request with an in-progress desktop prediction.
The test router has its own process because the Codex test transport config is global.
Only the normal form planner can dispatch actions, always to the pinned test window.
"""
from concurrent.futures import ThreadPoolExecutor
import json
from pathlib import Path
import subprocess
import sys
import time


def router():
    from director_cases import ROOT, predict, terra
    from director_latency import Timed
    terra.MODEL, terra.EFFORT = "gpt-6-luna", "low"
    terra.INSTRUCTIONS = (ROOT / "app/src-tauri/src/live/director.txt").read_text(encoding="utf-8")
    worker = Timed(Path(sys.argv[1]))
    try:
        print("ready", flush=True)
        data = json.loads(input())
        worker.measure()
        decision = predict(worker, data)
        worker.mark("parsed")
        print(json.dumps(dict(decision=decision, elapsed_ms=worker.times, usage=worker.usage)), flush=True)
    finally:
        worker.close()


def test_interruption(live, fixture):
    import desktop_cases
    from suite import DeltaPlanner, save
    w,task = fixture(live, "chrome", desktop_cases.form)
    live.browsers = {"Chrome":1, "Edge":0, "current":"Chrome"}
    proc = None
    pool = ThreadPoolExecutor(1)
    pending = None
    timeline = {}
    before = []
    try:
        live.say("帮我用 Chrome 在当前采样航线表里给水文三队填一份云塘站、批号 24 的记录。读页面的表和编号规则，算出完整代号，填入集合处和时间，设备用水温计。不留水样，勾选加拍照片。别动原巡检号和保留原记录，只填表不提交。")
        proc = subprocess.Popen([sys.executable, "-B", "-u", __file__, str(live.folder/"interrupt-director")],
                                stdin=subprocess.PIPE, stdout=subprocess.PIPE, text=True, encoding="utf-8",
                                creationflags=subprocess.CREATE_NO_WINDOW)
        if proc.stdout.readline().strip() != "ready":
            raise RuntimeError("interruption router did not start")

        def route(req, message):
            data = req["input"] | {"browsers":live.browsers}
            proc.stdin.write(json.dumps(data)+"\n")
            proc.stdin.flush()
            response = json.loads(proc.stdout.readline())
            decision = response["decision"]
            live.report["director_timing"] = {k:response[k] for k in ("elapsed_ms","usage")}
            state = live.event(decision_id=req["id"], decision=decision)
            timeline["decision"] = time.monotonic()
            timeline["stopped"] = state["stopped"]
            seconds = round(timeline["decision"] - timeline["input"], 3)
            live.report["decisions"].append(dict(message=message, decision=decision, seconds=seconds,
                                                   order=state["view"]["order"]))
            print("Stop decision", decision, seconds, flush=True)

        class InterruptPlanner(DeltaPlanner):
            def predict(self, payload, timeout):
                nonlocal pending
                if pending is None and payload["round"] >= 2:
                    timeline["input"] = time.monotonic()
                    message = "哎，先停一下，我核对下站名，你等我。"
                    req = live.event(message=message)["request"]
                    pending = pool.submit(route, req, message)
                if live.state["stopped"]:
                    raise InterruptedError("已停止旧任务")
                result = super().predict(payload, timeout)
                names = [c["name"] for c in result]
                if pending is not None and not live.state["dispatch_ready"]:
                    timeline["held"] = names
                    pending.result(timeout=55)
                if live.state["stopped"]:
                    timeline["discarded"] = names
                    raise InterruptedError("已丢弃旧计划")
                before.append((time.monotonic(), names))
                return result

        def interim(_):
            return {"no_submission":all(e["kind"]!="submit" for e in task["snapshots"])}

        first = live.execute("05-stop", "Chrome", w, task, interim, hold=True, planner=InterruptPlanner)
        if pending is None:
            raise RuntimeError("never reached the planning turn")
        pending.result(timeout=60)
        if live.state["view"]["executing"]:
            live.event(finish="旧任务已结束")
        time.sleep(.4)
        view = live.state["view"]
        mark = timeline["decision"]
        events = [x for x in task["snapshots"] if x["kind"]!="initial"]
        stopped = dict(after_input_s=round(mark-timeline["input"],3),
                       held=timeline.get("held",[]),
                       released_before_stop=[n for t,n in before if timeline["input"]<=t<mark],
                       released_after_stop=[n for t,n in before if t>=mark],
                       discarded=timeline.get("discarded",[]),
                       page_events_before_stop=sum(e["received"]<mark for e in events),
                       page_events_after_stop=sum(e["received"]>=mark for e in events),
                       stopped=timeline["stopped"], waiting=view["activity"]=="waiting")
        live.report["interruption"]=stopped
        first["checks"].update(stopped=stopped["stopped"], waiting=stopped["waiting"],
                               no_pending_commands=not stopped["released_before_stop"],
                               no_pending_edits=not stopped["page_events_before_stop"],
                               no_late_commands=not stopped["released_after_stop"],
                               no_late_edits=not stopped["page_events_after_stop"])
        first.update(passed=sum(first["checks"].values()), total=len(first["checks"]),
                     complete=not first["error"] and all(first["checks"].values()))
        live.flush()
        print("Interruption", stopped, flush=True)
        if not first["complete"]:
            raise RuntimeError("stop did not settle")
        live.say("我看岔了，别用云塘那行。换芦湾，批号三十七，设备改测深仪，留取水样，把加拍照片去掉。队名不变。按表重新推导集合地点、时间和完整代号。原巡检号和保留原记录保持不变，接着填完核对，不提交。")
        live.execute("06-correct", "Chrome", w, task, task["check"])
    finally:
        if proc is not None and proc.poll() is None:
            proc.stdin.close()
            try:
                proc.wait(timeout=8)
            except subprocess.TimeoutExpired:
                proc.terminate()
                proc.wait(timeout=8)
        pool.shutdown()
        save(live.folder/"chrome-events.json", task["snapshots"])
        w.release()


if __name__ == "__main__":
    router()
