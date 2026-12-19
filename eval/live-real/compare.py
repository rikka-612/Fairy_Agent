"""Summarize independent checks, raw timings and pairwise results without exporting user data."""
import argparse
import csv
import json
from pathlib import Path
from statistics import median

from assess import assess, read


def summarize(folder, cards, logo, reviews):
    outcomes = assess(folder, logo)
    rows = {}
    for case in cards:
        key = case["id"]
        score = outcomes.get(key)
        if not score:
            rows[key] = {"status": "unmeasured"}
            continue
        manual = reviews.get(key)
        passed = score["checks"] and manual is True
        done = passed and score["exec_ok"]
        m = read(folder / key / "metrics.json")
        rows[key] = {
            "ms": score["ms"], "limit_ms": case["timeout"] * 1000,
            "inputs_ms": m["inputs_ms"], "calls": score["calls"], "director": m["director"],
            "last_tool_ms": m["tools"][-1][0] if m["tools"] else None,
            "tools": score["tools"], "failed_steps": score["failed_steps"],
            "observations": sum(tool == "observe" for _, tool, _ in m["tools"]),
            "commands": sum(tool == "run_command" for _, tool, _ in m["tools"]),
            "file_checks": sum(tool == "inspect_files" for _, tool, _ in m["tools"]),
            "batch_lengths": m.get("proposed_batch_lengths"),
            "batch_steps": m.get("dispatched_batch_tools"),
            "skipped": m.get("skipped"),
            "execution": "deadline" if m["timeout"] else "ok" if score["exec_ok"] else "incomplete",
            "checks": score["checks"], "review": manual, "delivered": passed,
            "status": ("pending_review" if manual is None and score["checks"] else
                       "passed" if done else "delivered_only" if passed else "failed"),
        }
    stats = {"tasks": len(rows), "measured": len(outcomes.keys() & rows.keys())}
    if not any(r["status"] in ("unmeasured", "pending_review") for r in rows.values()):
        stats.update(
            delivered=sum(r["delivered"] for r in rows.values()),
            passed=sum(r["status"] == "passed" for r in rows.values()),
            median_ms=median(r["ms"] for r in rows.values()),
            total_ms=sum(r["ms"] for r in rows.values()),
            charged_ms=sum(r["ms"] if r["status"] == "passed" else r["limit_ms"] for r in rows.values()),
            calls=sum(r["calls"] for r in rows.values()),
            director=sum(r["director"] for r in rows.values()),
            tools=sum(r["tools"] for r in rows.values()),
            failed_steps=sum(r["failed_steps"] for r in rows.values()),
            false_successes=sum(r["execution"] == "ok" and not r["delivered"] for r in rows.values()),
        )
    return dict(summary=stats, tasks=rows)


def compare(a, b):
    common = [k for k in a if a[k]["status"] == b[k]["status"] == "passed"]
    if not common:
        return {"common": common}
    old = [a[k]["ms"] for k in common]
    new = [b[k]["ms"] for k in common]
    return dict(common=common, baseline_ms=sum(old), candidate_ms=sum(new),
                faster=sum(x > y for x, y in zip(old, new)),
                median_delta_ms=median(y - x for x, y in zip(old, new)),
                median_change_percent=round(median((y/x - 1)*100 for x, y in zip(old, new)), 1))


def export_measurements(path, runs):
    """Only publish timings and counts. Never export user files or response contents."""
    with path.open("w", newline="", encoding="utf-8") as f:
        out = csv.writer(f, lineterminator="\n")
        out.writerow(["version", "case", "ms", "limit_ms", "second_input_ms",
                      "execution", "evidence", "review", "complete", "model_calls",
                      "director", "tool_receipts", "failed_tools", "last_tool_ms"])
        for name, run in runs.items():
            for key, task in run["tasks"].items():
                if task["status"] == "unmeasured":
                    out.writerow([name, key, "", "", "", "unmeasured"] + [""] * 8)
                    continue
                inputs = task["inputs_ms"]
                out.writerow([name, key, task["ms"], task["limit_ms"],
                              inputs[1] if len(inputs) > 1 else "", task["execution"],
                              int(task["checks"]), "" if task["review"] is None else int(task["review"]),
                              int(task["status"] == "passed"), task["calls"], task["director"],
                              task["tools"], task["failed_steps"], task["last_tool_ms"]])


def export_tool_usage(path, runs):
    """Keep missing counters blank for earlier runs without batch tracking."""
    with path.open("w", newline="", encoding="utf-8") as f:
        out = csv.writer(f, lineterminator="\n")
        out.writerow(["version", "case", "model_calls", "observe", "run_command", "inspect_files",
                      "proposed_batches", "proposed_steps", "dispatched_cross_tool_steps", "skipped"])
        for name, run in runs.items():
            for key, task in run["tasks"].items():
                if task["status"] == "unmeasured":
                    out.writerow([name, key] + [""] * 8)
                    continue
                proposals = task["batch_lengths"]
                steps = task["batch_steps"]
                out.writerow([name, key, task["calls"], task["observations"], task["commands"],
                              task["file_checks"], len(proposals) if proposals is not None else "",
                              sum(proposals) if proposals is not None else "",
                              len(steps) if steps is not None else "", task["skipped"]])


if __name__ == "__main__":
    cli = argparse.ArgumentParser(description=__doc__)
    cli.add_argument("runs", type=Path, nargs="+", help="first directory is baseline")
    cli.add_argument("--logo", type=Path)
    cli.add_argument("--review", type=Path, help="JSON mapping run directory names to task IDs and booleans")
    cli.add_argument("--out", type=Path)
    cli.add_argument("--csv", type=Path, help="Export per-case counts and timings without local paths")
    cli.add_argument("--tools-csv", type=Path, help="Export tool counts, excluding arguments and results")
    args = cli.parse_args()
    cards = sum([read(Path(__file__).with_name(n)) for n in ("cases.json", "adobe.json")], [])
    reviews = read(args.review) if args.review else {}
    runs = {}
    for run in args.runs:
        if run.name in runs:
            cli.error("Use a unique directory name per run")
        result = summarize(run, cards, args.logo, reviews.get(run.name, {}))
        if runs:
            result["paired"] = compare(next(iter(runs.values()))["tasks"], result["tasks"])
        runs[run.name] = result
        print(run.name, result["summary"], result.get("paired", ""))
    if args.out:
        args.out.write_text(json.dumps(runs, ensure_ascii=False, indent=2)+"\n", encoding="utf-8")
    if args.csv:
        export_measurements(args.csv, runs)
    if args.tools_csv:
        export_tool_usage(args.tools_csv, runs)
