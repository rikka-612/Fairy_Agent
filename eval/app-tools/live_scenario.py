"""Live command replay. Real semantic decisions, real Rust scheduler, simulated executor."""
import argparse
import json
from pathlib import Path
import subprocess
import tempfile
import time
from director_cases import DirectorTransport, ROOT, predict, terra


def main():
    parser = argparse.ArgumentParser()
    parser.add_argument("binary", type=Path, help="Windows app_lib unit test executable")
    parser.add_argument("output", type=Path)
    parser.add_argument("--model", default="gpt-6-luna")
    parser.add_argument("--replay", type=Path, help="Offline replay from recorded decisions")
    args = parser.parse_args()
    terra.MODEL, terra.EFFORT = args.model, "low"
    terra.INSTRUCTIONS = (ROOT / "app/src-tauri/src/live/director.txt").read_text(encoding="utf-8")
    harness = subprocess.Popen([str(args.binary.resolve()), "--exact", "live::tests::model_dialogue",
                                "--ignored", "--nocapture"], text=True, encoding="utf-8",
                               stdin=subprocess.PIPE, stdout=subprocess.PIPE)
    trace = []
    recorded = iter(json.loads(args.replay.read_text(encoding="utf-8"))["trace"]) if args.replay else None

    def event(**values):
        harness.stdin.write(terra.concise(values) + "\n")
        harness.stdin.flush()
        while line := harness.stdout.readline():
            if "LIVE_JSON " in line:
                output = json.loads(line.split("LIVE_JSON ", 1)[1])
                trace.append({"event": values, "output": output})
                return output
        raise RuntimeError("mock executor ended before emitting state")

    def say(message):
        request = event(message=message)["request"]
        browsers = {"current":None,"Chrome":1,"Edge":0}
        if recorded is not None:
            prior = next(row for row in recorded if row["event"].get("message"))
            assert prior["event"]["message"] == message
            # Recordings made before the desktop supplied window counts lack this field.
            if "browsers" in prior["output"]["request"]["input"]:
                request["input"]["browsers"] = browsers
            assert prior["output"]["request"]["input"] == request["input"], message
            answer = next(recorded)["event"]["decision"]
            ms = None
        else:
            request["input"]["browsers"] = browsers
            t = time.monotonic()
            answer = predict(worker, request["input"])
            ms = round((time.monotonic() - t) * 1000)
        result = event(decision_id=request["id"], decision=answer)
        trace[-1].update(ms=ms)
        print(message, result["view"]["order"], ms, flush=True)
        assert not result["view"]["question"], answer
        return result

    def phase(result, job=0):
        return result["view"]["tasks"][job]["phase"]

    with tempfile.TemporaryDirectory() as folder:
        worker = None if recorded is not None else DirectorTransport(Path(folder))
        success = False
        try:
            assert phase(say("在 Word 里排版这份展览手册，把主标题改成蓝色，字号 28，正文也整理一下。")) == "approval"
            event(approve="work-1")
            event(step="主标题颜色已调整为蓝色")
            assert not say("你现在做到哪了？")["stopped"]
            assert say("不，字号先定成 42。")["stopped"]
            assert say("哎不对不对，还是三十六吧。")["stopped"]
            revised = event(finish="旧计划迟到的完成消息")
            assert "42" not in revised["goal"] and "28" not in revised["goal"]
            assert "36" in revised["goal"] or "三十六" in revised["goal"]
            assert "蓝" in revised["goal"] and "正文" in revised["goal"]
            assert phase(say("我自己挪一下标题，你先别动。")) == "manual"
            assert not event(finish="退出工具")["view"]["executing"]
            assert say("挪完了，你接着排版。")["view"]["executing"] == "work-1"
            moved = say("先去浏览器查下周末上海的天气，查完回来再排手册，把标题改黑色，字号照旧。")
            assert phase(moved, 1) == "approval" and moved["view"]["order"] == ["work-2","work-1"]
            assert event(approve="work-2")["view"]["executing"] == "work-1"
            side = event(finish="旧计划已退出")
            assert side["view"]["executing"] == "work-2" and "上海" in side["goal"]
            assert "标题" not in side["goal"]
            event(step="已读取周末天气")
            returned = event(finish="查询完毕")
            assert returned["view"]["executing"] == "work-1"
            assert "黑" in returned["goal"] and "蓝" not in returned["goal"]
            assert "36" in returned["goal"] or "三十六" in returned["goal"]
            assert "正文" in returned["goal"]
            assert phase(say("哎等会儿等会儿，先别弄了，我想想。")) == "paused"
            event(finish="旧计划已退出")
            assert phase(say("这次手册排版任务取消，整个都不做了。")) == "cancelled"
            success = True
        finally:
            harness.stdin.close()
            if worker is not None:
                worker.close()
            harness.wait(timeout=10)
            args.output.write_text(json.dumps({"passed": success, "model": terra.MODEL, "replay": bool(args.replay), "trace": trace},
                                              ensure_ascii=False, indent=2), encoding="utf-8")
            if success and harness.returncode:
                raise RuntimeError(f"unexpected Rust harness exit {harness.returncode}")


if __name__ == "__main__":
    main()
