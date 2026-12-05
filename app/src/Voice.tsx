import { useEffect, useRef, useState } from "react";
import { invoke } from "@tauri-apps/api/core";
import { listen } from "@tauri-apps/api/event";

/** Voice input (voice.rs): local Whisper. Hold Space in the input to talk, or click the mic. */
export type VoicePhase = "idle" | "starting" | "downloading" | "recording" | "transcribing";
type Status = { ready: boolean; downloading: boolean; recording: boolean };

/** Holding Space longer than this (a key repeat arrives) means talking, not a space. */
const HOLD_MS = 250;

/** `onDictated`: called when dictated text lands in the input (the message is then sent
 *  marked as voice input, so the model allows for transcription errors). */
export function useVoice(
  inputRef: React.RefObject<HTMLTextAreaElement | null>,
  setInput: (f: (v: string) => string) => void,
  onDictated?: () => void,
) {
  const [phase, setPhaseState] = useState<VoicePhase>("idle");
  const [pct, setPct] = useState(0);
  const [level, setLevel] = useState(0);
  const [error, setError] = useState<string | null>(null);
  const phaseRef = useRef<VoicePhase>("idle");
  const setPhase = (p: VoicePhase) => {
    phaseRef.current = p;
    setPhaseState(p);
  };
  // Space pressed: when, and where the caret was (the typed space is taken back if it
  // turns out to be a hold).
  const space = useRef<{ t0: number; caret: number } | null>(null);
  const viaHold = useRef(false);
  const afterStart = useRef<"stop" | "cancel" | null>(null);

  useEffect(() => {
    invoke<Status>("voice_status")
      .then((s) => s.downloading && setPhase("downloading"))
      .catch(() => {});
    const uns = [
      listen<{ pct: number }>("voice:download", ({ payload }) => {
        setPct(payload.pct);
        if (phaseRef.current === "idle") setPhase("downloading");
      }),
      listen("voice:ready", () => {
        if (phaseRef.current === "downloading") setPhase("idle");
        setError(null);
      }),
      listen<string>("voice:error", ({ payload }) => {
        if (phaseRef.current === "downloading") setPhase("idle");
        setError(payload);
      }),
      listen<number>("voice:level", ({ payload }) => setLevel(payload)),
    ];
    return () => uns.forEach((u) => u.then((f) => f()));
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, []);

  /** Put the words where the caret is. */
  const insert = (text: string) => {
    const el = inputRef.current;
    if (!text) return;
    onDictated?.();
    setInput((v) => {
      const at = el ? Math.min(el.selectionStart ?? v.length, v.length) : v.length;
      const before = v.slice(0, at);
      const sep = before && !/\s$/.test(before) && /^[A-Za-z0-9]/.test(text) ? " " : "";
      const next = before + sep + text + v.slice(at);
      requestAnimationFrame(() => {
        if (!el) return;
        el.focus();
        const pos = at + sep.length + text.length;
        el.setSelectionRange(pos, pos);
      });
      return next;
    });
  };

  const start = async () => {
    if (phaseRef.current !== "idle") return;
    setError(null);
    afterStart.current = null;
    setPhase("starting");
    const s = await invoke<Status>("voice_status").catch(() => null);
    if (!s || afterStart.current) {
      setPhase("idle");
      return;
    }
    if (!s.ready) {
      // The app fetches the model by itself after startup; still on its way.
      setPhase("downloading");
      invoke("voice_prepare").catch(() => {});
      return;
    }
    try {
      await invoke("voice_start");
      setPhase("recording");
      if (afterStart.current === "cancel") cancel();
      else if (afterStart.current === "stop") await stop();
    } catch (e) {
      setError(String(e));
      setPhase("idle");
    }
  };

  const stop = async () => {
    if (phaseRef.current === "starting") {
      if (!afterStart.current) afterStart.current = "stop";
      return;
    }
    if (phaseRef.current !== "recording") return;
    setPhase("transcribing");
    setLevel(0);
    try {
      insert((await invoke<string>("voice_stop")).trim());
    } catch (e) {
      setError(String(e));
    }
    setPhase("idle");
  };

  const cancel = () => {
    if (phaseRef.current === "starting") {
      afterStart.current = "cancel";
      return;
    }
    if (phaseRef.current !== "recording") return;
    invoke("voice_cancel").catch(() => {});
    setLevel(0);
    setPhase("idle");
  };

  const toggle = () => {
    if (phaseRef.current === "recording" || phaseRef.current === "starting") stop();
    else start();
  };

  /** From the input's keydown (after IME checks). Returns true when handled. */
  const onKeyDown = (e: React.KeyboardEvent<HTMLTextAreaElement>): boolean => {
    if ((phaseRef.current === "recording" || phaseRef.current === "starting") && e.key === "Escape") {
      e.preventDefault();
      cancel();
      return true;
    }
    if (e.key !== " " || e.metaKey || e.ctrlKey || e.altKey || e.shiftKey) return false;
    if (!e.repeat) {
      // A normal space for now (the default action types it).
      space.current = { t0: performance.now(), caret: e.currentTarget.selectionStart ?? 0 };
      return false;
    }
    // Held: no more spaces.
    e.preventDefault();
    const s = space.current;
    if (s && phaseRef.current === "idle" && !viaHold.current && performance.now() - s.t0 >= HOLD_MS) {
      viaHold.current = true;
      // Take back the space the first press typed.
      setInput((v) => (v[s.caret] === " " ? v.slice(0, s.caret) + v.slice(s.caret + 1) : v));
      requestAnimationFrame(() => inputRef.current?.setSelectionRange(s.caret, s.caret));
      start();
    }
    return true;
  };

  const endHold = () => {
    space.current = null;
    if (!viaHold.current) return;
    viaHold.current = false;
    void stop();
  };

  const onKeyUp = (e: React.KeyboardEvent<HTMLTextAreaElement>) => {
    if (e.key === " ") endHold();
  };

  return { phase, pct, level, error, toggle, onKeyDown, onKeyUp, onBlur: endHold };
}

export function MicButton({ v }: { v: ReturnType<typeof useVoice> }) {
  const title =
    v.phase === "recording"
      ? "正在听…（松开空格或再点一下结束，Esc 取消）"
      : v.phase === "transcribing"
        ? "正在转成文字…"
        : v.phase === "starting"
          ? "正在启动麦克风…"
          : v.phase === "downloading"
          ? `语音模型还在准备中（${v.pct}%），好了就能用`
          : v.error
            ? v.error
            : "语音输入：按住空格说话，松开结束（也可以点这里）";
  return (
    <button
      className={`mic mic-${v.phase} ${v.error ? "mic-err" : ""}`}
      onMouseDown={(e) => e.preventDefault()}
      onClick={v.toggle}
      title={title}
      aria-label="语音输入"
      style={{ "--mic-level": v.level } as React.CSSProperties}
    >
      {v.phase === "downloading" ? (
        <svg viewBox="0 0 20 20" width="18" height="18" className="mic-ring">
          <circle cx="10" cy="10" r="8" fill="none" stroke="currentColor" strokeOpacity="0.25" strokeWidth="2" />
          <circle
            cx="10"
            cy="10"
            r="8"
            fill="none"
            stroke="currentColor"
            strokeWidth="2"
            strokeDasharray={`${(v.pct / 100) * 50.3} 50.3`}
            transform="rotate(-90 10 10)"
            strokeLinecap="round"
          />
        </svg>
      ) : v.phase === "transcribing" ? (
        <span className="mic-spin" />
      ) : (
        <svg viewBox="0 0 16 16" width="14" height="14">
          <rect x="5.5" y="1.8" width="5" height="8" rx="2.5" fill="currentColor" />
          <path d="M3.5 7.5a4.5 4.5 0 0 0 9 0M8 12v2.2" fill="none" stroke="currentColor" strokeWidth="1.5" strokeLinecap="round" />
        </svg>
      )}
    </button>
  );
}
