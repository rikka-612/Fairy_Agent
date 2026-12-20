"""Submit actual Live input via Fairy's debug command channel. No model or tool substitutes."""
from pathlib import Path
import json
import os
import sys
import time
import uuid

root, case_id, pid = sys.argv[1:4]
root, pid = Path(root), int(pid)
cards = Path(__file__).with_name(sys.argv[4] if len(sys.argv) > 4 else "cases.json")
case = next(x for x in json.loads(cards.read_text(encoding="utf-8-sig")) if x["id"] == case_id)
log = Path(os.environ["LOCALAPPDATA"]) / "com.rikka.agent/logs/fairy-live.jsonl"
channel = root / "channel"
events = []
voice = case.get("input") == "asr_final"
entry = "voice_final" if voice else "input_received"


def send(op, text=""):
    token = uuid.uuid4().hex
    src = channel / token
    src.write_text(json.dumps(dict(op=op, message=text, session=1)), encoding="utf-8")
    src.replace(channel / "in" / (token + ".json"))
    return channel / "out" / (token + ".json")


def save(timeout=False):
    rows = events
    if not rows:
        raise RuntimeError("No Live events for this process")
    start = rows[0]["time_ms"]
    # Measure provider output, actual dispatch and end-to-end time separately.
    # A tool-only stream often has no text token.
    responses = []
    for e in rows:
        if e["event"] not in ("model_stream_finished", "voice_model_stream_finished"):
            continue
        f = e["fields"]
        delays = [f[k] for k in ("first_tool_ms", "ttft_ms") if f.get(k) is not None]
        if delays and f.get("duration_ms") is not None:
            responses.append(e["time_ms"] - start - f["duration_ms"] + min(delays))
    voice_calls = sum(e["event"] == "voice_model_request_sent" for e in rows)
    inputs = [e["time_ms"] - start for e in rows if e["event"] == "input_received"]
    times = [(e["time_ms"] - start, e["fields"]["tool"], e["fields"]["ok"])
             for e in rows if e["event"] == "tool_result"]
    requests = [e for e in rows if e["event"].endswith("_model_started") or e["event"] == "replan_started"]
    sent = [e["fields"] for e in rows if e["event"] == "model_request_sent"]
    streams = [e["fields"] for e in rows if e["event"] == "model_stream_finished"]
    billed = [s["prompt_tokens"] for s in streams if s.get("prompt_tokens") is not None]
    # Tool dispatch is observable. It is not evidence that an operation succeeded.
    first = next((e for e in rows if e["event"] == "tool_started"
                  and e["fields"]["tool"] not in {"observe", "update_plan", "finish", "note", "recent_view", "read_text", "zoom", "list_windows", "list_apps"}), None)
    # Keep the model's proposed sequences separate from actual tool completions.
    # Older versions log the whole UI batch as one tool_result.
    batches = [len(c["args"]["steps"]) for e in rows if e["event"] == "executor_round_result"
               for c in (e.get("details") or {}).get("calls", [])
               if c.get("tool") == "run_steps" and isinstance(c.get("args"), dict)
               and isinstance(c["args"].get("steps"), list)]
    dispatched = [e["fields"]["tool"] for e in rows if e["event"] == "tool_started"
                  and e["fields"].get("batch_index", 0) > 0]
    duration_by_tool = {}
    for e in rows:
        if e["event"] == "tool_result":
            name = e["fields"]["tool"]
            duration_by_tool[name] = duration_by_tool.get(name, 0) + e["fields"].get("duration_ms", 0)
    last = rows[-1]
    result = dict(pid=pid, case=case_id, inputs_ms=inputs,
                  ms=case['timeout']*1000 if timeout else last["time_ms"] - start,
                  timeout=timeout, last=last["event"], fields=last["fields"],
                  reply=last.get("details"), tools=times, calls=len(requests),
                  input_mode="asr_final" if voice else "keyboard",
                  first_response_ms=min(responses, default=None),
                  voice_calls=voice_calls, total_requests=len(sent) + voice_calls,
                  first_tool_ms=first["time_ms"] - start if first else None,
                  first_tool=first["fields"]["tool"] if first else None,
                  transport_calls=len(sent), images_sent=sum(s["images"] for s in sent),
                  transport_models=sorted({s["model"] for s in sent}),
                  efforts=sorted({s["effort"] for s in streams if s.get("effort")}),
                  prompt_tokens=sum(billed) if billed else None, metered_calls=len(billed),
                  tool_counts=[e["fields"].get("tool_count") for e in requests],
                  failed_tools=sum(not ok for _, _, ok in times),
                  proposed_batch_lengths=batches, dispatched_batch_tools=dispatched,
                  tool_ms=duration_by_tool,
                  round_ms=sum(e["fields"].get("duration_ms", 0) for e in rows
                               if e["event"] == "executor_round_result"),
                  folded_bytes=sum(e["fields"]["removed_bytes"] for e in rows
                                   if e["event"] == "browser_history_compacted"),
                  skipped=sum(e["event"] == "tool_skipped" for e in rows),
                  director=sum(e["event"]=="director_model_started" for e in requests),
                  models=sorted(set(e["fields"].get("configured_model","") for e in requests)))
    (root / "metrics.json").write_text(json.dumps(result, ensure_ascii=False, indent=2), encoding="utf-8")


def run():
    deadline = time.monotonic() + 20
    while not (channel / "in").is_dir() or not log.exists():
        if time.monotonic() > deadline:
            raise RuntimeError("Fairy did not start")
        time.sleep(.1)
    pos = log.stat().st_size
    start = time.monotonic()
    pending = case.get("then")
    response = send("live_speech" if voice else "live_input", case["say"])
    while time.monotonic() - start < case["timeout"]:
        time.sleep(.07)
        if not log.exists():
            continue
        if log.stat().st_size < pos:
            pos = 0
        with log.open("rb") as f:
            f.seek(pos)
            for line in f:
                if not line.endswith(b"\n"):
                    break
                pos += len(line)
                e = json.loads(line)
                if e["pid"] != pid or (not events and e["event"] != entry):
                    continue
                events.append(e)
                if pending and e["event"] == "model_request_sent":
                    send("live_input", pending)
                    pending = None
                if voice and e["event"] == "voice_decision_applied" and not e["fields"].get("pending"):
                    save()
                    return
                if e["event"] == "run_finished" and not e["fields"].get("stopped"):
                    save()
                    return
        if time.monotonic()-start > 8 and not events and not response.exists():
            raise RuntimeError("No Live input acknowledgment")
    send("live_stop")
    time.sleep(1)
    save(True)


if __name__ == "__main__":
    run()
