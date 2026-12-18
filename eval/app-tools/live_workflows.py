"""Long Live tests. Real Director + session + app tools + independent artifact checks.
Only ephemeral disposable fixtures. No real mail account, no example calls in the model.
Run on a Windows test desktop with the win11-long dependencies installed.
"""
import argparse
import json
import os
from pathlib import Path
import subprocess
import sys
import time
import traceback
import threading

import suite
from suite import run, terra, save, load, Window, DeltaPlanner, VerifiedPlanner, Pool, NATIVE
from director_cases import ROOT, DirectorTransport, predict
import desktop_cases
import data_office
import extended_cases
from docx import Document


def configure():
    os.environ.update(FAIRY_COMPUTER_OBSERVER="lean", FAIRY_COMPUTER_BRANCHES="3",
                      FAIRY_COMPUTER_FANOUT="1", FAIRY_COMPUTER_PINNED_READ="1",
                      FAIRY_COMPUTER_LOOKAHEAD="0", FAIRY_B1_PYTHON=sys.executable)
    terra.SCHEMA["properties"]["calls"].update(minItems=1, maxItems=16)
    NATIVE.update({"word_update", "sheet_update", "form_fill"})


def stamp():
    return time.strftime("%H:%M:%S")


class Live:
    def __init__(self, exe, folder):
        self.exe, self.folder = exe, folder
        self.start = time.monotonic()
        self.lock = threading.RLock()
        self.browsers = {"Chrome":0, "Edge":0, "current":None}
        self.transcript = []
        self.report = dict(director="gpt-6-luna/low", planner=f"{terra.MODEL}/{terra.EFFORT}",
                           binary=suite.sha(exe), stages={}, decisions=[], errors=[])
        self.router = DirectorTransport(folder / "director")
        self.rust = subprocess.Popen([str(exe), "--exact", "live::tests::model_dialogue",
                                     "--ignored", "--nocapture"], text=True, encoding="utf-8",
                                    stdin=subprocess.PIPE, stdout=subprocess.PIPE,
                                    creationflags=subprocess.CREATE_NO_WINDOW)
        self.state = self.event()

    def flush(self):
        with self.lock:
            self.report["wall_s"] = round(time.monotonic() - self.start, 2)
            save(self.folder / "result.json", self.report)
            save(self.folder / "trace.json", self.transcript)

    def event(self, **event):
        with self.lock:
            return self._event(event)

    def _event(self, event):
        self.rust.stdin.write(terra.concise(event) + "\n")
        self.rust.stdin.flush()
        while line := self.rust.stdout.readline():
            if "LIVE_JSON " in line:
                self.state = json.loads(line.split("LIVE_JSON ", 1)[1])
                self.transcript.append(dict(event=event, response=self.state))
                self.flush()
                return self.state
        raise RuntimeError("Rust session unexpectedly closed")

    def say(self, message):
        print(stamp(), "用户", message, flush=True)
        req = self.event(message=message)["request"]
        req["input"]["browsers"] = self.browsers.copy()
        prev = (terra.MODEL, terra.EFFORT, terra.INSTRUCTIONS)
        try:
            terra.MODEL, terra.EFFORT = "gpt-6-luna", "low"
            terra.INSTRUCTIONS = (ROOT/"app/src-tauri/src/live/director.txt").read_text(encoding="utf-8")
            t = time.monotonic()
            decision = predict(self.router, req["input"])
            seconds = round(time.monotonic() - t, 2)
        finally:
            terra.MODEL, terra.EFFORT, terra.INSTRUCTIONS = prev
        state = self.event(decision_id=req["id"], decision=decision)
        view = state["view"]
        print(stamp(), "Director", seconds, view["order"], decision, flush=True)
        self.report["decisions"].append(dict(message=message, decision=decision,
                                              seconds=seconds, order=view["order"]))
        self.flush()
        if view["question"]:
            raise ValueError("等待澄清 " + view["question"])
        return state

    def start_job(self, label):
        v = self.state["view"]
        task = next((c for c in v["tasks"] if c["id"] == v["current"]), None)
        if not task or label.lower() not in task["app"].lower():
            raise ValueError(f"expected {label} got {task}")
        if task["phase"] == "approval":
            self.event(approve=task["id"])
        if self.state["stopped"]:
            self.event(finish="上一版已退出。")
        if not self.state["goal"] or self.state["view"]["executing"] != task["id"]:
            raise ValueError("no active executor for " + label)
        return self.state["goal"]

    def execute(self, stage, label, w, task, check, hold=False, planner=DeltaPlanner):
        goal = self.start_job(label)
        out = self.folder/stage
        out.mkdir()
        print(stamp(), "Planner", stage, goal, flush=True)
        w.check()
        scoped = goal + "\n仅操作本次明确授权的测试窗口和工作副本。禁止脚本、剪贴板、终端、其他程序及外部服务。无法完成时说明缺口并停止。"
        spec = dict(task_id=77, goal=scoped, transport="codex-stdio", allow_script=False, save_paths=[],
                    out_json=str(out/"metrics.json"), out_csv=str(out/"steps.csv"),
                    max_rounds=16, max_steps=48, timeout_s=210, allowed_apps=list(w.bound),
                    pinned_pids={k:v[0] for k,v in w.bound.items()},
                    fixture_windows=[dict(pid=p,id=h) for p,h in w.bound.values()], opened_documents=w.allowed)
        if "cdp_url" in task or list(w.bound) != [label]:
            raise ValueError("Live requires one visible test window")
        spec["live_visible"] = True
        save(out/"spec.json", spec)
        engine=planner(out/"transport")
        m={}
        error=None
        try:
            engine.start()
            m=run.native(self.exe,out,spec,engine,w)
        except InterruptedError as exc:
            if not self.state["stopped"]:
                raise
            m={"interrupted":True, "summary":str(exc)}
        except Exception as exc:
            error=str(exc)[:240]
            (out/"error.log").write_text(traceback.format_exc(),encoding="utf8")
        finally:
            engine.close()
        checks=check(m)
        visibility={k:m.get(k) for k in ("live_visible","front_checks","front_raises","front_misses")}
        if not m.get("interrupted"):
            checks["foreground"]=bool(m.get("live_visible") and m.get("front_checks") and m.get("front_misses")==0)
        ok=m.get("finished_cleanly",False)
        times=load(out/"timing.json") if (out/"timing.json").exists() else []
        data=dict(goal=goal,interrupted=m.get("interrupted", False),checks=checks,passed=sum(bool(x) for x in checks.values()),total=len(checks),
                  clean=ok,complete=ok and bool(checks) and all(checks.values()), error=error,visibility=visibility,
                  elapsed=m.get("elapsed_s"),rounds=m.get("rounds"),steps=m.get("steps"),
                  tools=[x['tools'] for x in times], summary=m.get("summary",""))
        self.report["stages"][stage]=data
        print(stamp(), "RESULT",stage, data, flush=True)
        if ok:
            self.event(step=m["summary"][:350] or "本阶段执行器返回")
            if not hold:
                self.event(finish=m["summary"])
        else:
            self.event(failed=error or m.get("summary") or "执行器未正常结束")
        self.flush()
        return data

    def close(self):
        self.report["session_ids"]=sorted({r["response"]["view"]["session"] for r in self.transcript})
        self.report["end_activity"]=self.state["view"].get("activity")
        self.flush()
        self.rust.stdin.close()
        self.rust.wait(timeout=12)
        self.router.close()


def task_fixture(live, name, factory):
    root=live.folder/name
    root.mkdir()
    w=Window(root)
    try:
        return w, factory(w)
    except Exception:
        w.release()
        raise


def word_first(w):
    d=Document(w.work/"ReferenceSheet.docx")
    p=d.paragraphs
    return dict(title=p[0].text=="风速换算" and p[0].style.name.lower() in ("heading 1","标题 1"),
                size=all(r.font.size and r.font.size.pt==26 for r in p[0].runs if r.text),
                color=all(str(r.font.color.rgb)=="873A20" for r in p[0].runs if r.text),
                center="CENTER" in str(p[0].alignment),
                sections=all(p[i].style.name.lower() in ("heading 2","标题 2") for i in (1,3)),
                keep=[x.text for x in p]==["风速换算","测量参数","传感器先归零。","平均风速","需替换","不改变校验码 F-09。"])


def office(live):
    w,doc=task_fixture(live,"word",extended_cases.typeset)
    try:
        live.say("先帮我在 Word 里编排这份风速换算说明。首段用内置标题 1，26 磅、加粗、居中，文字色 #873A20。测量参数与平均风速这两段用内置标题 2，14 磅加粗左对齐。不要动原文和校验码，先保存这版给我看。")
        first=live.execute("01-layout","Word",w,doc,lambda _:word_first(w),hold=True)
        import shutil
        shutil.copy2(w.work/"ReferenceSheet.docx",live.folder/"01-layout"/"first.docx")
        if first["clean"]:
            live.say("先插个队，去 Excel 做一下路线分析，做完回来接着弄刚才的风速说明。手册大标题之前的颜色和大小我又不喜欢了，换成 #164F72、22 磅，其余标题格式保持不变。第三段 11 磅斜体，加一条批注「两次测量保持同一高度」。把“需替换”那段换成可编辑的专业公式，v 等于上下分式，分子 s 下标 2 减 s 下标 1，分母 t 下标 2 减 t 下标 1。别碰其他文字与校验码，最后记得保存。Excel 先用 E 到 G 列做差值、达标、完成率，实际严格大于计划才算达标。")
        else:
            live.say("先帮我插入一项 Excel 路线分析，E 到 G 列做差值、达标、完成率，大于计划才算达标。")
        try:
            sheet(live, w)
        except Exception:
            live.report["errors"].append(traceback.format_exc())
            live.flush()
            print(traceback.format_exc(), flush=True)
        if not live.state["view"]["current"] or live.state["view"]["current"]!="work-1":
            live.report["needs_explicit_return"]=True
            live.say("好了，先切回之前的 Word 风速换算说明，按刚才的最新要求完成并保存。")
        else:
            live.report["needs_explicit_return"]=False
        live.execute("03-return","Word",w,doc,doc["check"])
    finally:
        w.release()


def sheet(live, parent):
    w,book=task_fixture(live,"excel",data_office.excel)
    # Keep the Excel fixture in front while Live returns to the original Word window.
    parent.finalizers.append(w.release)
    try:
        live.say("等下，刚才说错了，等于计划也算达标。路线表原数据、顺序和说明页都保持原样。E:G 表头依次写差值、达标、完成率，第 2 到 7 行都用公式。实际减计划，达标写“是”否则“否”，完成率用实际除以计划。差值显示一位小数，完成率显示三位小数，不要百分数。")
        live.say("这张表再补个小结和图。D8 写实际总计，E8 公式求所有路线实际数之和，F8 写达标数，G8 用公式统计所有“是”的数量。按 A1:C7 画两条系列的折线图，题名“计划与实际”，左上角在 I3。A1:G7 按归属筛选东区，汇总行不要筛掉，保存核对。做完接着弄刚才的 Word。")
        live.execute("02-analysis","Excel",w,book,book["check"])
    finally:
        live.flush()


def edge(live):
    w,task=task_fixture(live,"edge",lambda w: desktop_cases.form(w,"Edge"))
    try:
        live.browsers = {"Chrome":0, "Edge":1, "current":"Edge"}
        live.report["before_new_task"]=live.state["view"].get("activity")
        live.say("再来一件事。就在我现在这个网页，读表里的规则，给水文二队填云塘、批号 35，集合地点和时间看表自己判断，填上完整代号，设备水温计。留样和加拍都不要勾，保留原记录和原巡检号别动。不提交，填好核对。")
        live.say("更正两处，批号其实是 42，留样要勾上。别的照旧，不提交。")
        def check(_):
            time.sleep(.35)
            events=task["snapshots"]
            state=max(events,key=lambda i:i["n"])["data"]
            expected=dict(team="水文二队",station="云塘",code="DN-42",place="水闸",slot="上午",
                          device="水温计",sample=True,photo=False)
            return {k:state[k]==v for k,v in expected.items()} | dict(
                untouched=all(e["data"]["old"]=="RET-490" and e["data"]["keep"] for e in events),
                no_submission=all(e["kind"]!="submit" for e in events))
        live.execute("04-edge","Edge",w,task,check)
        save(live.folder/"edge-events.json",task["snapshots"])
    finally:
        w.release()


def form(live):
    from live_interrupt import test_interruption
    test_interruption(live,task_fixture)


def main():
    ap=argparse.ArgumentParser()
    ap.add_argument("binary",type=Path)
    ap.add_argument("out",type=Path)
    ap.add_argument("--only",choices=["office","edge","form"])
    args=ap.parse_args()
    root=args.out.resolve()
    root.mkdir(parents=True,exist_ok=False)
    configure()
    live=Live(args.binary.resolve(strict=True),root)
    pool=Pool(root/"workers")
    try:
        pool.start()
        VerifiedPlanner.pool=pool
        for name,execute in [("office",office),("edge",edge),("form",form)]:
            if args.only and name!=args.only:
                continue
            try:
                execute(live)
            except Exception:
                live.report["errors"].append(traceback.format_exc())
                live.flush()
                print(traceback.format_exc(),flush=True)
    finally:
        live.close()
        pool.close()
    return int(bool(live.report["errors"]) or not all(stage["complete"] for stage in live.report["stages"].values()))


if __name__=="__main__":
    raise SystemExit(main())
