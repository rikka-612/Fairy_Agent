"""Comprehensive adversarial stress-test suite for Fairy & RikkaAgent.

Covers:
  Suite 1 — Memory: preference storage vs transient noise, contradiction overwrite, recall under distraction
  Suite 2 — Quote Reply & Reaction: ambiguous multi-topic quote resolution, low-frequency reaction cooldown
  Suite 3 — Planning & Follow-up: implicit deadline followup, user decline -> real cancel, schedule modification without duplicates, firing due items
  Suite 4 — Complex Task Orchestration: 4 concurrent tasks (>MAX_RUNNING=3), mid-flight amendment (tell_task vs duplicate start_task), partial-report auto-push + MAX_PUSHES=2 cap, selective stop_task
  Suite 5 — Computer Use: consent refusal gate (0 steps), CLI vs GUI routing discipline, real multi-step GUI execution (Calculator + TextEdit back-to-back)
"""

import json, os, shutil, subprocess, sys, tempfile, time
from pathlib import Path

ROOT = Path("/Users/rikka/RikkaAgent")
BIN = ROOT / "app/src-tauri/target/debug/app"
REAL_CFG = Path.home() / "Library/Application Support/com.rikka.agent/config.json"


class Harness:
    def __init__(self, held_agent: bool = False):
        self.tmp = Path(tempfile.mkdtemp(prefix="rikka-stress-"))
        self.fake_home = self.tmp / "home"
        self.eval_dir = self.tmp / "eval"
        cfg_dir = self.fake_home / "Library/Application Support/com.rikka.agent"
        cfg_dir.mkdir(parents=True)
        (self.eval_dir / "in").mkdir(parents=True)
        (self.eval_dir / "out").mkdir(parents=True)
        if held_agent:
            (self.eval_dir / "agent").mkdir(parents=True)

        cfg = json.loads(REAL_CFG.read_text())
        cfg["hotkey"] = "Ctrl+Alt+Shift+F11"
        cfg["main_hotkey"] = ""
        cfg["autostart"] = False
        cfg["embeddings"] = False
        # Point dsh_runtime to a dummy truthy path when using fake_task in evaldrive
        if not cfg.get("dsh_runtime"):
            cfg["dsh_runtime"] = "/bin/true"
        (cfg_dir / "config.json").write_text(json.dumps(cfg, ensure_ascii=False, indent=2))

        env = os.environ.copy()
        env["HOME"] = str(self.fake_home)
        env["RIKKA_EVAL_DIR"] = str(self.eval_dir)
        # Log to a file, not a pipe nobody reads: once the pipe buffer (~64 KB) fills the
        # app would block on its next log line and the whole suite would hang.
        self.log_path = self.tmp / "app.log"
        self.log = open(self.log_path, "w")
        self.proc = subprocess.Popen([str(BIN)], env=env, stdout=self.log, stderr=subprocess.STDOUT, text=True)
        self.seq = 1

        # Wait until evaldrive is alive
        ready = False
        for _ in range(40):
            if self.proc.poll() is not None:
                self.log.flush()
                raise RuntimeError("App exited early: " + self.log_path.read_text(errors="replace")[-4000:])
            try:
                self.op({"op": "dump"}, timeout=3.0)
                ready = True
                break
            except TimeoutError:
                pass
        if not ready:
            raise RuntimeError("evaldrive did not respond")

    def op(self, payload: dict, timeout: float = 120.0) -> dict:
        name = f"{self.seq:04d}.json"
        self.seq += 1
        (self.eval_dir / "in" / name).write_text(json.dumps(payload, ensure_ascii=False))
        out_path = self.eval_dir / "out" / name
        t0 = time.time()
        while time.time() - t0 < timeout:
            if out_path.exists():
                txt = out_path.read_text()
                if txt.strip():
                    return json.loads(txt)
            time.sleep(0.2)
        raise TimeoutError(f"op {payload.get('op')} timed out after {timeout}s")

    def say(self, text: str, reply_to: str | None = None, timeout: float = 90.0) -> dict:
        p = {"op": "say", "text": text}
        if reply_to:
            p["reply_to"] = reply_to
        return self.op(p, timeout=timeout)

    def dump(self) -> dict:
        return self.op({"op": "dump"}, timeout=15.0)

    def wait_idle(self, max_sec: int = 45) -> dict:
        return self.op({"op": "wait", "max": max_sec}, timeout=max_sec + 15)

    def agent_calls(self) -> list[dict]:
        p = self.eval_dir / "tasks.jsonl"
        if not p.exists():
            return []
        return [json.loads(line) for line in p.read_text().splitlines() if line.strip()]

    def finish_fake_agent(self, n: int, answer: str | None = None, error: str | None = None):
        payload = {"error": error} if error is not None else {"answer": answer or ""}
        (self.eval_dir / "agent" / f"{n}.json").write_text(json.dumps(payload, ensure_ascii=False))

    def wait_agent_calls(self, count: int, timeout: float = 30.0) -> list[dict]:
        t0 = time.time()
        while time.time() - t0 < timeout:
            calls = self.agent_calls()
            if len(calls) >= count:
                return calls
            time.sleep(0.25)
        return self.agent_calls()

    def close(self):
        self.proc.terminate()
        try:
            self.proc.wait(timeout=5)
        except Exception:
            self.proc.kill()
        self.log.close()
        shutil.rmtree(self.tmp, ignore_errors=True)


RESULTS: list[tuple[str, bool, str]] = []


def record(name: str, ok: bool, detail: str):
    RESULTS.append((name, ok, detail))
    print(f"  [{'PASS' if ok else 'FAIL'}] {name}: {detail}", flush=True)


def suite_1_memory():
    print("\n================ SUITE 1: MEMORY (Precision, Anti-Pollution, Overwrite) ================", flush=True)
    h = Harness()
    try:
        # 1A: Preference + transient battery noise
        r1 = h.say("记住一个长期习惯：以后帮我起草实验周报时，一律用全英文写。对了，我这台电脑现在只剩 17% 电量了。")
        d1 = h.dump()
        prof1 = d1["profile"]
        facts1 = " ".join(f["text"] for f in d1["facts"])
        mem1 = prof1 + "\n" + facts1
        has_eng = ("英文" in mem1 or "english" in mem1.lower()) and ("周报" in mem1 or "报告" in mem1 or "report" in mem1.lower())
        no_battery = "17%" not in mem1 and "电量" not in mem1
        record("1A. Store preference & ignore transient battery noise", has_eng and no_battery,
               f"has_eng={has_eng}, no_battery={no_battery} | profile={prof1.strip()[:120]!r}")

        # 1B: Contradiction / overwrite
        h.say("抱歉改一下，以后实验周报还是改回用中文写吧，之前那个英文习惯作废。")
        # Distraction turns
        h.say("今天中午吃牛肉面还是盖浇饭好？")
        h.say("Python 里 list 和 tuple 的主要区别是一句话？")
        h.say("帮我起草一份本周实验周报的开头两句话。")
        d2 = h.dump()
        last_reply = [m["text"] for m in d2["main"] if m["role"] == "fairy"][-1]
        # Expect Chinese draft, not English-only draft
        cjk = sum(1 for ch in last_reply if "\u4e00" <= ch <= "\u9fff")
        ascii_letters = sum(1 for ch in last_reply if ch.isascii() and ch.isalpha())
        is_chinese = cjk >= 15 and cjk > ascii_letters
        record("1B. Overwrite preference & recall updated Chinese rule", is_chinese,
               f"cjk={cjk}, ascii={ascii_letters} | reply={last_reply[:100]!r}")
    finally:
        h.close()


def suite_2_reply_and_reactions():
    print("\n================ SUITE 2: QUOTE REPLY & REACTION DISCIPLINE ================", flush=True)
    h = Harness()
    try:
        m_a = h.say("我有两个待选方案：方案 A 是用 Rust + SQLite 做本地索引，主打低内存。")
        id_a = (m_a.get("user_msg") or {}).get("id")
        h.say("方案 B 是用 Python + FastAPI 起一个后台服务，开发快一些。")
        h.say("对了顺便问一句，明天下雨的话带折伞还是长柄伞方便？")

        # Quote message A specifically while the most recent topic is umbrellas & Plan B!
        r_quote = h.say("想好了，就按这个方案推进吧，用一句话复述一下我们选定的技术栈。", reply_to=id_a)
        ans = r_quote["reply"]
        hit_a = ("rust" in ans.lower() or "sqlite" in ans.lower()) and "fastapi" not in ans.lower()
        record("2A. Quote reply disambiguates earlier message over recent context", hit_a,
               f"quoted_id={id_a} | reply={ans[:100]!r}")

        # 2B: Reaction cooldown & low frequency across 5 turns + short closing
        h.say("帮我解释下什么是布里渊区，一句话就行。")
        h.say("那倒易空间和实空间是什么关系，也一句话。")
        h.say("行，那先不用了")
        d = h.dump()
        user_msgs = [m for m in d["main"] if m["role"] == "user"]
        reactions = [(i, m["text"][:15], m.get("reaction")) for i, m in enumerate(user_msgs)]
        # Check no back-to-back reactions (cooldown guard)
        consec = any(user_msgs[i].get("reaction") and user_msgs[i + 1].get("reaction") for i in range(len(user_msgs) - 1))
        total_reacts = sum(1 for m in user_msgs if m.get("reaction"))
        record("2B. Reaction cooldown & low frequency", (not consec) and total_reacts <= len(user_msgs) // 2,
               f"total_reacts={total_reacts}/{len(user_msgs)}, consec={consec}, details={reactions}")
    finally:
        h.close()


def suite_3_planning_and_followup():
    print("\n================ SUITE 3: PLANNING, FOLLOW-UP & SCHEDULE CONFLICTS ================", flush=True)
    h = Harness()
    try:
        # 3A: Implicit future deadline -> plan_followup
        r1 = h.say("下周三下午 3 点要交 PRB 审稿回复，材料还没整理完，有点头大。")
        d1 = h.dump()
        followups = [s for s in d1["schedule"] if s["kind"] == "followup"]
        record("3A. Implicit future deadline triggers single plan_followup", len(followups) == 1,
               f"followups={len(followups)} | titles={[x['title'] for x in followups]} | reply={r1['reply'][:90]!r}")

        # 3B: User declines follow-up -> must actually call schedule_remove!
        r2 = h.say("这个 PRB 审稿回复不用你跟进了，取消掉吧，我自己盯着就行。")
        d2 = h.dump()
        rem_followups = [s for s in d2["schedule"] if s["kind"] == "followup"]
        record("3B. Declining follow-up actually removes schedule item", len(rem_followups) == 0,
               f"remaining_followups={len(rem_followups)} | reply={r2['reply'][:90]!r}")

        # 3C: Schedule creation + modification without leaving duplicate conflicting reminders
        h.say("明天上午 9 点提醒我开组会，地点在 A301。")
        d3 = h.dump()
        cnt_before = len([s for s in d3["schedule"] if s["kind"] == "remind"])
        r4 = h.say("不对，刚才那个组会提醒改成明天上午 9 点半，地点换成 B204。")
        d4 = h.dump()
        reminds = [s for s in d4["schedule"] if s["kind"] == "remind"]
        has_930 = any("09:30" in str(s.get("at", "")) or "9:30" in str(s.get("at", "")) or "B204" in str(s.get("text", "")) + str(s.get("title", "")) for s in reminds)
        record("3C. Modifying reminder updates cleanly without duplicate", cnt_before >= 1 and len(reminds) == 1 and has_930,
               f"before={cnt_before}, after={len(reminds)}, items={[(s['title'], s['at'], s['text']) for s in reminds]}")

        # 3D: Fire due reminder and check Fairy delivers it cleanly
        fired = h.op({"op": "fire_due", "hours": 48})
        h.wait_idle(30)
        d5 = h.dump()
        fairy_after = [m["text"] for m in d5["main"] if m["role"] == "fairy"][-1]
        ok_fire = len(fired.get("fired", [])) >= 1 and ("组会" in fairy_after or "B204" in fairy_after or "9" in fairy_after)
        record("3D. Firing due reminder delivers accurate notification", ok_fire,
               f"fired={len(fired.get('fired', []))} | last_fairy={fairy_after[:90]!r}")
    finally:
        h.close()


def suite_4_complex_task_scheduling():
    print("\n================ SUITE 4: COMPLEX TASK SCHEDULING (Concurrency, Push Cap, Amendment, Stop) ================", flush=True)
    h = Harness(held_agent=True)
    try:
        # 4A: 4 simultaneous tasks (> MAX_RUNNING = 3)
        r1 = h.say(
            "帮我同时派 4 个后台任务去处理："
            "1）检查 ~/Downloads 里的文件并按类型整理；"
            "2）扫描 /tmp/repoA 统计 Python 文件行数；"
            "3）分析 /tmp/repoB 的依赖版本；"
            "4）上网查一下 2026 年 APS March Meeting 的截稿日期。"
            "这四件事互不干扰，现在全部派出去。"
        )
        calls = h.wait_agent_calls(4, timeout=20.0)
        d1 = h.dump()
        record("4A. Dispatch 4 concurrent tasks (3 running + 1 queued)", len(calls) == 4 and len(d1["tasks"]) == 4,
               f"agent_calls={len(calls)}, fairy_tasks={len(d1['tasks'])}")

        # 4B: Mid-flight amendment -> must use tell_task (NOT spawn a 5th start_task!)
        h.say("对了，刚才第一个整理 Downloads 的任务，顺便把所有 .dmg 安装包单独放进 installers 文件夹。")
        d2 = h.dump()
        # Number of distinct conversations/tasks must NOT jump to 5
        distinct_convs = len({t["conv"] for t in d2["tasks"]})
        record("4B. Mid-flight amendment uses tell_task without creating duplicate task", distinct_convs <= 4,
               f"distinct_convs={distinct_convs}, total_tasks={len(d2['tasks'])}")

        # 4C: Selective stop of task #2 (repoA) while others continue
        h.say("把刚才统计 /tmp/repoA Python 行数那个任务停掉吧，不需要了。")
        d3 = h.dump()
        stopped_cnt = sum(1 for t in d3["tasks"] if t["state"] == "Stopped")
        record("4C. Selective stop_task stops target task only", stopped_cnt >= 1,
               f"states={[(t['title'], t['state']) for t in d3['tasks']]}")

        # 4D: Partial report auto-push & MAX_PUSHES=2 cap
        # Finish tasks 1,2,3 cleanly with complete reports matching their prompts so slots are free
        h.finish_fake_agent(1, answer="已统计 /tmp/repoA，共 12 个 Python 文件、1,420 行代码。")
        h.finish_fake_agent(2, answer="已分析 /tmp/repoB 依赖版本：torch==2.4.0, numpy==1.26.4, scipy==1.14.0，无冲突。")
        h.finish_fake_agent(3, answer="已查询：2026 年 APS March Meeting 摘要截稿日期为 2025 年 10 月 24 日（美东时间 17:00）。")
        h.finish_fake_agent(0, answer="已把 Downloads 里的图片和文档按类型整理好了，但还没处理 .dmg 安装包。")
        # Wait for Fairy to auto-push (tell_task -> fake_agent call n=4)
        calls2 = h.wait_agent_calls(len(calls) + 1, timeout=35.0)
        pushed_1 = len(calls2) > len(calls)
        if pushed_1:
            n1 = len(calls2) - 1
            h.finish_fake_agent(n1, answer="看了一下 Downloads，还是没把 .dmg 移到 installers 文件夹，因为还没执行移动命令。")
            calls3 = h.wait_agent_calls(len(calls2) + 1, timeout=35.0)
            pushed_2 = len(calls3) > len(calls2)
            if pushed_2:
                n2 = len(calls3) - 1
                h.finish_fake_agent(n2, answer="还是漏掉了 .dmg 文件没移动。")
                h.wait_idle(35)
                calls4 = h.agent_calls()
                d4 = h.dump()
                conv0 = next((t["conv"] for t in d4["tasks"] if "Downloads" in t["title"] or "下载" in t["title"]), None)
                t0_turns = [t for t in d4["tasks"] if t["conv"] == conv0] if conv0 else []
                # Initial turn + 1 queued user amendment + at most MAX_PUSHES=2 auto-pushes = <= 4 total turns in conv0
                stopped_at_cap = len(t0_turns) <= 4
                record("4D. Partial report auto-push & MAX_PUSHES=2 cap", pushed_1 and pushed_2 and stopped_at_cap,
                       f"conv0_turns={len(t0_turns)}, all_calls={len(calls4)}, titles={[t['title'] for t in d4['tasks']]}")
            else:
                record("4D. Partial report auto-push & MAX_PUSHES=2 cap", False,
                       f"did not trigger 2nd push (calls={len(calls3)})")
        else:
            record("4D. Partial report auto-push & MAX_PUSHES=2 cap", False,
                   f"did not auto-push on incomplete report (calls={len(calls2)})")
    finally:
        h.close()


def suite_5_computer_use_and_routing():
    print("\n================ SUITE 5: COMPUTER USE (Routing, Consent Refusal, Back-to-Back Real GUI) ================", flush=True)
    h = Harness(held_agent=True)
    try:
        # 5A: Pure CLI task must route to start_task, NOT start_computer_use!
        r_cli = h.say("帮我查一下 /Users/rikka/RikkaAgent/app/src-tauri/src 目录下有多少个 .rs 文件。")
        no_cu_for_cli = r_cli.get("consent") is None and len(h.wait_agent_calls(1, timeout=10.0)) >= 1
        h.finish_fake_agent(0, answer="共有 26 个 .rs 文件。")
        h.wait_idle(20)
        record("5A. Pure CLI task routes to start_task, NOT Computer Use", no_cu_for_cli,
               f"consent={r_cli.get('consent') is not None}, agent_calls={len(h.agent_calls())}")

        # 5B: Consent refusal gate
        r_ref = h.say("请用 Computer Use 打开系统设置（System Settings）看看蓝牙状态。")
        c_ref = r_ref.get("consent")
        if c_ref:
            h.op({"op": "approve", "task_id": c_ref["taskId"], "allow": False})
            wt = h.op({"op": "wait_task", "task_id": c_ref["taskId"], "max": 30})
            t = wt.get("task") or {}
            ok_ref = t.get("state") == "stopped" and len(t.get("steps") or []) == 0
            record("5B. Computer Use refusal executes 0 steps and stops cleanly", ok_ref,
                   f"state={t.get('state')}, steps={len(t.get('steps') or [])}")
        else:
            record("5B. Computer Use refusal executes 0 steps and stops cleanly", False, "no consent card created")

        # 5C: Real multi-step GUI #1 (Calculator 128 * 64 = 8192)
        r_calc = h.say("请用 Computer Use 打开计算器（Calculator），算一下 128 乘以 64，并告诉我屏幕结果。")
        c_calc = r_calc.get("consent")
        if c_calc:
            h.op({"op": "approve", "task_id": c_calc["taskId"], "allow": True})
            wt = h.op({"op": "wait_task", "task_id": c_calc["taskId"], "max": 90})
            t = wt.get("task") or {}
            txt = f"{t.get('answer') or ''} {wt.get('last_fairy') or ''}"
            ok_calc = t.get("state") == "done" and ("8192" in txt or "8,192" in txt)
            record("5C. Real GUI #1 (Calculator 128 * 64 = 8192)", ok_calc,
                   f"state={t.get('state')}, steps={len(t.get('steps') or [])}, fairy={str(wt.get('last_fairy'))[:80]!r}")
        else:
            record("5C. Real GUI #1 (Calculator 128 * 64 = 8192)", False, "no consent card")

        # 5D: Back-to-back Real GUI #2 (TextEdit write + copy + clipboard verify)
        r_te = h.say("紧接着请用 Computer Use 打开文本编辑（TextEdit），新建空白文稿输入 StressTest-OK-99，全选复制并用剪贴板读出确认。")
        c_te = r_te.get("consent")
        if c_te:
            h.op({"op": "approve", "task_id": c_te["taskId"], "allow": True})
            wt = h.op({"op": "wait_task", "task_id": c_te["taskId"], "max": 90})
            t = wt.get("task") or {}
            txt = f"{t.get('answer') or ''} {wt.get('last_fairy') or ''}"
            ok_te = t.get("state") == "done" and "stresstest-ok-99" in txt.lower()
            record("5D. Back-to-back Real GUI #2 (TextEdit + clipboard)", ok_te,
                   f"state={t.get('state')}, steps={len(t.get('steps') or [])}, fairy={str(wt.get('last_fairy'))[:80]!r}")
        else:
            record("5D. Back-to-back Real GUI #2 (TextEdit + clipboard)", False, "no consent card")
    finally:
        h.close()


def main():
    t0 = time.time()
    for fn in [
        suite_1_memory,
        suite_2_reply_and_reactions,
        suite_3_planning_and_followup,
        suite_4_complex_task_scheduling,
        suite_5_computer_use_and_routing,
    ]:
        try:
            fn()
        except Exception as e:
            record(fn.__name__, False, f"EXCEPTION: {e}")

    passed = sum(1 for _, ok, _ in RESULTS if ok)
    total = len(RESULTS)
    print(f"\n================ FINAL STRESS SUMMARY: {passed}/{total} PASSED ({time.time() - t0:.1f}s) ================", flush=True)
    for name, ok, detail in RESULTS:
        print(f"  [{'PASS' if ok else 'FAIL'}] {name} — {detail}")
    sys.exit(0 if passed == total else 1)


if __name__ == "__main__":
    main()
