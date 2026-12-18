"""Compare two real Rust sessions with fixed *synthetic* decision times.

No GUI, model, tools or actual executor. Each process gets the same timeline.
A late response deliberately attempts to retire a job. Only the final handoff
may stop the synthetic run. Usage: python live_schedule_check.py OLD NEW OUT.json
"""
import concurrent.futures
import heapq
import json
from pathlib import Path
import subprocess
import sys
import time

# Cadence is independent of the content. The active window changes only in
# the last case, which must not combine speech across two window identities.
CASES = {
    "single": (1.0, [0]),
    "fast_reply": (0.6, [0, 0.25]),
    "rapid": (4.5, [0, .17, .48, .79, 1.12, 1.36]),
    "late_correction": (4.5, [0, 2.25]),
    "extended": (4.5, [0, .4, 1.6, 2.8, 4, 5.2, 5.5]),
    "window_change": (3.0, [0, .45]),
}


def simulate(exe, name):
    delay, times = CASES[name]
    proc = subprocess.Popen([str(exe.resolve()), "--exact", "live::tests::model_dialogue",
                             "--ignored", "--nocapture"], text=True, encoding="utf-8",
                            stdin=subprocess.PIPE, stdout=subprocess.PIPE,
                            creationflags=getattr(subprocess, "CREATE_NO_WINDOW", 0))

    def event(**data):
        proc.stdin.write(json.dumps(dict(data, live_payload=True), ensure_ascii=False)+"\n")
        proc.stdin.flush()
        for line in proc.stdout:
            if "LIVE_JSON " in line:
                return json.loads(line.split("LIVE_JSON ", 1)[1])
        raise RuntimeError("Rust test process stopped")

    try:
        req = event(message="建立任务", foreground="Lab")["request"]
        first = event(decision_id=req["id"], decision={"tasks":[{"id":"+a","app":"Lab",
              "target":"样本","acceptance":["保留样本"]}],"order":["+a"]})
        assert first["run_key"] and first["view"]["executing"] == "work-1"
        queue = [(t, "input", i) for i,t in enumerate(times)]
        heapq.heapify(queue)
        start = time.monotonic()
        current = None
        stale = 0
        heard, committed, log = [], [], []
        final_at = last_at = final_request = None
        while queue:
            due, action, item = heapq.heappop(queue)
            time.sleep(max(0, start+due-time.monotonic()))
            now = time.monotonic()-start
            if action == "input":
                text = f"未处理话语 {item}"
                heard.append(text)
                last_at = now
                target = [21, 51+int(name=="window_change" and item>0)]
                state = event(message=text, active_app="Lab", active_target=target)
                ticket = state.get("refresh")
                if ticket:
                    heapq.heappush(queue, (now+ticket["delay_ms"]/1000, "refresh", ticket))
            elif action == "refresh":
                state = event(refresh=item)
            elif current != item:
                stale += 1
                state = event(decision_id=item, decision={"retire":["work-1"]})
            else:
                committed.extend(log[-1]["lines"])
                final = len(committed) == len(times)
                plan = {"order":[], "handoff":"用户操作"} if final else {"reply":"已记录"}
                state = event(decision_id=item, decision=plan)
                current = None
                if final:
                    final_request = log[-1]["sent"]
                    final_at = time.monotonic()-start
            request = state.get("request")
            if request:
                current = request["id"]
                data = request["input"]
                lines = data.get("messages") or [data["message"]]
                assert lines == heard[len(committed):], (name, "lost or duplicated input")
                sent = time.monotonic()-start
                log.append({"id":current,"sent":sent,"lines":lines})
                heapq.heappush(queue, (sent+delay, "decision", current))
            view = state["view"]
            assert view["pending"] == len(heard)-len(committed)
            assert view["tasks"][0]["phase"] != "cancelled"
            if view["pending"]:
                assert view["dispatch_held"] and not state["dispatch_ready"] and not state["stopped"]
        assert heard == committed and state["stopped"] and not state["view"]["dispatch_held"]
        assert state["view"]["tasks"][0]["phase"] == "manual"
        if name=="window_change":
            assert not stale
        assert event(close=True)["closed"]
        return dict(name=name, simulated_service_s=delay, arrivals_s=times, stale_ignored=stale,
                    queue_s=round(final_request-last_at,3), after_input_s=round(final_at-last_at,3),
                    requests=log, committed=len(committed), held=True, manual=True)
    finally:
        proc.stdin.close()
        try:
            proc.wait(timeout=8)
        except subprocess.TimeoutExpired:
            proc.terminate()
            proc.wait(timeout=5)


if __name__ == "__main__":
    old, new, path = map(Path, sys.argv[1:])
    with concurrent.futures.ThreadPoolExecutor(12) as pool:
        jobs = {name:[pool.submit(simulate, exe, name) for exe in (old,new)] for name in CASES}
        results = {k:[f.result(timeout=35) for f in pair] for k,pair in jobs.items()}
    for name, (baseline, candidate) in results.items():
        print(name, baseline["queue_s"], candidate["queue_s"], candidate["stale_ignored"])
    with path.open("x", encoding="utf8") as out:
        json.dump(results, out, ensure_ascii=False, indent=2)
