"""Restart check: tasks the app quit in the middle of (a laptop shut down, killed
with no clean exit) are picked up again after startup, and Fairy says so. Same
sandbox and helpers as run.py.

    python3 -I eval/tasksim/restart.py <work dir>"""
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

def find(pred, among):
    for c in among:
        if pred(c["prompt"]):
            return c["n"]
    return None

checks = []
def check(name, ok, detail=""):
    checks.append((name, bool(ok), str(detail)))
    log(("PASS " if ok else "FAIL ") + name + ("" if ok else f"  -- {str(detail)[:400]}"))

try:
    launch()
    say("帮我同时做两件事：一，把 ~/Downloads 里的 PDF 按年份分到子文件夹里；二，把 ~/code/rikka 项目里所有 TODO 注释整理成清单 ~/Desktop/todo.md。")
    first = calls()
    check("派出两个任务", len(first) == 2, [c["prompt"][:50] for c in first])
    n_before = nmsgs()
    # The laptop shuts down: no clean exit.
    app.kill(); app.wait(timeout=30)
    launch()
    time.sleep(6); op({"op": "wait"})
    said, _ = fairy_since(n_before)
    transcript.append(f"*〔电脑关机，重新开机〕*\n\n**Fairy（主动）**：{' / '.join(said) or '（没说话）'}")
    log("after restart Fairy:", said)
    check("重启后 Fairy 主动说了任务被打断、在接着做", bool(said), said)
    again = calls()[len(first):]
    resumed = [c for c in again if c["prompt"].startswith("【接着做被打断的任务】")]
    check("两个任务都被接着做", len(resumed) == 2, [c["prompt"][:80] for c in again])
    check("接续说明里带着原来的任务", all(any(k in c["prompt"] for k in ("PDF", "TODO")) for c in resumed), [c["prompt"][:300] for c in resumed])
    dump = op({"op": "dump"})
    check("任务状态回到进行中", sum(t["state"] == "Running" for t in dump["tasks"]) == 2, dump["tasks"])
    for c in resumed:
        what = "PDF 已按年份分好（中途被打断过，是接着做完的）。" if "PDF" in c["prompt"] else "todo.md 写好了，共 23 条（中途被打断过，是接着做完的）。"
        said, used, new = release(c["n"], "接着做完", answer=what)
        check("接着做完后 Fairy 汇报了结果", bool(said), said)
    # Once more: finished tasks are not picked up again. First let everything still
    # going (follow-ups Fairy sent) finish.
    for _ in range(6):
        left = [c for c in calls() if not os.path.exists(os.path.join(DRIVE, "agent", f"{c['n']}.json"))]
        if not left:
            break
        for c in left:
            answer(c["n"], answer="补好了，要求的都齐了。")
        time.sleep(2); op({"op": "wait"})
    c0 = len(calls())
    app.kill(); app.wait(timeout=30)
    launch()
    time.sleep(6); op({"op": "wait"})
    check("已完成的任务重启后不会再被接着做", len(calls()) == c0, calls()[c0:])
finally:
    if app and app.poll() is None:
        app.terminate()

ok = sum(1 for c in checks if c[1])
lines = [f"# restart: {ok}/{len(checks)} passed\n"] + [f"- {'✅' if g else '❌'} {n}" + ("" if g else f"\n  - `{d[:400]}`") for n, g, d in checks]
open(os.path.join(WORK, "report.md"), "w").write("\n".join(lines) + "\n")
open(os.path.join(WORK, "transcript.md"), "w").write("\n\n---\n\n".join(transcript) + "\n")
log("\n".join(lines))
