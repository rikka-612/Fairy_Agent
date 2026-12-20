"""Summarize local Live traces. No prompts, command lines or window text in output."""
import argparse
import json
from collections import Counter
from pathlib import Path


def review(lines, pid):
    active, report = {}, []
    for line in lines:
        try:
            row = json.loads(line)
        except ValueError:
            continue
        if not row.get("run") or pid is not None and row.get("pid") != pid:
            continue
        key = row["pid"], row["run"]
        fields = row["fields"]
        event = row["event"]
        run = active.setdefault(key, dict(run=row["run"], pid=row["pid"], calls=0,
                                          operations=[], recovery=[], scripts=[],
                                          requests=0, planned_batches=0, resumed_batches=0,
                                          dropped_batches=0, conditional_finish=False,
                                          deferred=[], model_ms=0, finish_only_ms=0, observe_ms=0))
        if event == "executor_model_started":
            run["calls"] += 1
            run["awaiting_model"] = True
        elif event == "model_request_sent":
            run["requests"] += 1
        elif event == "model_stream_finished":
            run["model_ms"] += fields["duration_ms"]
            if fields.get("finish_only"):
                run["finish_only_ms"] += fields["duration_ms"]
        elif event == "batch_resumed":
            run["resumed_batches"] += 1
        elif event == "batch_discarded":
            run["dropped_batches"] += 1
        elif event == "finish_reported":
            run["conditional_finish"] = fields.get("conditional", False)
        elif event == "conditional_finish_deferred":
            run["deferred"].append(fields["reason"])
        elif event == "tool_recommendations":
            run["top"] = fields["tools"]
        elif event == "executor_round":
            run["available"] = fields.get("available_tools", [])
        elif event == "executor_round_result" and run.pop("awaiting_model", False):
            # A resumed batch and an automatic observation are local rounds.
            run["planned_batches"] += sum(c["tool"] == "run_steps"
                for c in fields.get("calls", []))
        elif event == "tool_result":
            tool = fields["tool"]
            if tool == "observe":
                run["observe_ms"] += fields["duration_ms"]
            if tool in {"observe", "finish", "update_plan", "run_steps"}:
                continue
            if tool == "run_command":
                previous = run["operations"][-1] if run["operations"] else {}
                run["scripts"].append(dict(after=previous.get("tool"), after_failure=previous.get("ok") is False,
                                           offered=run.get("available", []), suggested=run.get("top", [])))
            run["operations"].append(dict(tool=tool, ok=fields["ok"], ms=fields["duration_ms"],
                                           request=run["calls"], recommended=tool in run.get("top", [])))
            if not fields["ok"]:
                run["recovery"].append(dict(tool=tool, start=run["calls"]))
        if event == "run_finished" or (event == "tool_result" and fields["ok"]):
            for item in run["recovery"]:
                if "start" in item:
                    item["rounds"] = run["calls"] - item.pop("start")
                    item["recovered"] = event != "run_finished"
        if event == "run_finished":
            run.pop("awaiting_model", None)
            run.pop("available", None)
            run.pop("top", None)
            ops = run["operations"]
            run.update(first=ops[0]["tool"] if ops else None, duration_ms=fields["duration_ms"],
                       executor_ok=fields["ok"], receipts_per_call=round(len(ops)/max(1, run["calls"]), 2))
            report.append(active.pop(key))
    return dict(runs=report, incomplete=len(active), script_after=Counter(
        s["after"] or "(first)" for r in report for s in r["scripts"]))


if __name__ == "__main__":
    p = argparse.ArgumentParser(description=__doc__)
    p.add_argument("traces", nargs="+", type=Path, help="oldest file first")
    p.add_argument("--pid", type=int)
    args = p.parse_args()
    def read():
        for path in args.traces:
            with path.open("rb") as f:
                yield from f
    print(json.dumps(review(read(), args.pid), ensure_ascii=False, indent=2))
