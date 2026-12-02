import { useCallback, useEffect, useLayoutEffect, useRef, useState } from "react";
import { Channel, invoke } from "@tauri-apps/api/core";
import { emit, listen } from "@tauri-apps/api/event";
import { getCurrentWindow } from "@tauri-apps/api/window";
import MarkdownIt from "markdown-it";
import texmath from "markdown-it-texmath";
import katex from "katex";
import "katex/dist/katex.min.css";
import { FairyEye } from "./FairyEye";
import "./App.css";

const md = new MarkdownIt({ linkify: true, breaks: true }).use(texmath, {
  engine: katex,
  delimiters: "dollars",
  katexOptions: { throwOnError: false },
});

type Mode = "compact" | "card";
type Snapshot = { app: string; windowTitle: string; selectedText: string; note: string | null; workspace: string };
/** One agent step: a tool call (ok/durMs once finished) or a line of narration. */
type Step = { id: string; kind: "tool" | "note"; text: string; ok: boolean | null; atMs: number; durMs: number | null };
type MemoryOp = { kind: "remember" | "recall"; text: string };
type Turn = {
  question: string;
  answer: string;
  model: string;
  context: Snapshot | null;
  steps: Step[];
  screen?: boolean;
  memory?: MemoryOp[];
};
type ConversationSummary = { id: string; title: string; app: string; turnCount: number; isAgent: boolean; updatedAt: number };
type PanelState = {
  mode: Mode;
  snapshot: Snapshot;
  continued: boolean;
  canResume: boolean;
  turns: Turn[];
  history: ConversationSummary[];
  pinned: boolean;
  /** Launcher x offset inside the window: 0, or 100 when the card unfolds leftward. */
  dx: number;
  model: string;
  deepModel: string;
  hasApiKey: boolean;
  /** Thumbnail of the front window, captured at summon (null until ready / no permission). */
  screenThumb: string | null;
};
type StreamEvent =
  | { kind: "reasoning"; text: string }
  | { kind: "delta"; text: string }
  | { kind: "look" }
  | { kind: "memory"; op: MemoryOp }
  | { kind: "delegate"; task: string; workspace: string }
  | { kind: "step"; step: Step }
  | { kind: "stepDone"; id: string; ok: boolean; durMs: number }
  | { kind: "done"; content: string; ttftMs: number | null; totalMs: number }
  | { kind: "error"; message: string };
type Live = {
  question: string;
  answer: string;
  reasoning: string;
  error?: string;
  /** Set once the request was handed to the agent: the folder it works in. */
  workspace?: string;
  steps: Step[];
  /** When the agent took over (ms epoch), for the elapsed-time readout. */
  agentSince?: number;
  /** The screenshot went with this question (attached by hand, or the model looked). */
  looked?: boolean;
  /** Memory saved or searched while answering. */
  memory: MemoryOp[];
};

/** Modifier shown in shortcut hints: ⌘ on macOS, Ctrl elsewhere (the Win key is the OS's). */
const MOD = /Mac/i.test(navigator.userAgent) ? "⌘" : "Ctrl+";

/** The error text Rust sends when the user stopped the agent (shown as neutral, not red). */
const STOPPED = "agent 已停止";
type Status = "idle" | "thinking" | "done" | "error";

// Geometry shared by the layout and the expand animation, in window coordinates.
// The window origin never moves between launcher and card; when the card has to
// unfold to the left, the window is card-wide from the start and the launcher is
// drawn `dx` (from Rust) in from its left edge.
// The card floats inside the window with room for its CSS shadow (same on both systems).
const CARD = { x: 14, y: 14, w: 532, h: 492, r: 20 };
const PILL = { x: 16, y: 120, w: 428, h: 50 };
const EYE = { x: 16, y: 8, size: 64 };
// Sent when the input is empty but there is selected text to ask about.
const DEFAULT_SELECTION_QUESTION = "解释一下选中的内容";
const DOT = { cx: CARD.x + CARD.w - 26, cy: CARD.y + 26, size: 10 };
const SPRING = "cubic-bezier(.32,.72,0,1)"; // the iOS sheet curve

type Region = { x: number; y: number; w: number; h: number; r: number };
const CARD_REGION: Region = { x: CARD.x, y: CARD.y, w: CARD.w, h: CARD.h, r: CARD.r };
/** The eye the card folds into when it docks (same size as the dock's eye, dock.rs). */
const DOCK_EYE = 48;
/** Card → eye fold (ms); dock.rs (panel hide, flight start) and Dock.tsx (eye bloom) follow it. */
const CARD_FOLD_MS = 420;
/** clip-path that shrinks the card to a circle the size of that eye, on the status dot. */
const DOCK_CLIP = (() => {
  const t = DOT.cy - DOCK_EYE / 2 - CARD.y;
  const l = DOT.cx - DOCK_EYE / 2 - CARD.x;
  return `inset(${t}px ${CARD.w - l - DOCK_EYE}px ${CARD.h - t - DOCK_EYE}px ${l}px round ${DOCK_EYE / 2}px)`;
})();
/** Native macOS blur under these rects; the web surfaces above them are translucent. */
const blur = (regions: Region[], fadeMs: number) => invoke("set_vibrancy", { regions, fadeMs }).catch(() => {});

/** Keyframes for the eye's flight from its launcher spot (card coordinates) to the
 *  corner dot along a quadratic Bézier lifted above both ends; reversed to fly back. */
function eyeArc(dx: number): Keyframe[] {
  const x0 = EYE.x + dx + EYE.size / 2, y0 = EYE.y + EYE.size / 2;
  const x2 = DOT.cx, y2 = DOT.cy;
  const x1 = (x0 + x2) / 2, y1 = Math.min(y0, y2) - 70;
  const endScale = DOT.size / EYE.size;
  return Array.from({ length: 13 }, (_, i) => {
    const p = i / 12;
    const x = (1 - p) ** 2 * x0 + 2 * (1 - p) * p * x1 + p ** 2 * x2;
    const y = (1 - p) ** 2 * y0 + 2 * (1 - p) * p * y1 + p ** 2 * y2;
    const s = 1 + (endScale - 1) * p ** 1.4;
    return { transform: `translate(${x - x0}px, ${y - y0}px) scale(${s})`, offset: p };
  });
}

/** clip-path that cuts the card down to the launcher pill. */
const pillClip = (dx: number) => {
  const t = PILL.y - CARD.y;
  const l = PILL.x + dx - CARD.x;
  const r = CARD.w - l - PILL.w;
  const b = CARD.h - t - PILL.h;
  return `inset(${t}px ${r}px ${b}px ${l}px round ${PILL.h / 2}px)`;
};
const FULL_CLIP = `inset(0px 0px 0px 0px round ${CARD.r}px)`;
const pillRegion = (dx: number) => ({ x: PILL.x + dx, y: PILL.y, w: PILL.w, h: PILL.h, r: PILL.h / 2 });

function Markdown({ text }: { text: string }) {
  return <div className="md" dangerouslySetInnerHTML={{ __html: md.render(text) }} />;
}

/** Last path component with a trailing slash ("RikkaAgent/"), for a folder chip. */
const folderName = (p: string) => (p ? `${p.replace(/[\\/]+$/, "").split(/[\\/]/).pop()}/` : "");

/** Elapsed time since the agent took over, ticking while it runs. */
function AgentClock({ since, running }: { since: number; running: boolean }) {
  const [now, setNow] = useState(Date.now());
  useEffect(() => {
    if (!running) return;
    const id = setInterval(() => setNow(Date.now()), 1000);
    return () => clearInterval(id);
  }, [running]);
  return <span className="agent-clock">{clock(Math.max(0, now - since))}</span>;
}

/**
 * The screenshot taken at summon, as a small thumbnail. By default the model looks at
 * it only when it decides it needs to; clicking pins it to the next question.
 */
function ScreenThumb({ src, on, onToggle, small, style }: { src: string; on: boolean; onToggle: () => void; small?: boolean; style?: React.CSSProperties }) {
  return (
    <button
      className={`screen-thumb ${on ? "on" : ""} ${small ? "small" : ""}`}
      style={style}
      onClick={onToggle}
      title={on ? "截图会随问题一起发送（点击取消）" : "前台窗口截图：模型需要时会看；点击强制附带"}
    >
      <img src={src} alt="" />
      {on && (
        <span className="screen-badge">
          <svg viewBox="0 0 12 12" width="8" height="8"><path d="M2.5 6.2 5 8.5l4.5-5" fill="none" stroke="currentColor" strokeWidth="1.8" strokeLinecap="round" strokeLinejoin="round" /></svg>
        </span>
      )}
    </button>
  );
}

function contextLabel(s: Snapshot | undefined) {
  if (!s || !(s.app || s.selectedText)) return null;
  const n = s.selectedText.length;
  const parts = [s.app || "当前应用"];
  if (n) parts.push(`选中 ${n} 字`);
  else if (s.workspace) parts.push(folderName(s.workspace));
  return parts.join(" · ");
}

const secs = (ms: number) => (ms < 10_000 ? `${(ms / 1000).toFixed(1)}s` : `${Math.round(ms / 1000)}s`);
const clock = (ms: number) => `${Math.floor(ms / 60_000)}:${String(Math.floor(ms / 1000) % 60).padStart(2, "0")}`;
const relTime = (epochSec: number) => {
  const diff = Math.max(0, Math.floor(Date.now() / 1000) - epochSec);
  if (diff < 60) return "刚刚";
  if (diff < 3600) return `${Math.floor(diff / 60)} 分钟前`;
  if (diff < 86400) return `${Math.floor(diff / 3600)} 小时前`;
  return `${Math.floor(diff / 86400)} 天前`;
};

/**
 * What memory did for this answer: "记住了 …" (click opens profile.md to review or
 * edit) and "想起了 …" (past conversations recall found).
 */
function MemoryChips({ ops }: { ops?: MemoryOp[] }) {
  if (!ops?.length) return null;
  return (
    <div className="memory-chips">
      {ops.map((op, i) =>
        op.kind === "remember" ? (
          <button key={i} className="memory-chip remember" onClick={() => invoke("open_profile")} title="打开记忆文件查看或修改">
            <MemoryIcon kind="remember" />
            <span>记住了：{op.text}</span>
          </button>
        ) : (
          <span key={i} className="memory-chip recall">
            <MemoryIcon kind="recall" />
            <span>{op.text}</span>
          </span>
        ),
      )}
    </div>
  );
}

function MemoryIcon({ kind }: { kind: MemoryOp["kind"] }) {
  return kind === "remember" ? (
    <svg viewBox="0 0 16 16" width="12" height="12" aria-hidden>
      <path d="M4.5 2.5h7v11L8 11l-3.5 2.5z" fill="none" stroke="currentColor" strokeWidth="1.4" strokeLinejoin="round" />
    </svg>
  ) : (
    <svg viewBox="0 0 16 16" width="12" height="12" aria-hidden>
      <path d="M2.8 8a5.2 5.2 0 1 0 1.6-3.8M2.5 2.5v2.2h2.2M8 5.2V8l2 1.3" fill="none" stroke="currentColor" strokeWidth="1.4" strokeLinecap="round" strokeLinejoin="round" />
    </svg>
  );
}

/** How many recent steps stay visible; older ones fold into a "前面 N 步" row. */
const RECENT_STEPS = 5;

/** The agent's timeline: tool calls with a state mark and duration, narration in between. */
function Steps({ steps, running }: { steps: Step[]; running: boolean }) {
  const [showAll, setShowAll] = useState(false);
  if (!steps.length) return null;
  const hidden = showAll ? 0 : Math.max(0, steps.length - RECENT_STEPS);
  return (
    <ol className="steps">
      {hidden > 0 && (
        <li className="more" onClick={() => setShowAll(true)}>
          前面还有 {hidden} 步
        </li>
      )}
      {steps.slice(hidden).map((st) => {
        const state = st.kind === "note" ? "note" : st.ok === null ? (running ? "running" : "unknown") : st.ok ? "ok" : "failed";
        return (
          <li key={st.id} className={state}>
            <span className="mark" />
            <span className="text">{st.text}</span>
            {st.durMs !== null && st.durMs >= 300 && <span className="dur">{secs(st.durMs)}</span>}
          </li>
        );
      })}
    </ol>
  );
}

export default function App() {
  const [state, setState] = useState<PanelState | null>(null);
  const dx = state?.dx ?? 0;
  /** Resize for a mode in Rust; keeps the launcher offset it reports. */
  const resizeFor = async (m: Mode) => {
    const d = await invoke<number>("set_panel_mode", { mode: m });
    setState((s) => (s ? { ...s, dx: d } : s));
  };
  const [mode, setMode] = useState<Mode>("compact");
  const [openSeq, setOpenSeq] = useState(0);
  const [input, setInput] = useState("");
  const [includeContext, setIncludeContext] = useState(true);
  // Screenshot of the front window: sent when the model asks for it, or always when
  // the user pins it with the thumbnail button.
  const [attachScreen, setAttachScreen] = useState(false);
  const [live, setLive] = useState<Live | null>(null);
  const [status, setStatus] = useState<Status>("idle");
  const [metrics, setMetrics] = useState("");
  const [flying, setFlying] = useState(false);
  const [leaving, setLeaving] = useState(false);
  const [glass, setGlass] = useState(false);
  // The card's own fade-in is for opening straight into a card; when the launcher
  // expands into it, the morph is the entrance.
  const [cardIntro, setCardIntro] = useState(true);
  const [collapsing, setCollapsing] = useState(false); // card → launcher in progress
  // Docking (see dock.rs): the card folds into the eye, which then lives in the dock
  // window at the screen edge until it is recalled and the card unfolds again.
  const [dock, setDock] = useState<"none" | "folding" | "docked" | "unfolding">("none");
  const [eyeTaken, setEyeTaken] = useState(false);
  const [restored, setRestored] = useState(false);
  const [eyeSeq, setEyeSeq] = useState(0);
  const dockEyeRef = useRef<HTMLDivElement>(null);
  const foldAnims = useRef<Animation[]>([]);
  const [shift, setShift] = useState(false); // launcher drawn at card offset until the window shrinks
  const [quiet, setQuiet] = useState(false); // launcher shown without its entrance animation
  const chipRef = useRef<HTMLButtonElement>(null);
  const noteChipRef = useRef<HTMLDivElement>(null);
  const eyeSlotRef = useRef<HTMLDivElement>(null);
  const pillSlotRef = useRef<HTMLDivElement>(null);
  const drawerRef = useRef<HTMLDivElement>(null);
  const [historyOpen, setHistoryOpen] = useState(false);
  const [historyClosing, setHistoryClosing] = useState(false);
  const [historyIdx, setHistoryIdx] = useState(0);
  const historyCloseTimer = useRef(0);

  const inputRef = useRef<HTMLTextAreaElement>(null);
  const scrollRef = useRef<HTMLDivElement>(null);
  const cardRef = useRef<HTMLDivElement>(null);
  const cardInnerRef = useRef<HTMLDivElement>(null);
  const flyerRef = useRef<HTMLDivElement>(null);
  const expandPending = useRef(false);

  const applyState = useCallback((s: PanelState) => {
    setState(s);
    setMode(s.mode);
  }, []);
  const refresh = useCallback(async () => applyState(await invoke<PanelState>("panel_state")), [applyState]);

  useEffect(() => {
    // Dev-only scripted keys (see the debug thread in lib.rs), e.g. "Enter", "ArrowUp",
    // "meta+n", or "text=hi" to fill the input.
    const unDebug = import.meta.env.DEV
      ? listen<string>("debug:key", ({ payload }) => {
          if (payload.startsWith("text=")) return setInput(payload.slice(5));
          const meta = payload.startsWith("meta+");
          const key = meta ? payload.slice(5) : payload;
          inputRef.current?.dispatchEvent(new KeyboardEvent("keydown", { key, metaKey: meta, bubbles: true }));
        })
      : Promise.resolve(() => {});
    const unDock = listen("panel:dock", () => {
      setGlass(false);
      blur([], 100);
      setDock("folding");
    });
    const unTakeover = listen("panel:dock_takeover", () => setEyeTaken(true));
    const unScreen = listen("panel:screen", () => refresh());
    const unRestore = listen("panel:restore", () => {
      setEyeTaken(false);
      setRestored(true);
      setEyeSeq((n) => n + 1);
      setDock("unfolding");
    });
    const unExpired = listen("panel:dock_expired", () => {
      // Keep the hidden panel blank (`leaving = true`) so the next fresh Alt+Space summon
      // never flashes the previous session's frame before `panel:open` finishes `refresh()`.
      setLeaving(true);
    });
    const unHide = listen("panel:hide", () => {
      // Exit animation, then let Rust order the window out. Ending fully transparent
      // means the next show starts from a blank frame instead of flashing old content.
      setLeaving(true);
      blur([], 150);
      setTimeout(() => invoke("finish_hide"), 170);
    });
    const un = listen("panel:open", async () => {
      // Fetch first, then reset everything in one batch: clearing `leaving` before the
      // await would paint the previous session's content for a frame (a visible flash)
      // until the remount below starts the entrance animation from transparent.
      await refresh();
      foldAnims.current.forEach((a) => a.cancel());
      foldAnims.current = [];
      clearTimeout(historyCloseTimer.current);
      setHistoryOpen(false);
      setHistoryClosing(false);
      setHistoryIdx(0);
      setEyeTaken(false);
      setRestored(false);
      setDock("none");
      setLeaving(false);
      setCardIntro(true);
      setCollapsing(false);
      setShift(false);
      setQuiet(false);
      setInput("");
      setIncludeContext(true);
      setAttachScreen(false);
      setLive(null);
      setMetrics("");
      setFlying(false);
      setStatus("idle");
      setOpenSeq((n) => n + 1); // remount → replay the entrance animation
      // The window came in transparent (its leftover frame must not flash); reveal it
      // once this new frame is painted.
      requestAnimationFrame(() => requestAnimationFrame(() => invoke("panel_painted")));
      requestAnimationFrame(() => inputRef.current?.focus());
    });
    refresh();
    return () => {
      un.then((f) => f());
      unHide.then((f) => f());
      unDock.then((f) => f());
      unTakeover.then((f) => f());
      unRestore.then((f) => f());
      unScreen.then((f) => f());
      unExpired.then((f) => f());
      unDebug.then((f) => f());
    };
  }, [refresh]);

  // Pill → card morph and eye → dot flight, run once right after the window grew.
  useLayoutEffect(() => {
    if (mode !== "card" || !expandPending.current) return;
    expandPending.current = false;
    // The chip's blur goes now; the pill's stays under the pill-shaped card until the
    // animations really start (removing it earlier showed a see-through pill).
    blur([pillRegion(dx)], 120);
    // The window just grew, and the webview needs a few dozen ms to paint at the new
    // size. Animations started now would already be well along the (steep) curve by
    // that first frame: the eye jumped and the pill vanished. So everything is
    // created paused (showing its first keyframe) and starts once that frame is up.
    const anims: Animation[] = [];
    const card = cardRef.current;
    if (card) {
      const morph = card.animate([{ clipPath: pillClip(dx) }, { clipPath: FULL_CLIP }], { duration: 560, easing: SPRING, fill: "backwards" });
      anims.push(morph);
      // The card morphs as an opaque surface; once it has its final shape, the
      // native blur fades in underneath while the surface turns translucent.
      morph.onfinish = () => {
        setGlass(true);
        blur([CARD_REGION], 320);
      };
    }
    const scroller = scrollRef.current;
    if (scroller) {
      scroller.style.scrollBehavior = "auto";
      scroller.scrollTop = scroller.scrollHeight;
      scroller.style.scrollBehavior = "";
      // Restored history: the newest turns rise in one after another.
      const turnsEls = Array.from(scroller.querySelectorAll<HTMLElement>(".turn")).slice(-3);
      turnsEls.forEach((el, i) =>
        anims.push(el.animate([{ opacity: 0, transform: "translateY(10px)" }, { opacity: 1, transform: "none" }], {
          duration: 420,
          delay: 200 + i * 60,
          easing: SPRING,
          fill: "backwards",
        })),
      );
    }
    const inner = cardInnerRef.current?.animate(
      [{ opacity: 0, transform: "translateY(6px)" }, { opacity: 1, transform: "none" }],
      { duration: 320, delay: 140, easing: SPRING, fill: "backwards" },
    );
    if (inner) anims.push(inner);
    const flyer = flyerRef.current;
    if (flyer) {
      const a = flyer.animate(eyeArc(dx), { duration: 680, easing: SPRING, fill: "forwards" });
      a.onfinish = () => setFlying(false);
      anims.push(a);
    }
    anims.forEach((x) => x.pause());
    let raf = requestAnimationFrame(() => {
      raf = requestAnimationFrame(() => {
        anims.forEach((x) => x.play());
        blur([], 160);
      });
    });
    requestAnimationFrame(() => inputRef.current?.focus());
    return () => cancelAnimationFrame(raf);
  }, [mode]);

  // "+" (new conversation): the expand transition played backwards. Content fades,
  // the card folds back into the pill, the dot flies home and grows into the eye;
  // then the window shrinks under an identical-looking launcher.
  useLayoutEffect(() => {
    if (!collapsing) return;
    const anims: Animation[] = [];
    const inner = cardInnerRef.current;
    if (inner) anims.push(inner.animate([{ opacity: 1 }, { opacity: 0 }], { duration: 180, easing: "ease-out", fill: "forwards" }));
    const card = cardRef.current;
    if (card) anims.push(card.animate([{ clipPath: FULL_CLIP }, { clipPath: pillClip(dx) }], { duration: 520, delay: 60, easing: SPRING, fill: "forwards" }));
    const flyer = flyerRef.current;
    if (flyer) {
      const back = eyeArc(dx).reverse().map((f, i) => ({ ...f, offset: i / 12 }));
      anims.push(flyer.animate(back, { duration: 620, delay: 40, easing: SPRING, fill: "both" }));
    }
    let cancelled = false;
    Promise.all(anims.map((a) => a.finished)).then(async () => {
      if (cancelled) return;
      const s = await invoke<PanelState>("new_conversation");
      setState(s);
      setLive(null);
      setStatus("idle");
      setMetrics("");
      setInput("");
      setQuiet(true);
      setShift(true); // blur stays off until the window has shrunk
      setMode("compact");
      setCollapsing(false);
      await resizeFor("compact");
      setShift(false);
      requestAnimationFrame(() => inputRef.current?.focus());
    }).catch(() => {});
    return () => {
      cancelled = true;
    };
  }, [collapsing]);

  // Panel → dock: the dock window is already shown on top at t=0, blooming/scaling the eye
  // and gliding to the edge in one continuous motion while the panel dissolves underneath.
  useLayoutEffect(() => {
    if (dock !== "folding") return;
    const anims: Animation[] = [];
    if (mode === "compact") {
      for (const el of [pillSlotRef.current, chipRef.current, noteChipRef.current, drawerRef.current]) {
        if (el) {
          anims.push(
            el.animate([{ opacity: 1, transform: "none" }, { opacity: 0, transform: "translateY(-6px) scale(0.97)" }], {
              duration: 145,
              easing: "ease-out",
              fill: "forwards",
            }),
          );
        }
      }
    } else {
      const inner = cardInnerRef.current;
      if (inner) anims.push(inner.animate([{ opacity: 1 }, { opacity: 0 }], { duration: 120, easing: "ease-out", fill: "forwards" }));
      const card = cardRef.current;
      // The card visibly shrinks into the status dot (an even ease-in-out: the spring
      // curve reached the dot within a few frames and read as a flicker), fading only
      // in its last stretch while the dock's eye blooms out of the dot over it.
      if (card)
        anims.push(
          card.animate(
            [
              { clipPath: FULL_CLIP, opacity: 1 },
              { clipPath: DOCK_CLIP, opacity: 1, offset: 0.82 },
              { clipPath: DOCK_CLIP, opacity: 0 },
            ],
            { duration: CARD_FOLD_MS, easing: "cubic-bezier(0.45, 0, 0.2, 1)", fill: "forwards" },
          ),
        );
    }
    foldAnims.current = anims;
    let cancelled = false;
    Promise.all(anims.map((a) => a.finished)).then(() => {
      if (cancelled) return;
      setDock("docked");
    }).catch(() => {});
    return () => {
      cancelled = true;
    };
  }, [dock, mode]);

  // Recalled: the dock window has arrived at the eye/dot spot; show the panel on top,
  // hide the dock on the first painted frame, and unfold smoothly with zero pause.
  useLayoutEffect(() => {
    if (dock !== "unfolding") return;
    const anims: Animation[] = [];
    if (mode === "compact") {
      for (const el of [pillSlotRef.current, chipRef.current, noteChipRef.current, drawerRef.current]) {
        if (el) {
          anims.push(
            el.animate([{ opacity: 0, transform: "translateY(5px) scale(0.98)" }, { opacity: 1, transform: "none" }], {
              duration: 240,
              delay: 20,
              easing: SPRING,
              fill: "both",
            }),
          );
        }
      }
    } else {
      const card = cardRef.current;
      if (card)
        anims.push(
          // A disc of card under the eye (with the status dot on it) that grows into
          // the card once the eye has nearly landed on the dot.
          // (opacity is set explicitly: the finished fold still holds the card at 0)
          card.animate([{ clipPath: DOCK_CLIP, opacity: 1 }, { clipPath: FULL_CLIP, opacity: 1 }], {
            duration: 460,
            delay: 220,
            easing: "cubic-bezier(0.3, 0, 0.15, 1)",
            fill: "both",
          }),
        );
      const inner = cardInnerRef.current;
      if (inner) anims.push(inner.animate([{ opacity: 0 }, { opacity: 1 }], { duration: 240, delay: 400, easing: SPRING, fill: "both" }));
      const eye = dockEyeRef.current;
      // The eye visibly shrinks onto the status dot (an even curve: the spring made it
      // jump to dot size in one frame), staying solid until it is nearly there.
      if (eye)
        anims.push(
          eye.animate(
            [
              { transform: "none", opacity: 1 },
              { transform: `scale(${DOT.size / DOCK_EYE})`, opacity: 1, offset: 0.85 },
              { transform: `scale(${DOT.size / DOCK_EYE})`, opacity: 0 },
            ],
            { duration: 340, easing: "cubic-bezier(0.45, 0, 0.2, 1)", fill: "forwards" },
          ),
        );
    }
    anims.forEach((a) => a.pause());
    let raf2 = 0;
    const raf = requestAnimationFrame(() => {
      anims.forEach((a) => a.play());
      // Hide the dock only after WebView2/WebKit has committed and presented main's painted eye
      // (a single rAF runs before paint, causing a 1-frame blink on Windows WebView2).
      raf2 = requestAnimationFrame(() => invoke("dock_hide"));
    });
    let cancelled = false;
    Promise.all(anims.map((a) => a.finished)).then(() => {
      if (cancelled) return;
      // Cancelling the eye's shrink would show it full-size again for the frame before
      // React removes it (a one-frame eye flash): keep it hidden until then.
      if (dockEyeRef.current) dockEyeRef.current.style.opacity = "0";
      [...foldAnims.current, ...anims].forEach((a) => a.cancel());
      foldAnims.current = [];
      setDock("none");
      if (mode === "card") {
        setGlass(true);
        blur([CARD_REGION], 280);
      }
      requestAnimationFrame(() => inputRef.current?.focus());
    }).catch(() => {});
    return () => {
      cancelled = true;
      cancelAnimationFrame(raf);
      cancelAnimationFrame(raf2);
    };
  }, [dock, mode]);

  // Keep the native blur in sync with the visible surfaces.
  useEffect(() => {
    if (leaving || collapsing || shift || dock !== "none" || expandPending.current || flying) return;
    if (mode === "card") {
      setGlass(true);
      blur([CARD_REGION], 300);
      return;
    }
    const id = requestAnimationFrame(() => {
      // Pill first: expanding keeps exactly this region (index 0) a moment longer.
      const regions: Region[] = [pillRegion(dx)];
      // Layout box, not getBoundingClientRect(): the chip is mid entrance animation
      // (translated/scaled), and the blur must sit where it will come to rest.
      const chip = chipRef.current;
      if (chip && chip.offsetWidth) {
        regions.push({ x: chip.offsetLeft + dx, y: chip.offsetTop, w: chip.offsetWidth, h: chip.offsetHeight, r: chip.offsetHeight / 2 });
      }
      const drawer = drawerRef.current;
      if (historyOpen && !historyClosing && drawer && drawer.offsetHeight) {
        regions.push({ x: PILL.x + dx, y: PILL.y + PILL.h + 8, w: PILL.w, h: drawer.offsetHeight, r: 18 });
      }
      blur(regions, historyOpen ? 260 : 320);
    });
    return () => cancelAnimationFrame(id);
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [mode, openSeq, leaving, collapsing, shift, dx, dock, historyOpen, historyClosing, state?.history.length, state?.snapshot.app, state?.snapshot.selectedText]);

  // While docked, the dock window shows what the agent is doing.
  useEffect(() => {
    if (dock === "none") return;
    const phase = status === "thinking" ? "running" : live?.error === STOPPED ? "stopped" : status === "error" ? "error" : "done";
    const lastTool = [...(live?.steps ?? [])].reverse().find((st) => st.kind === "tool");
    const text =
      phase === "running" ? (lastTool?.text ?? "agent 启动中") : phase === "done" ? "完成 · 点击查看" : phase === "error" ? "出错 · 点击查看" : "已停止";
    emit("dock:status", { phase, text });
  }, [dock, status, live]);

  useLayoutEffect(() => {
    const el = scrollRef.current;
    if (el) el.scrollTo({ top: el.scrollHeight, behavior: "smooth" });
  }, [state?.turns.length, live?.answer, live?.question]);

  /** Compact → card with the full transition: pill grows into the card, the eye
   *  flies to the corner dot, content rises in. Used by Enter and by ↑ (resume). */
  const canAskSelection = includeContext && !!state?.snapshot.selectedText;

  const expandToCard = () => {
    // The launcher keeps its blur until the opaque card covers it (see the morph
    // effect); dropping it here showed the pill washed out for a frame.
    setGlass(false);
    setCardIntro(false);
    expandPending.current = true;
    setFlying(true);
    resizeFor("card").then(() => setMode("card"));
  };

  const switchMode = async (m: Mode) => {
    await resizeFor(m);
    setMode(m);
  };

  const send = async (deep: boolean) => {
    // With selected text attached, an empty input is a valid question about the selection.
    const question = input.trim() || (canAskSelection ? DEFAULT_SELECTION_QUESTION : "");
    if (!question || status === "thinking") return;
    setInput("");
    setMetrics("");
    setStatus("thinking");
    const pinnedScreen = attachScreen && !!state?.screenThumb;
    setLive({ question, answer: "", reasoning: "", steps: [], looked: pinnedScreen, memory: [] });
    if (mode === "compact") expandToCard();

    let answer = "";
    let reasoning = "";
    let steps: Step[] = [];
    let workspace: string | undefined;
    let agentSince: number | undefined;
    let looked = pinnedScreen;
    let memory: MemoryOp[] = [];
    let frame = 0;
    let failed = false;
    const flush = () => {
      frame = 0;
      setLive((l) => (l ? { ...l, answer, reasoning, steps, workspace, agentSince, looked, memory } : l));
    };
    const channel = new Channel<StreamEvent>();
    channel.onmessage = (ev) => {
      if (ev.kind === "delta") answer += ev.text;
      else if (ev.kind === "look") looked = true;
      else if (ev.kind === "memory") memory = [...memory, ev.op];
      else if (ev.kind === "delegate") {
        // Anything streamed before the hand-off was the router's preamble, not the answer.
        answer = "";
        reasoning = "";
        workspace = ev.workspace;
        agentSince = Date.now();
      } else if (ev.kind === "step") steps = [...steps, ev.step];
      else if (ev.kind === "stepDone")
        steps = steps.map((st) => (st.id === ev.id ? { ...st, ok: ev.ok, durMs: ev.durMs } : st));
      else if (ev.kind === "reasoning") reasoning += ev.text;
      else if (ev.kind === "error") {
        failed = ev.message !== STOPPED; // stopping is the user's choice, not a failure
        setLive((l) => (l ? { ...l, error: ev.message } : l));
      } else if (ev.kind === "done") {
        const total = `共 ${(ev.totalMs / 1000).toFixed(1)} s`;
        setMetrics(ev.ttftMs == null ? `agent · ${total}` : `首字 ${ev.ttftMs} ms · ${total}`);
      }
      // A timer, not requestAnimationFrame: a hidden (docked) window gets no frames,
      // and the dock still needs the live steps.
      if (!frame) frame = window.setTimeout(flush, 16);
    };
    try {
      await invoke("ask", { question, deep, includeContext, attachScreen, onEvent: channel });
    } catch (e) {
      failed = true;
      setLive((l) => (l ? { ...l, error: String(e) } : l));
    }
    clearTimeout(frame);
    flush();
    setStatus(failed ? "error" : "done");
    const next = await invoke<PanelState>("panel_state");
    setState(next);
    setLive((l) => (l?.error ? l : null)); // a failed turn is not in history; keep it visible
  };

  const history = state?.history ?? [];

  const openHistory = async () => {
    clearTimeout(historyCloseTimer.current);
    setHistoryClosing(false);
    setHistoryIdx(0);
    // Grow window downward first (origin stays fixed), then reveal the drawer smoothly.
    const d = await invoke<number>("set_compact_height", { height: 468 });
    setState((s) => (s ? { ...s, dx: d } : s));
    setHistoryOpen(true);
  };

  const closeHistory = () => {
    if (!historyOpen || historyClosing) return;
    setHistoryClosing(true);
    clearTimeout(historyCloseTimer.current);
    historyCloseTimer.current = window.setTimeout(async () => {
      setHistoryOpen(false);
      setHistoryClosing(false);
      const d = await invoke<number>("set_compact_height", { height: 204 });
      setState((s) => (s ? { ...s, dx: d } : s));
    }, 185);
  };

  const pickHistory = async (id: string) => {
    clearTimeout(historyCloseTimer.current);
    setHistoryOpen(false);
    setHistoryClosing(false);
    const s = await invoke<PanelState>("open_conversation", { id });
    setState(s);
    setStatus("done");
    expandToCard();
  };

  const deleteHistory = async (id: string) => {
    const s = await invoke<PanelState>("delete_conversation", { id });
    setState(s);
    setHistoryIdx((i) => Math.max(0, Math.min(i, s.history.length - 1)));
  };

  useEffect(() => {
    if (!historyOpen || !drawerRef.current) return;
    const active = drawerRef.current.querySelector<HTMLElement>(".history-item.active");
    active?.scrollIntoView({ block: "nearest" });
  }, [historyOpen, historyIdx]);

  const onKeyDown = async (e: React.KeyboardEvent<HTMLTextAreaElement>) => {
    if (e.nativeEvent.isComposing) return;
    if (e.key === "Enter" && !e.shiftKey) {
      e.preventDefault();
      if (mode === "compact" && historyOpen && !historyClosing && history.length > 0) {
        const chosen = history[Math.min(historyIdx, history.length - 1)];
        if (chosen) return pickHistory(chosen.id);
      }
      send(e.metaKey || e.ctrlKey);
    } else if (e.key === "Escape") {
      e.preventDefault();
      if (mode === "compact" && historyOpen) {
        closeHistory();
        return;
      }
      // A running agent keeps working: Esc parks the card at the screen edge (docks);
      // a streaming quick answer just stops.
      if (status === "thinking" && live?.workspace === undefined) invoke("stop");
      else invoke("hide_panel");
    } else if (e.key === "ArrowDown" && !input && mode === "compact") {
      e.preventDefault();
      if (!historyOpen || historyClosing) {
        openHistory();
      } else if (history.length > 0) {
        setHistoryIdx((i) => (i + 1) % history.length);
      }
    } else if (e.key === "ArrowUp" && !input && mode === "compact") {
      if (historyOpen && !historyClosing) {
        e.preventDefault();
        if (historyIdx <= 0 || history.length === 0) closeHistory();
        else setHistoryIdx((i) => i - 1);
      } else if (state?.canResume) {
        e.preventDefault();
        const s = await invoke<PanelState>("resume_previous");
        setState(s);
        setStatus("done");
        expandToCard();
      }
    } else if (e.key === "n" && (e.metaKey || e.ctrlKey)) {
      e.preventDefault();
      newConversation();
    }
  };

  const newConversation = async () => {
    if (mode === "card") {
      if (collapsing) return;
      invoke("stop");
      blur([], 120);
      setGlass(false);
      setCollapsing(true);
      return;
    }
    const s = await invoke<PanelState>("new_conversation");
    setState(s);
    setLive(null);
    setStatus("idle");
    setMetrics("");
    await switchMode("compact");
    setOpenSeq((n) => n + 1);
    requestAnimationFrame(() => inputRef.current?.focus());
  };

  const togglePin = async () => {
    await invoke("set_pinned", { pinned: !state?.pinned });
    refresh();
  };

  const startDrag = (e: React.MouseEvent) => {
    if (e.button !== 0 || (e.target as HTMLElement).closest("button")) return;
    e.preventDefault();
    getCurrentWindow().startDragging();
  };

  const label = contextLabel(state?.snapshot);
  const turns = state?.turns ?? [];
  const composer = (
    <div className={`composer in-${mode}`}>
      <textarea
        ref={inputRef}
        rows={1}
        value={input}
        placeholder={
          mode === "card"
            ? "继续追问…"
            : canAskSelection
              ? "问点什么… 回车直接解释选中内容"
              : state?.canResume
                ? "问点什么… ↑ 上次 · ↓ 历史"
                : "问点什么…"
        }
        onChange={(e) => {
          setInput(e.target.value);
          if (e.target.value && historyOpen) closeHistory();
        }}
        onKeyDown={onKeyDown}
        spellCheck={false}
      />
      {status === "thinking" ? (
        <button className="send stop" onClick={() => invoke("stop")} aria-label="停止" title="停止（esc）">
          <svg viewBox="0 0 16 16" width="12" height="12">
            <rect x="3.5" y="3.5" width="9" height="9" rx="2" fill="currentColor" />
          </svg>
        </button>
      ) : (
        <button className={`send ${input.trim() || canAskSelection ? "ready" : ""}`} onClick={() => send(false)} aria-label="发送">
          <svg viewBox="0 0 16 16" width="14" height="14">
            <path d="M8 13V3M3.5 7.5 8 3l4.5 4.5" fill="none" stroke="currentColor" strokeWidth="1.8" strokeLinecap="round" strokeLinejoin="round" />
          </svg>
        </button>
      )}
    </div>
  );

  if (mode === "compact") {
    return (
      <div
        className={`stage compact ${leaving ? "leaving" : ""} ${quiet ? "quiet" : ""} ${restored ? "restored" : ""} ${dock !== "none" ? "docking" : ""}`}
        key={`c${openSeq}`}
        style={{ position: "absolute", top: 0, left: dx, width: 460 }}
      >
        <div className="eye-slot" ref={eyeSlotRef} style={{ left: EYE.x, top: EYE.y, opacity: eyeTaken ? 0 : undefined }} onMouseDown={startDrag} title="拖动以移动">
          <FairyEye key={eyeSeq} size={EYE.size} />
        </div>
        {label && (
          <button
            ref={chipRef}
            className={`chip ${includeContext ? "" : "off"}`}
            onClick={() => setIncludeContext((v) => !v)}
            title="点击切换：是否把这段上下文发给模型"
          >
            <span className="chip-dot" />
            {label}
          </button>
        )}
        {state?.snapshot.note && !label && <div className="chip warn" ref={noteChipRef}>{state.snapshot.note}</div>}
        {state?.screenThumb && (
          <ScreenThumb
            src={state.screenThumb}
            on={attachScreen}
            onToggle={() => setAttachScreen((v) => !v)}
            style={{ position: "absolute", right: 460 - PILL.x - PILL.w, top: 82 }}
          />
        )}
        <div className="pill-slot" ref={pillSlotRef} style={{ left: PILL.x, top: PILL.y, width: PILL.w, height: PILL.h }}>
          {composer}
        </div>
        {historyOpen && (
          <div
            ref={drawerRef}
            className={`history-drawer ${historyClosing ? "closing" : ""}`}
            style={{ left: PILL.x, top: PILL.y + PILL.h + 8, width: PILL.w }}
          >
            {history.length === 0 ? (
              <div className="history-empty">暂无过往对话</div>
            ) : (
              <ul className="history-list">
                {history.map((h, i) => (
                  <li
                    key={h.id}
                    className={`history-item ${i === historyIdx ? "active" : ""}`}
                    style={{ "--i": Math.min(i, 6) } as React.CSSProperties}
                    onMouseEnter={() => setHistoryIdx(i)}
                    onMouseDown={(e) => {
                      e.preventDefault();
                      pickHistory(h.id);
                    }}
                  >
                    <div className="history-main">
                      <div className="history-title">{h.title}</div>
                      <div className="history-meta">
                        {h.isAgent && <span className="history-badge">agent</span>}
                        {h.app && <span>{h.app}</span>}
                        <span>{h.turnCount} 轮</span>
                        <span className="history-time">{relTime(h.updatedAt)}</span>
                      </div>
                    </div>
                    <button
                      className="history-del"
                      title="删除对话"
                      aria-label="删除对话"
                      onMouseDown={(e) => {
                        e.stopPropagation();
                        e.preventDefault();
                        deleteHistory(h.id);
                      }}
                    >
                      <svg viewBox="0 0 16 16" width="12" height="12">
                        <path d="M4.5 4.5l7 7M11.5 4.5l-7 7" stroke="currentColor" strokeWidth="1.6" strokeLinecap="round" />
                      </svg>
                    </button>
                  </li>
                ))}
              </ul>
            )}
          </div>
        )}
      </div>
    );
  }

  return (
    <div
      className={`stage card-stage ${cardIntro ? "intro" : ""} ${glass ? "" : "morph"} ${leaving ? "leaving" : ""} ${dock !== "none" ? "docking" : ""}`}
      key={`k${openSeq}`}
    >
      <div
        className={`card ${glass ? "glass" : ""}`}
        ref={cardRef}
        style={{ left: CARD.x, top: CARD.y, width: CARD.w, height: CARD.h, borderRadius: CARD.r }}
      >
        <div className="card-inner" ref={cardInnerRef}>
          <header className="card-head" onMouseDown={startDrag}>
            <div className="tools">
              <button onClick={newConversation} title={`新对话 ${MOD}N`} aria-label="新对话">
                <svg viewBox="0 0 16 16" width="14" height="14"><path d="M8 3.5v9M3.5 8h9" stroke="currentColor" strokeWidth="1.6" strokeLinecap="round" /></svg>
              </button>
              <button className={state?.pinned ? "on" : ""} onClick={togglePin} title="钉住：点到别处也不收起" aria-label="钉住">
                <svg viewBox="0 0 16 16" width="14" height="14"><path d="M6 2.5h4l-.6 4 2.1 2H4.5l2.1-2zM8 8.5V14" fill="none" stroke="currentColor" strokeWidth="1.4" strokeLinejoin="round" strokeLinecap="round" /></svg>
              </button>
            </div>
            {state?.screenThumb && (
              <ScreenThumb src={state.screenThumb} on={attachScreen} onToggle={() => setAttachScreen((v) => !v)} small />
            )}
            {label && <span className="head-ctx">{includeContext ? label : `${label}（未附带）`}</span>}
          </header>

          <div className="scroll" ref={scrollRef}>
            {state && !state.hasApiKey && <div className="notice">还没有 API Key：在 config.json 里填 api_key 后重启。</div>}
            {turns.map((t, i) => (
              <section className="turn" key={i}>
                <div className="bubble">{t.question}</div>
                {t.screen && <div className="screen-note">附了屏幕截图</div>}
                <MemoryChips ops={t.memory} />
                {t.steps.length > 0 && (
                  <details className="steps-done">
                    <summary>agent 执行了 {t.steps.filter((x) => x.kind === "tool").length} 步</summary>
                    <Steps steps={t.steps} running={false} />
                  </details>
                )}
                <Markdown text={t.answer} />
                <div className="turn-foot">
                  <button onClick={() => navigator.clipboard.writeText(t.answer)}>拷贝</button>
                  <span>{t.model}</span>
                </div>
              </section>
            ))}
            {live && (
              <section className="turn live">
                <div className="bubble">{live.question}</div>
                {live.looked && state?.screenThumb && (
                  <div className="screen-look">
                    <img src={state.screenThumb} alt="" />
                    <span>{attachScreen ? "附带了屏幕截图" : "看了一眼屏幕"}</span>
                  </div>
                )}
                <MemoryChips ops={live.memory} />
                {live.workspace !== undefined && (
                  <div className="agent-line">
                    <span className="agent-tag">agent</span>
                    <span title={live.workspace}>{folderName(live.workspace)}</span>
                    {live.agentSince !== undefined && <AgentClock since={live.agentSince} running={status === "thinking"} />}
                  </div>
                )}
                <Steps steps={live.steps} running={!live.answer && !live.error} />
                {live.answer ? (
                  <Markdown text={live.answer} />
                ) : (
                  !live.error && (
                    <div className="thinking-line">
                      <span className="shimmer">
                        {live.workspace !== undefined
                          ? live.steps.length
                            ? "执行中"
                            : "agent 启动中"
                          : live.reasoning
                            ? `思考中 · ${live.reasoning.length} 字`
                            : "思考中"}
                      </span>
                    </div>
                  )
                )}
                {live.error && <div className={live.error === STOPPED ? "stopped" : "error"}>{live.error === STOPPED ? "已停止" : live.error}</div>}
              </section>
            )}
          </div>

          <footer className="card-foot">
            {composer}
            <div className="hint">
              <span>↩ 发送 · {MOD}↩ 深度 · esc {status !== "thinking" ? "收起" : live?.workspace !== undefined ? "收到边缘" : "停止"}</span>
              <span>{metrics}</span>
            </div>
          </footer>
        </div>
        {!flying && !collapsing && (dock === "none" || dock === "unfolding") && <div className={`dot ${status}`} style={{ left: DOT.cx - CARD.x - DOT.size / 2, top: DOT.cy - CARD.y - DOT.size / 2 }} title={metrics} />}
      </div>
      {dock === "unfolding" && (
        <div className="dock-eye-fold" ref={dockEyeRef} style={{ left: DOT.cx - DOCK_EYE / 2, top: DOT.cy - DOCK_EYE / 2 }}>
          {/* Re-created when the panel comes back, to re-lock the eye's animation phase. */}
          <FairyEye key="back" size={DOCK_EYE} state="idle" />
        </div>
      )}
      {(flying || collapsing) && (
        <div className="flyer" ref={flyerRef} style={{ left: EYE.x + dx, top: EYE.y }}>
          <FairyEye size={EYE.size} state={status === "thinking" ? "thinking" : "idle"} />
        </div>
      )}
    </div>
  );
}
