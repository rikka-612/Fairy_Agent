"""Cancellable, tool-free Codex transport for the Live Windows benchmark.

Keep one in-flight turn per worker. The reader may request interruption, but
only the owner writes to the model transport and drains the terminal event.
"""
import json
import queue
import sys
import threading
import time
from director_latency import Timed


def requests():
    packets = queue.Queue()

    def read():
        active, cancelled = None, None
        try:
            for line in sys.stdin:
                req = json.loads(line)
                if "cancel" in req:
                    if cancelled is not None and req["cancel"] == active:
                        cancelled.set()
                    continue
                active, cancelled = req.get("id"), threading.Event()
                packets.put((req, cancelled))
        finally:
            packets.put(None)

    t = threading.Thread(target=read, daemon=True)
    t.start()
    while (packet := packets.get()) is not None:
        yield packet
    t.join()


class Cancellable(Timed):
    cancelled = None
    turn = None
    interrupted = False

    def measure(self):
        self.turn = None
        self.interrupted = False
        super().measure()

    def rpc(self, method, params, timeout=60):
        if method in ("thread/start", "turn/start") and self.cancelled.is_set():
            raise InterruptedError("superseded before model start")
        result = super().rpc(method, params, timeout)
        if method == "turn/start":
            self.turn = result["turn"]["id"]
        return result

    def event(self, deadline):
        if self.turn is None:
            return super().event(deadline)
        while True:
            if self.cancelled.is_set() and not self.interrupted:
                self.send({"method":"turn/interrupt","id":-self.seq,
                           "params":{"threadId":self.thread,"turnId":self.turn}})
                self.interrupted = True
                self.mark("interrupt_sent")
            try:
                return super().event(min(deadline, time.monotonic()+0.04))
            except TimeoutError:
                if time.monotonic() >= deadline:
                    raise
