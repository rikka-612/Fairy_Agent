import { useCallback, useEffect, useRef, useState } from "react";
import { Channel, invoke } from "@tauri-apps/api/core";
import { listen } from "@tauri-apps/api/event";

export type VoicePhase = "idle" | "starting" | "downloading" | "recording" | "transcribing";
type Status = { ready: boolean; downloading: boolean; recording: boolean; provider: "whisper" | "doubao" };
type Update =
  | {kind:"started"}
  | {kind:"level"; value:number}
  | {kind:"partial"|"final"|"done"|"error"; value:string};

const HOLD_MS = 250;

// Each recording has its own IPC channel. Live commits final sentences directly
// in Rust. Ordinary dictation inserts a single editable result on release.
export function useSpeech(session?: number, insert?: (text:string)=>void, enabled=true) {
  const [phase, setPhaseState] = useState<VoicePhase>("idle");
  const [provider,setProvider] = useState<Status["provider"]>();
  const [pct, setPct] = useState(0);
  const [level, setLevel] = useState(0);
  const [partial,setPartial] = useState("");
  const [error, setError] = useState<string | null>(null);
  const phaseRef = useRef<VoicePhase>("idle");
  const recording = useRef<string | null>(null);
  const starting = useRef(false);
  const pendingStop = useRef(false);
  const receive = useRef(insert);
  receive.current = insert;
  const setPhase = (p: VoicePhase) => {
    phaseRef.current = p;
    setPhaseState(p);
  };
  const reset = useCallback(()=>{
    recording.current=null;
    starting.current=false;
    pendingStop.current=false;
    setPartial(""); setLevel(0); setPhase("idle");
  },[]);
  const cancel = useCallback(()=>{
    const id=recording.current;
    if (!id) return;
    reset();
    void invoke("voice_cancel",{id}).catch(()=>{});
  },[reset]);

  useEffect(()=>{
    if(!enabled) return;
    let active=true;
    let revision = 0;
    const refresh = () => {
      const request = ++revision;
      void invoke<Status>("voice_status").then(s => {
        if (!active || request !== revision) return;
        setProvider(s.provider);
        setError(null);
        if (!session && (phaseRef.current === "idle" || phaseRef.current === "downloading"))
          setPhase(s.downloading ? "downloading" : "idle");
      }).catch(() => {});
    };
    const settings = listen("voice:settings", refresh);
    refresh();
    const uns = session ? [settings] : [
      settings,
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
      listen("panel:hide",cancel),
      listen("window:hidden",cancel,{target:"main"}),
    ];
    return ()=>{
      active=false;
      cancel();
      uns.forEach(u=>void u.then(f=>f()).catch(()=>{}));
    };
  },[session,cancel,enabled]);

  const stop = async () => {
    const id=recording.current;
    if(!id || phaseRef.current==="transcribing") return;
    if(starting.current){pendingStop.current=true;return;}
    setPhase("transcribing");
    setLevel(0);
    try { await invoke("voice_stop",{id}); }
    catch(e){ if(recording.current===id){reset();setError(String(e));} }
  };
  const start = async () => {
    if (!enabled || phaseRef.current !== "idle") return;
    setError(null);
    setPartial("");
    const id=crypto.randomUUID();
    recording.current=id;
    starting.current=true;
    setPhase("starting");
    try{
      if(!session && provider!=="doubao"){
        const s=await invoke<Status>("voice_status");
        if(recording.current!==id)return;
        setProvider(s.provider);
        if(s.provider==="whisper" && !s.ready){
          reset();setPhase("downloading");
          await invoke("voice_prepare");
          return;
        }
      }
      const onEvent=new Channel<Update>();
      onEvent.onmessage=e=>{
        if(recording.current!==id) return;
        switch(e.kind){
          case "started": if(phaseRef.current==="starting")setPhase("recording"); break;
          case "level": if(phaseRef.current==="recording")setLevel(e.value); break;
          case "partial": setPartial(e.value); break;
          case "final": setPartial(""); break;
          case "error": reset();setError(e.value);break;
          case "done": reset();if(!session && e.value.trim()) receive.current?.(e.value.trim());break;
        }
      };
      await invoke("voice_start",{id,session:session ?? null,onEvent});
      if(recording.current!==id){
        void invoke("voice_cancel",{id}).catch(()=>{});
        return;
      }
      starting.current=false;
      if(pendingStop.current) await stop();
    }catch(e){
      if(recording.current===id || (phaseRef.current as VoicePhase)==="downloading"){
        reset();setError(String(e));
      }
    }
  };
  const toggle = () => {
    if (phaseRef.current === "recording" || phaseRef.current === "starting") void stop();
    else void start();
  };
  return {phase,phaseRef,provider,pct,level,partial,error,start,stop,cancel,toggle};
}

export function useVoice(
  inputRef: React.RefObject<HTMLTextAreaElement | null>,
  setInput: (f: (v: string) => string) => void,
  onDictated?: () => void,
) {
  const space = useRef<{ t0: number; caret: number } | null>(null);
  const viaHold = useRef(false);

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

  const speech=useSpeech(undefined,insert);
  const {phaseRef,start,stop,cancel}=speech;

  /** From the input's keydown (after IME checks). Returns true when handled. */
  const onKeyDown = (e: React.KeyboardEvent<HTMLTextAreaElement>): boolean => {
    if (["recording","starting","transcribing"].includes(phaseRef.current) && e.key === "Escape") {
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

  return { ...speech, onKeyDown, onKeyUp, onBlur: endHold };
}

export function MicButton({ v }: { v: ReturnType<typeof useVoice> }) {
  const title =
    v.phase === "recording"
      ? "停止录音"
      : v.phase === "transcribing"
        ? "转写中…"
        : v.phase === "starting"
          ? "启动中…"
          : v.phase === "downloading"
          ? `准备模型 ${v.pct}%`
          : v.error
            ? v.error
            : v.provider==="doubao" ? "语音输入 · 豆包云端转写" : "语音输入 · 本地转写";
  return (
    <button
      className={`mic mic-${v.phase} ${v.error ? "mic-err" : ""}`}
      onMouseDown={(e) => e.preventDefault()}
      onClick={v.toggle}
      data-tip={title}
      data-tip-align="end"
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
