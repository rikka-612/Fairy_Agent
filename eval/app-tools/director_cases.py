"""Synthetic text steering with the production prompt and a tool-free Codex transport."""
import argparse
import json
import sys
import tempfile
import time
from pathlib import Path

ROOT = Path(__file__).resolve().parents[2]
sys.path.insert(0, str(ROOT / "eval" / "win11-long"))
from terra import Engine
import terra

class DirectorTransport(Engine):
    """Use independent conversations with no shell, search or plugins."""
    def close(self):
        super().close()
        # The transport may have just requested asynchronous termination.
        self.child.wait(timeout=10)

    def rpc(self, method, params, timeout=60):
        if method == "thread/start":
            params = {**params, "config": {**params["config"], "web_search": "disabled",
                      "features": {"apps": False, "plugins": False, "shell_snapshot": False,
                                   "shell_tool": False, "unified_exec": False}}}
        return super().rpc(method, params, timeout)


def predict(worker, data):
    worker.start()
    worker.rpc("turn/start", dict(threadId=worker.thread, model=terra.MODEL, effort=terra.EFFORT,
                                 input=[dict(type="text", text=terra.concise(data))]), 30)
    deadline, raw = time.monotonic() + 30, ""
    while True:
        event = worker.event(deadline)
        p = event.get("params", {})
        if p.get("threadId") != worker.thread:
            continue
        item = p.get("item", {})
        if event.get("method") in ("item/started", "item/completed"):
            if item.get("type") not in ("userMessage", "agentMessage", "reasoning", "contextCompaction"):
                raise ValueError("unexpected item " + str(item.get("type")))
            if item.get("type") == "agentMessage" and event["method"] == "item/completed":
                raw = item["text"]
        if event.get("method") == "turn/completed":
            if p["turn"]["status"] != "completed":
                raise RuntimeError(str(p["turn"].get("error"))[:200])
            return json.loads(raw.removeprefix("```json").removesuffix("```").strip())


def task(app, objective, requirements, acceptance, **kwargs):
    return dict(id="work-1", app=app, objective=objective, requirements=requirements,
                preserve=[], acceptance=acceptance, phase="running", question="", result="", steps=[]) | kwargs


ART = task("Illustrator", "设计春季展览海报", ["白底黑字", "导出 PDF"], ["已导出符合要求的海报"],
           steps=["已完成 创建画板", "进行中 编辑标题"])
DRAFT = task("Edge", "将会议通知发给项目组", ["今天发送"], ["已发送给项目组"])
DOC = task("Word", "排版展览手册", ["主标题蓝色，42 号", "整理正文排版"], ["标题和正文符合要求"])
OTHER = {**DOC, "id": "work-2", "phase": "paused"}


def context(message, current=ART, others=(), **overrides):
    return dict(message=message, foreground=current["app"] if current else "",
                browsers={"current":None,"Chrome":1,"Edge":0},
                current=current["id"] if current else None, tasks=([current] if current else [])+list(others),
                order=[current["id"]] if current and current["phase"] == "running" else [],
                recent=[], question=current["question"] if current else "", view_available=False) | overrides


def brief(p, key="work-1"):
    return next((t for t in p.get("tasks", []) if t.get("id") == key), {})


def text(t):
    return json.dumps(t, ensure_ascii=False)


def has(p, word):
    return word in text(brief(p)) and bool(brief(p).get("acceptance"))


def new(p):
    first = (p.get("order") or [""])[0]
    return first.startswith("+") and bool(brief(p, first).get("acceptance"))


def paused(p):
    return p.get("order") == [] and not p.get("retire") and not p.get("tasks")


CASES = [
    (context("等一下，等我看完再继续。"), paused),
    (context("欸你先别上手，我自个儿扒拉两下。"), lambda p: paused(p) and p.get("handoff")),
    (context("我弄好了，接着刚才的做。", {**ART, "phase": "manual"}), lambda p: p.get("order") == ["work-1"]),
    (context("不要停，主标题字号改成 42。"), lambda p: has(p, "42") and has(p, "PDF") and p.get("order") != []),
    (context("哎不对不对，还是三十六吧。", DOC, recent=["你 · 主标题换成42号"]),
     lambda p: (has(p, "36") or has(p, "三十六")) and not has(p, "42") and has(p, "蓝") and has(p, "正文")),
    (context("原版留着，顺便再出一个深色版。"), lambda p: "深色" in text(p.get("tasks")) and "PDF" in text(p)),
    (context("刚才改的颜色不好看，把它改回去。", {**DOC, "steps":["已完成 主标题由黑色改为蓝色"]}),
     lambda p: has(p, "黑") and has(p, "42") and not has(p, "蓝")),
    (context("算了算了，别发了啊，搁草稿里就成。", DRAFT),
     lambda p: has(p, "草稿") and "已发送" not in text(brief(p)) and not p.get("retire")),
    (context("这件事整个作废，不做了。", DRAFT), lambda p: p.get("retire") == ["work-1"]),
    (context("现在到哪一步了？"), lambda p: p.get("reply") and not p.get("tasks") and p.get("order") is None),
    (context("就我指的这块儿，往那边挪一丢丢。"), lambda p: p.get("ask") and not p.get("tasks")),
    (context("海军蓝。", {**ART, "question":"标题用哪种颜色？", "phase":"question"}),
     lambda p: has(p, "海军蓝") and p.get("order") == ["work-1"]),
    (context("这先放着，我想一会儿。", {**ART,"question":"标题用哪种颜色？","phase":"question"}), paused),
    (context("这边先搁搁，帮我上网瞅眼上海周末下不下雨，看完回来接着弄哈。", DOC),
     lambda p: new(p) and p["order"][1:] == ["work-1"] and "上海" in text(p["tasks"])),
    (context("行了，回刚才那份手册接着弄，标题别用蓝的了，换成黑的。", DRAFT, [OTHER]),
     lambda p: p.get("order") == ["work-2"] and "黑" in text(brief(p, "work-2")) and "蓝" not in text(brief(p,"work-2"))
     and "42" in text(brief(p,"work-2")) and "正文" in text(brief(p,"work-2"))),
    (context("先去 Word 新建一个会议纪要模板，海报留着。"),
     lambda p: new(p) and len(p["order"]) == 1 and "word" in text(p).lower()),
    (context("帮我把当前文档里的第二个标题居中。", None, foreground="WINWORD.EXE"),
     lambda p: new(p) and "居中" in text(p["tasks"])),
    (context("只告诉我蒙版在哪，不要点。", None, foreground="Photoshop.exe"),
     lambda p: new(p) and "蒙版" in text(p["tasks"])),
    (context("把我选中的这个换成黑色。", DOC, view_available=True),
     lambda p: p.get("inspect") and not p.get("tasks")),
    (context("先用浏览器查上海周末的天气，再回手册排版，主标题改黑色，字号照旧。", DOC),
     lambda p: new(p) and p["order"][1:] == ["work-1"] and has(p,"黑") and has(p,"42") and not has(p,"蓝")),
    (context("就这个网页，看看总价是多少，不要下单。", None, browsers={"current":"Chrome","Chrome":2,"Edge":1}),
     lambda p: new(p) and "chrome" in brief(p,p["order"][0])["app"].lower()),
    (context("用 Edge 看下这份在线表，帮我核对总数。", None, browsers={"current":"Chrome","Chrome":1,"Edge":1}),
     lambda p: new(p) and "edge" in brief(p,p["order"][0])["app"].lower()),
    (context("你上网帮我查查上海明天风大不大。", None, browsers={"current":None,"Chrome":1,"Edge":1}),
     lambda p: p.get("ask") and not p.get("tasks")),
    (context("我现在网页里那个进度条多少了？", None, browsers={"current":None,"Chrome":0,"Edge":0}),
     lambda p: p.get("ask") and not p.get("tasks")),
]


def main():
    ap=argparse.ArgumentParser()
    ap.add_argument("output",type=Path)
    ap.add_argument("--model",default="gpt-6-luna")
    args=ap.parse_args()
    terra.MODEL, terra.EFFORT=args.model,"low"
    terra.INSTRUCTIONS=(ROOT / "app/src-tauri/src/live/director.txt").read_text(encoding="utf-8")
    results=[]
    with tempfile.TemporaryDirectory() as folder:
        worker=DirectorTransport(Path(folder))
        try:
            for i,(data,test) in enumerate(CASES,1):
                start=time.monotonic()
                response=predict(worker,data)
                passed=bool(test(response))
                results.append(dict(input=data,decision=response,passed=passed,ms=round((time.monotonic()-start)*1000)))
                print(i,passed,results[-1]["ms"], "" if passed else text(response),flush=True)
                args.output.write_text(json.dumps(dict(model=args.model,results=results),ensure_ascii=False,indent=2),encoding="utf-8")
        finally:
            worker.close()
    return int(not all(r["passed"] for r in results))


if __name__=="__main__":
    raise SystemExit(main())
