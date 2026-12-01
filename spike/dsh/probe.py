"""Spike: drive the bundled dsh runtime directly over stdio JSON-RPC (what a Rust/Tauri
sidecar host would do) and measure cold start, memory, and streaming granularity.

Usage:
  .venv/bin/python -I probe.py init            # startup + memory only, no API key needed
  .venv/bin/python -I probe.py prompt "问题"    # full turn, needs DEEPSEEK_API_KEY (env or .env)
  .venv/bin/python -I probe.py direct "问题"    # direct DeepSeek API streaming TTFT for comparison
"""
import json, os, queue, subprocess, sys, threading, time, uuid, urllib.request
from pathlib import Path

HERE = Path(__file__).resolve().parent
sys.path.insert(0, str(next((HERE / ".venv/lib").glob("python*/site-packages"))))
from deepseek_harness_runtime import resolve_bundled_launch_args  # noqa: E402

MODEL = os.environ.get("DSH_MODEL", "deepseek-v4-flash")
LOG = HERE / "probe-log.jsonl"


def load_key():
    if os.environ.get("DEEPSEEK_API_KEY"):
        return os.environ["DEEPSEEK_API_KEY"]
    env = HERE / ".env"
    if env.exists():
        for line in env.read_text().splitlines():
            if line.startswith("DEEPSEEK_API_KEY="):
                return line.split("=", 1)[1].strip().strip('"')
    return None


def rss_mb(pid):
    out = subprocess.run(["ps", "-o", "rss=", "-p", str(pid)], capture_output=True, text=True).stdout.strip()
    return round(int(out) / 1024, 1) if out else None


class Rpc:
    def __init__(self, env):
        self.t0 = time.perf_counter()
        home = HERE / "dsh-home"
        home.mkdir(exist_ok=True)
        env = {**os.environ, **env, "DSH_HOME": str(home)}
        self.p = subprocess.Popen([*resolve_bundled_launch_args(), "--profile", "sdk"], cwd=HERE,
                                  stdin=subprocess.PIPE, stdout=subprocess.PIPE, stderr=subprocess.PIPE,
                                  text=True, encoding="utf-8", bufsize=1, env=env)
        self.q = queue.Queue()
        self.log = LOG.open("w")
        threading.Thread(target=self._read, daemon=True).start()
        threading.Thread(target=lambda: [self.log.write(json.dumps({"stderr": l.rstrip()}) + "\n") for l in self.p.stderr],
                         daemon=True).start()

    def now(self):
        return time.perf_counter() - self.t0

    def _read(self):
        for line in self.p.stdout:
            t = self.now()
            try:
                msg = json.loads(line)
            except json.JSONDecodeError:
                msg = {"raw": line.rstrip()}
            self.log.write(json.dumps({"t": round(t, 4), "msg": msg}, ensure_ascii=False) + "\n")
            self.log.flush()
            self.q.put((t, msg))

    def send(self, method, params=None, id_=True):
        m = {"jsonrpc": "2.0", "method": method}
        if id_:
            m["id"] = str(uuid.uuid4())
        if params is not None:
            m["params"] = params
        self.p.stdin.write(json.dumps(m, ensure_ascii=False) + "\n")
        self.p.stdin.flush()
        return m.get("id")

    def wait_response(self, rid, timeout=60, on_other=None):
        end = time.time() + timeout
        while time.time() < end:
            try:
                t, msg = self.q.get(timeout=0.5)
            except queue.Empty:
                continue
            if msg.get("id") == rid and ("result" in msg or "error" in msg):
                return t, msg
            if on_other:
                on_other(t, msg)
        raise TimeoutError(rid)

    def close(self):
        try:
            rid = self.send("shutdown")
            self.wait_response(rid, timeout=3)
        except Exception:
            pass
        self.p.terminate()
        self.p.wait(5)


def init(rpc):
    rid = rpc.send("initialize", {"cwd": str(HERE), "provider": "deepseek-official", "model": MODEL})
    t, msg = rpc.wait_response(rid, timeout=60)
    print(f"initialize response at {t*1000:.0f} ms  ->  {json.dumps(msg)[:200]}")
    print(f"RSS after init: {rss_mb(rpc.p.pid)} MB")
    return t


def cmd_init():
    rpc = Rpc({})
    try:
        init(rpc)
        time.sleep(2)
        print(f"RSS idle +2s: {rss_mb(rpc.p.pid)} MB")
    finally:
        rpc.close()


def summarize_event(msg):
    p = msg.get("params", {}) or {}
    ev = p.get("event") if isinstance(p.get("event"), dict) else None
    kind = f"{msg.get('method')}:{ev.get('type')}" if ev else str(msg.get("method") or ("response" if "id" in msg else "?"))
    return kind


def cmd_prompt(question):
    key = load_key()
    if not key:
        sys.exit("No DEEPSEEK_API_KEY in env or spike/dsh/.env")
    rpc = Rpc({"DEEPSEEK_API_KEY": key})
    try:
        t_init = init(rpc)
        sid = f"session-{uuid.uuid4().hex}"
        for turn in range(int(os.environ.get("TURNS", "1"))):
            print(f"\n--- turn {turn + 1}")
            one_turn(rpc, sid, question if turn == 0 else "再用一句话说说四次挥手。", t_init)
    finally:
        rpc.close()


def one_turn(rpc, sid, question, t_init):
    if True:
        t_send = rpc.now()
        rid = rpc.send("session/prompt", {"sessionId": sid, "contentBlocks": [{"type": "text", "text": question}]})
        firsts, counts, done = {}, {}, threading.Event()

        def on_other(t, msg):
            k = summarize_event(msg)
            firsts.setdefault(k, t - t_send)
            counts[k] = counts.get(k, 0) + 1
            p = msg.get("params") or {}
            if msg.get("method") == "session.status" and p.get("sessionId") == sid and p.get("status") == "idle":
                done.set()

        t, resp = rpc.wait_response(rid, timeout=60, on_other=on_other)
        print(f"session/prompt response after {(t - t_send)*1000:.0f} ms: {json.dumps(resp)[:160]}")
        end = time.time() + 120
        while not done.is_set() and time.time() < end:
            try:
                t, msg = rpc.q.get(timeout=0.5)
                on_other(t, msg)
            except queue.Empty:
                pass
        print(f"turn finished after {(rpc.now() - t_send)*1000:.0f} ms (init took {t_init*1000:.0f} ms)")
        print(f"RSS after turn: {rss_mb(rpc.p.pid)} MB")
        print("event kind  |  first seen (ms after prompt)  |  count")
        for k, v in sorted(firsts.items(), key=lambda kv: kv[1]):
            print(f"  {k:55s} {v*1000:8.0f}  x{counts[k]}")


def cmd_direct(question):
    key = load_key()
    if not key:
        sys.exit("No DEEPSEEK_API_KEY in env or spike/dsh/.env")
    base = os.environ.get("DEEPSEEK_BASE_URL", "https://api.deepseek.com")
    body = json.dumps({"model": MODEL, "stream": True, "messages": [{"role": "user", "content": question}]}).encode()
    req = urllib.request.Request(f"{base}/chat/completions", data=body, method="POST",
                                 headers={"Authorization": f"Bearer {key}", "Content-Type": "application/json"})
    t0 = time.perf_counter()
    first, n = None, 0
    with urllib.request.urlopen(req, timeout=60) as r:
        t_head = time.perf_counter() - t0
        for line in r:
            if not line.startswith(b"data: ") or line.strip() == b"data: [DONE]":
                continue
            d = json.loads(line[6:])
            delta = (d.get("choices") or [{}])[0].get("delta", {})
            if delta.get("content") or delta.get("reasoning_content"):
                n += 1
                first = first or time.perf_counter() - t0
    print(f"direct: headers {t_head*1000:.0f} ms, first token {first*1000:.0f} ms, "
          f"total {(time.perf_counter()-t0)*1000:.0f} ms, {n} delta chunks")


if __name__ == "__main__":
    cmd = sys.argv[1] if len(sys.argv) > 1 else "init"
    q = sys.argv[2] if len(sys.argv) > 2 else "用一句话解释什么是 TCP 三次握手。"
    {"init": cmd_init, "prompt": lambda: cmd_prompt(q), "direct": lambda: cmd_direct(q)}[cmd]()
