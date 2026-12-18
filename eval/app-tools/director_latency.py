"""Measure the tool-free Live benchmark transport with the same synthetic utterance.
Reports local wall times, not provider queue or GPU times. No prompt is logged.
"""
import argparse
import hashlib
import json
from pathlib import Path
from time import monotonic
from director_cases import ROOT, DirectorTransport, predict, terra


class Timed(DirectorTransport):
    def measure(self):
        self.start_time = monotonic()
        self.times = {}
        self.ready = False
        self.usage = {}
        self.mark("start")

    def mark(self, name):
        self.times.setdefault(name, round(1000 * (monotonic() - self.start_time)))

    def start(self):
        if not self.ready:
            super().start()
        self.ready = False
        self.mark("thread_ready")

    def rpc(self, method, params, timeout=60):
        result = super().rpc(method, params, timeout)
        if method == "turn/start":
            self.mark("turn_accepted")
        return result

    def event(self, deadline):
        event = super().event(deadline)
        p = event.get("params", {})
        method = event.get("method")
        if p.get("threadId") and p["threadId"] == getattr(self, "thread", None):
            if method == "thread/tokenUsage/updated":
                self.usage = p["tokenUsage"]["last"]
            elif method == "item/agentMessage/delta" and p.get("delta"):
                self.mark("first_text")
            elif method == "item/started" and p["item"]["type"] == "agentMessage":
                self.mark("message_start")
            elif method == "item/completed" and p["item"]["type"] == "agentMessage":
                self.mark("first_text")
                self.mark("last_text")
            elif method == "turn/completed":
                self.mark("turn_complete")
        return event


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("trace", type=Path, help="Synthetic Live browser workflow trace.json")
    ap.add_argument("folder", type=Path)
    args = ap.parse_args()
    trace = json.loads(args.trace.read_text(encoding="utf8"))
    request = next(r["response"]["request"]["input"] for r in trace
                   if r["event"].get("message") == "哎，先停一下，我核对下站名，你等我。")
    data = request | {"browsers":{"Chrome":1,"Edge":0,"current":"Chrome"}}
    terra.MODEL, terra.EFFORT = "gpt-6-luna", "low"
    terra.INSTRUCTIONS = (ROOT/"app/src-tauri/src/live/director.txt").read_text(encoding="utf-8")
    t = monotonic()
    worker = Timed(args.folder)
    report = dict(model=terra.MODEL, effort=terra.EFFORT, app_server_init_ms=round(1000*(monotonic()-t)),
                  instructions_hash=hashlib.sha256(terra.INSTRUCTIONS.encode()).hexdigest(), samples=[])
    try:
        for mode in ("fresh_thread", "fresh_thread_on_warm_process", "preopened_empty_thread"):
            worker.measure()
            if mode == "preopened_empty_thread":
                worker.start()
                worker.measure()
                worker.ready = True
            result = predict(worker, data)
            worker.mark("parsed")
            sample = dict(mode=mode, elapsed_ms=worker.times, usage=worker.usage, paused=result.get("order")==[])
            report["samples"].append(sample)
            print(json.dumps(sample), flush=True)
            (args.folder/"latency.json").write_text(json.dumps(report, indent=2), encoding="utf8")
    finally:
        worker.close()


if __name__ == "__main__":
    main()
