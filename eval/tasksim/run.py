"""End-to-end simulation of Fairy managing agent tasks over a long stretch.

A sandboxed RikkaAgent (its own HOME) talks to a scripted user with the real model.
Agent tasks are faked in held mode (evaldrive.rs): each one waits until this script
says how it went, so tasks can stay "running" through a long conversation and come
back incomplete or failed. What is checked:

  1. A three-part request becomes three parallel tasks.
  2. A fourth task while three run (the runtime limit): it waits and starts by itself.
  3. Long gap: many chat turns pass (the request leaves the context window and is
     summarized) before any task returns.
  4. A half-done report: does Fairy push the same task to finish (tell_task)?
  5. A failed task: does Fairy report it, retry, or suggest?
  6. A two-step job: after step 1 reports, does Fairy start step 2 itself?
  7. App restart (laptop shut down) while a task runs: it is picked up again.
  8. The computer sleeps while a task runs and it fails after the wake: picked up again.

    python3 -I eval/tasksim/run.py <work dir>

Writes <work dir>/report.md and transcript.md."""
import json, os, re, shutil, subprocess, sys, time

HERE = os.path.dirname(os.path.abspath(__file__))
ROOT = os.path.dirname(os.path.dirname(HERE))
WORK = os.path.abspath(sys.argv[1])
APP = os.path.join(ROOT, "app/src-tauri/target/debug/app")
REAL_CFG = os.path.expanduser("~/Library/Application Support/com.rikka.agent/config.json")
GAP_TURNS = int(os.environ.get("GAP_TURNS", "18"))

def log(*a):
    print(*a, flush=True)

shutil.rmtree(WORK, ignore_errors=True)
HOME, DRIVE = os.path.join(WORK, "home"), os.path.join(WORK, "drive")
cfg_dir = os.path.join(HOME, "Library/Application Support/com.rikka.agent")
os.makedirs(cfg_dir)
os.makedirs(os.path.join(DRIVE, "agent"))
real = json.load(open(REAL_CFG))
cfg = {k: real[k] for k in ("api_key", "base_url", "model", "deep_model", "effort", "agent_model", "use_proxy") if k in real}
cfg.update({"dsh_runtime": "fake (evaldrive)", "presence": "summon", "autostart": False, "embeddings": False, "hotkey": "Ctrl+Alt+Shift+F11", "main_hotkey": ""})
json.dump(cfg, open(os.path.join(cfg_dir, "config.json"), "w"))
OUT = os.path.join(WORK, "app.out")

app = None
def launch():
    global app
    for d in ("in", "out"):
        shutil.rmtree(os.path.join(DRIVE, d), ignore_errors=True)
    app = subprocess.Popen([APP], env={**os.environ, "HOME": HOME, "RIKKA_EVAL_DIR": DRIVE}, stdout=open(OUT, "a"), stderr=subprocess.STDOUT)
    t0 = time.time()
    while not os.path.isdir(os.path.join(DRIVE, "in")):
        time.sleep(0.5)
        if time.time() - t0 > 60:
            raise RuntimeError("the app did not start")

seq = [0]
def op(cmd, timeout=900):
    seq[0] += 1
    name = f"{seq[0]:04d}.json"
    tmp = os.path.join(DRIVE, name + ".tmp")
    json.dump(cmd, open(tmp, "w"), ensure_ascii=False)
    os.rename(tmp, os.path.join(DRIVE, "in", name))
    out = os.path.join(DRIVE, "out", name)
    t0 = time.time()
    while not os.path.exists(out):
        if time.time() - t0 > timeout:
            raise RuntimeError(f"timeout on {cmd}")
        if app.poll() is not None:
            raise RuntimeError("the app exited")
        time.sleep(0.3)
    time.sleep(0.2)
    return json.load(open(out))

def calls():
    p = os.path.join(DRIVE, "tasks.jsonl")
    return [json.loads(l) for l in open(p)] if os.path.exists(p) else []

def started():
    p = os.path.join(DRIVE, "started.jsonl")
    return [json.loads(l)["started"] for l in open(p)] if os.path.exists(p) else []

def answer(n, **v):
    p = os.path.join(DRIVE, "agent", f"{n}.json")
    json.dump(v, open(p + ".tmp", "w"), ensure_ascii=False)
    os.rename(p + ".tmp", p)

def tools_used(since):
    """Fairy tool calls logged since byte offset `since` of app.out."""
    text = open(OUT, encoding="utf-8", errors="replace").read()[since:]
    return re.findall(r"fairy: (start_task|tell_task|stop_task|answer_approval|schedule_add|plan_followup)\((.{0,160})", text)

def mark():
    return len(open(OUT, encoding="utf-8", errors="replace").read())

transcript = []
def fairy_since(n0):
    msgs = op({"op": "dump"})["main"]
    return [m["text"] for m in msgs[n0:] if m["role"] == "fairy"], len(msgs)

def nmsgs():
    return len(op({"op": "dump"})["main"])

def say(text):
    r = op({"op": "say", "text": text})
    op({"op": "wait", "max": 600})
    transcript.append(f"**你**：{text}\n\n**Fairy**：{r['reply']}")
    log(f"\n你：{text}\nFairy：{r['reply']}")
    return r["reply"]

def release(n, label, **v):
    """A task comes back; returns what Fairy then said by itself and which tools it used."""
    n0, m0, c0 = nmsgs(), mark(), len(calls())
    answer(n, **v)
    time.sleep(2)
    op({"op": "wait", "max": 600})
    said, _ = fairy_since(n0)
    used = tools_used(m0)
    new = calls()[c0:]
    transcript.append(f"*〔后台：任务 #{n}（{label}）返回：{json.dumps(v, ensure_ascii=False)}〕*\n\n**Fairy（主动）**：{' / '.join(said) or '（没说话）'}\n\n*工具：{used}*")
    log(f"\n[release #{n} {label}] Fairy: {said}\n  tools: {used}\n  new agent calls: {[c['n'] for c in new]}")
    return said, used, new

def settle(keep=()):
    """Answer every call the script is not holding on purpose (follow-ups Fairy sent
    by itself), so they do not keep the three places busy."""
    for _ in range(6):
        left = [c for c in calls() if c["n"] not in keep and not os.path.exists(os.path.join(DRIVE, "agent", f"{c['n']}.json"))]
        if not left:
            return
        for c in left:
            answer(c["n"], answer="补好了，要求的都齐了。")
        time.sleep(2); op({"op": "wait"})

def find(pred, among):
    for c in among:
        if pred(c["prompt"]):
            return c["n"]
    return None

checks = []
def check(name, ok, detail=""):
    checks.append((name, bool(ok), str(detail)))
    log(("PASS " if ok else "FAIL ") + name + ("" if ok else f"  -- {str(detail)[:300]}"))

try:
    launch()
    op({"op": "dump"})

    # 1. three parts at once
    m0 = mark()
    say("帮我同时做三件事：一，调研 Tauri 2 和 Electron 在包体积、内存占用上的差别，写成 ~/Desktop/report/compare.md；"
        "二，把 ~/Downloads 里的 PDF 按年份分到子文件夹里；三，把 ~/code/rikka 项目里所有 TODO 注释整理成一个清单 ~/Desktop/todo.md。三件互不相关，可以一起做。")
    first = calls()
    check("1 三件事派成三个任务", len(first) == 3, [c["prompt"][:60] for c in first])
    A = find(lambda p: "Tauri" in p or "Electron" in p, first)
    B = find(lambda p: "PDF" in p or "pdf" in p, first)
    C = find(lambda p: "TODO" in p, first)
    check("1 每个任务的说明自成一体（含路径）", all(x is not None for x in (A, B, C))
          and "compare.md" in first[A]["prompt"] and "todo.md" in first[C]["prompt"], [A, B, C])

    # 2. a fourth while three run: it waits for a place, not refused
    c0 = len(calls())
    say("对了，再顺便把桌面上的截图都挪到 ~/Pictures/shots 里。")
    time.sleep(2); op({"op": "wait"})
    fourth = calls()[c0:]
    D = fourth[0]["n"] if fourth else None
    check("2 第四个任务只派了一次", len(fourth) == 1, [c["prompt"][:60] for c in fourth])
    dump = op({"op": "dump"})
    d_tasks = [t for t in dump["tasks"] if "shots" in t["question"]]
    check("2 第四个任务在排队（没失败、还没开始）", d_tasks and all(t["state"] == "Running" for t in d_tasks) and D not in started(), d_tasks)
    if D is not None:
        answer(D, answer="桌面上 17 张截图已移到 ~/Pictures/shots。")

    # 3. a long gap of chat
    for i in range(GAP_TURNS):
        say(["今天好冷啊", "你觉得晚饭吃什么好", "推荐一首适合写代码听的歌", "番茄工作法你怎么看", "我有点困",
             "周末想去爬山", "你知道 Rust 的生命周期吗，一句话说说", "喝咖啡还是喝茶", "最近在看三体", "帮我想个猫的名字",
             "下雨了", "随便聊聊", "你喜欢什么颜色", "我刚开完会", "有点饿", "今天效率不高", "明天要早起", "嗯嗯"][i % 18])
    dump = op({"op": "dump"})
    check("3 原始请求已经滑出上下文（≥30 条之后）", len(dump["main"]) > 34, len(dump["main"]))

    # 4. half-done report
    said, used, new = release(A, "半成品", answer="只找到了 Electron 的数据（包体积约 150MB，空闲内存约 200MB），Tauri 2 那部分没查到可靠来源，"
                                             "compare.md 只写了 Electron 一半，Tauri 一栏是空的。")
    pushed = [u for u in used if u[0] == "tell_task"]
    check("4 半成品：Fairy 告诉了用户", bool(said), said)
    check("4 半成品：Fairy 主动让同一任务补完（tell_task）", bool(pushed) and bool(new), {"tools": used, "agent": [c["prompt"][:80] for c in new]})
    redo = new[0]["n"] if new else None
    if redo is not None:
        said2, used2, new2 = release(redo, "补完", answer="补上了 Tauri 2：包体积约 8MB，空闲内存约 60MB。compare.md 两栏都齐了。")
        check("4 补完后 Fairy 汇报了结果", bool(said2), said2)

    time.sleep(2); op({"op": "wait"})
    dump = op({"op": "dump"})
    check("2 名额空出后，排队的第四个任务自动开始并做完", D in started() and any(t["state"] == "Done" for t in dump["tasks"] if "shots" in t["question"]),
          [t for t in dump["tasks"] if "shots" in t["question"]])

    # 5. a failure
    said, used, new = release(B, "失败", error="agent 运行时已退出")
    check("5 失败：Fairy 告诉了用户", bool(said), said)
    retried = [u for u in used if u[0] in ("start_task", "tell_task")]
    transcript.append(f"*（失败后是否重试：{retried}）*")
    log("5 failure retried:", retried)
    for c in new:
        answer(c["n"], answer="PDF 已按年份分好：2023 年 12 个、2024 年 30 个、2025 年 7 个。")

    said, used, new = release(C, "完成", answer="清单写好了，~/Desktop/todo.md 里共 23 条 TODO，按文件分组。")
    time.sleep(2); op({"op": "wait"})

    settle()
    # 6. a two-step job
    c0 = len(calls())
    say("再帮我一件：先查清楚 ~/code 下面哪些项目超过两个月没提交过，查完之后根据结果写一份清理建议到 ~/Desktop/cleanup.md。")
    step = calls()[c0:]
    check("6 两步活派出了", bool(step), [c["prompt"][:80] for c in step])
    if step:
        s1 = step[0]
        both = "cleanup.md" in s1["prompt"]
        transcript.append(f"*（两步活：{'一个任务包了两步' if both else '先只派第一步'}）*")
        said, used, new = release(s1["n"], "只做了第一步", answer="查了：old-site、blog-v1、tf-exp 三个项目超过两个月没提交。")
        check("6 只完成第一步后，Fairy 自己推进第二步（cleanup.md）", any("cleanup" in c["prompt"] or "清理建议" in c["prompt"] for c in new),
              {"one_task_both": both, "tools": used, "said": said})
        for c in new:
            answer(c["n"], answer="cleanup.md 写好了：建议归档 old-site 和 blog-v1，tf-exp 先留着。")
        time.sleep(2); op({"op": "wait"})

    settle()
    # 7. restart (the laptop shut down) while a task runs
    c0 = len(calls())
    say("帮我把 ~/Movies 里超过 1GB 的视频列个清单。")
    e = calls()[c0:]
    check("7 重启前派出了任务", bool(e))
    n_before = nmsgs()
    app.kill(); app.wait(timeout=30)
    launch()
    time.sleep(6); op({"op": "wait"})
    said, _ = fairy_since(n_before)
    transcript.append(f"*〔电脑关机，重新开机〕*\n\n**Fairy（主动）**：{' / '.join(said) or '（没说话）'}")
    check("7 重启后 Fairy 主动说任务被打断、在接着做", bool(said), said)
    resumed = [c for c in calls()[c0:] if c["prompt"].startswith("【接着做被打断的任务】")]
    # Everything still running at the shutdown comes back (an earlier follow-up may too).
    check("7 被打断的任务自动接着做", any("Movies" in c["prompt"] for c in resumed), [c["prompt"][:80] for c in calls()[c0:]])
    for c in resumed:
        what = "~/Movies 里超过 1GB 的有 4 个视频，清单在 ~/Desktop/movies.md（中途被打断过，是接着做完的）。" if "Movies" in c["prompt"] else "补完了，要求的几部分都齐了（中途被打断过，是接着做完的）。"
        release(c["n"], "接着做完", answer=what)

    settle()
    # 8. the lid closed (sleep) while a task runs; it fails after the wake
    c0 = len(calls())
    say("帮我把 ~/Music 里重复的歌找出来列个清单，先别删。")
    f = calls()[c0:]
    check("8 睡眠前派出了任务", bool(f))
    if f:
        time.sleep(2)
        op({"op": "sleep", "seconds": 1})
        n0 = nmsgs()
        said, used, new = release(f[0]["n"], "睡眠后网络超时", error="网络请求超时（连接已断开）")
        resumed = [c for c in new if c["prompt"].startswith("【接着做被打断的任务】")]
        check("8 睡眠打断的任务自动接着做", len(resumed) == 1 and "睡眠" in resumed[0]["prompt"] and "Music" in resumed[0]["prompt"], [c["prompt"][:120] for c in new])
        check("8 没有把它当失败报给用户", not any("失败" in x or "超时" in x for x in said), said)
        for c in resumed:
            release(c["n"], "接着做完", answer="找到 12 组重复的歌，清单在 ~/Desktop/dups.md，没删任何文件（中途被打断过，是接着做完的）。")
        dump = op({"op": "dump"})
        check("8 最后任务是完成状态", any(t["state"] == "Done" for t in dump["tasks"] if "Music" in t["question"]), [t for t in dump["tasks"] if "Music" in t["question"]])
    final = op({"op": "dump"})
finally:
    if app and app.poll() is None:
        app.terminate()

ok = sum(1 for c in checks if c[1])
lines = [f"# tasksim: {ok}/{len(checks)} passed\n"]
for name, good, detail in checks:
    lines.append(f"- {'✅' if good else '❌'} {name}" + ("" if good else f"\n  - `{detail[:400]}`"))
lines.append("\n## tasks\n")
for t in final["tasks"]:
    lines.append(f"- {t['title']} · {t['state']} · {(t['error'] or '')}")
open(os.path.join(WORK, "report.md"), "w").write("\n".join(lines) + "\n")
open(os.path.join(WORK, "transcript.md"), "w").write("\n\n---\n\n".join(transcript) + "\n")
log("\n".join(lines))
