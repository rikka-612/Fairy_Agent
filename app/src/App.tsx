import { useCallback, useEffect, useLayoutEffect, useRef, useState } from "react";
import { Channel, invoke } from "@tauri-apps/api/core";
import { listen } from "@tauri-apps/api/event";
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
type Snapshot = { app: string; windowTitle: string; selectedText: string; note: string | null };
type Turn = { question: string; answer: string; model: string; context: Snapshot | null };
type PanelState = {
  mode: Mode;
  snapshot: Snapshot;
  continued: boolean;
  canResume: boolean;
  turns: Turn[];
  pinned: boolean;
  model: string;
  deepModel: string;
  hasApiKey: boolean;
};
type StreamEvent =
  | { kind: "reasoning"; text: string }
  | { kind: "delta"; text: string }
  | { kind: "done"; content: string; ttftMs: number | null; totalMs: number }
  | { kind: "error"; message: string };
type Live = { question: string; answer: string; reasoning: string; error?: string };
type Status = "idle" | "thinking" | "done" | "error";

// Geometry shared by the layout and the expand animation, in window coordinates.
// The window is anchored at its top-right corner, so when it grows from the compact
// width (460) to the card width (560) everything compact sits DX further right.
const IS_WINDOWS = /Windows/i.test(navigator.userAgent);
// macOS anchors the window's top-right corner, so compact content sits DX further
// right in card coordinates. Windows anchors top-left (atomic resize): no offset.
const DX = IS_WINDOWS ? 0 : 560 - 460;
// macOS: card floats inside the window with room for its CSS shadow; blur is drawn per
// region. Windows: Acrylic covers the whole window, so the card *is* the window
// (DWM supplies the 8px corners and the shadow).
const CARD = IS_WINDOWS ? { x: 0, y: 0, w: 560, h: 520, r: 8 } : { x: 14, y: 14, w: 532, h: 492, r: 20 };
const PILL = { x: 16, y: 120, w: 428, h: 50 };
const EYE = { x: 16, y: 8, size: 64 };
const DOT = { cx: CARD.x + CARD.w - 26, cy: CARD.y + 26, size: 10 };
const SPRING = "cubic-bezier(.32,.72,0,1)"; // the iOS sheet curve

type Region = { x: number; y: number; w: number; h: number; r: number };
const CARD_REGION: Region = { x: CARD.x, y: CARD.y, w: CARD.w, h: CARD.h, r: CARD.r };
/** Native macOS blur under these rects; the web surfaces above them are translucent. */
const blur = (regions: Region[], fadeMs: number) => invoke("set_vibrancy", { regions, fadeMs }).catch(() => {});

/** Keyframes for the eye's flight from its launcher spot (card coordinates) to the
 *  corner dot along a quadratic Bézier lifted above both ends; reversed to fly back. */
function eyeArc(): Keyframe[] {
  const x0 = EYE.x + DX + EYE.size / 2, y0 = EYE.y + EYE.size / 2;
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
const PILL_CLIP = (() => {
  const t = PILL.y - CARD.y;
  const l = PILL.x + DX - CARD.x;
  const r = CARD.w - l - PILL.w;
  const b = CARD.h - t - PILL.h;
  return `inset(${t}px ${r}px ${b}px ${l}px round ${PILL.h / 2}px)`;
})();
const FULL_CLIP = `inset(0px 0px 0px 0px round ${CARD.r}px)`;

function Markdown({ text }: { text: string }) {
  return <div className="md" dangerouslySetInnerHTML={{ __html: md.render(text) }} />;
}

function contextLabel(s: Snapshot | undefined) {
  if (!s || !(s.app || s.selectedText)) return null;
  const n = s.selectedText.length;
  return n ? `${s.app || "当前应用"} · 选中 ${n} 字` : s.app;
}

export default function App() {
  const [state, setState] = useState<PanelState | null>(null);
  const [mode, setMode] = useState<Mode>("compact");
  const [openSeq, setOpenSeq] = useState(0);
  const [input, setInput] = useState("");
  const [includeContext, setIncludeContext] = useState(true);
  const [live, setLive] = useState<Live | null>(null);
  const [status, setStatus] = useState<Status>("idle");
  const [metrics, setMetrics] = useState("");
  const [flying, setFlying] = useState(false);
  const [leaving, setLeaving] = useState(false);
  const [glass, setGlass] = useState(false);
  const [collapsing, setCollapsing] = useState(false); // card → launcher in progress
  const [shift, setShift] = useState(false); // launcher drawn at card offset until the window shrinks
  const [quiet, setQuiet] = useState(false); // launcher shown without its entrance animation
  const chipRef = useRef<HTMLButtonElement>(null);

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
    const unHide = listen("panel:hide", () => {
      // Exit animation, then let Rust order the window out. Ending fully transparent
      // means the next show starts from a blank frame instead of flashing old content.
      setLeaving(true);
      blur([], 150);
      setTimeout(() => invoke("finish_hide"), 170);
    });
    const un = listen("panel:open", async () => {
      setLeaving(false);
      setCollapsing(false);
      setShift(false);
      setQuiet(false);
      setInput("");
      setIncludeContext(true);
      setLive(null);
      setMetrics("");
      setFlying(false);
      setStatus("idle");
      await refresh();
      setOpenSeq((n) => n + 1); // remount → replay the entrance animation
      requestAnimationFrame(() => inputRef.current?.focus());
    });
    refresh();
    return () => {
      un.then((f) => f());
      unHide.then((f) => f());
    };
  }, [refresh]);

  // Pill → card morph and eye → dot flight, run once right after the window grew.
  useLayoutEffect(() => {
    if (mode !== "card" || !expandPending.current) return;
    expandPending.current = false;
    const card = cardRef.current;
    if (card && IS_WINDOWS) {
      // The window itself is the Acrylic card; there is no outline to morph.
      setGlass(true);
    } else if (card) {
      const morph = card.animate([{ clipPath: PILL_CLIP }, { clipPath: FULL_CLIP }], { duration: 560, easing: SPRING });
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
        el.animate([{ opacity: 0, transform: "translateY(10px)" }, { opacity: 1, transform: "none" }], {
          duration: 420,
          delay: 200 + i * 60,
          easing: SPRING,
          fill: "backwards",
        }),
      );
    }
    cardInnerRef.current?.animate(
      [{ opacity: 0, transform: "translateY(6px)" }, { opacity: 1, transform: "none" }],
      { duration: 320, delay: 140, easing: SPRING, fill: "backwards" },
    );
    const flyer = flyerRef.current;
    if (flyer) {
      const a = flyer.animate(eyeArc(), { duration: 680, easing: SPRING, fill: "forwards" });
      a.onfinish = () => setFlying(false);
    }
    requestAnimationFrame(() => inputRef.current?.focus());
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
    if (card && !IS_WINDOWS) anims.push(card.animate([{ clipPath: FULL_CLIP }, { clipPath: PILL_CLIP }], { duration: 520, delay: 60, easing: SPRING, fill: "forwards" }));
    const flyer = flyerRef.current;
    if (flyer) {
      const back = eyeArc().reverse().map((f, i) => ({ ...f, offset: i / 12 }));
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
      setShift(true); // same picture, still inside the wide window
      setMode("compact");
      setCollapsing(false);
      await invoke("set_panel_mode", { mode: "compact" });
      setShift(false);
      requestAnimationFrame(() => inputRef.current?.focus());
    }).catch(() => {});
    return () => {
      cancelled = true;
    };
  }, [collapsing]);

  // Keep the native blur in sync with the visible surfaces.
  useEffect(() => {
    if (leaving || collapsing || shift) return;
    if (mode === "card") {
      if (expandPending.current || flying) return; // the morph's onfinish handles it
      setGlass(true);
      blur([CARD_REGION], 300);
      return;
    }
    const id = requestAnimationFrame(() => {
      const regions: Region[] = [{ x: PILL.x, y: PILL.y, w: PILL.w, h: PILL.h, r: PILL.h / 2 }];
      // Layout box, not getBoundingClientRect(): the chip is mid entrance animation
      // (translated/scaled), and the blur must sit where it will come to rest.
      const chip = chipRef.current;
      if (chip && chip.offsetWidth) {
        regions.unshift({ x: chip.offsetLeft, y: chip.offsetTop, w: chip.offsetWidth, h: chip.offsetHeight, r: chip.offsetHeight / 2 });
      }
      blur(regions, 380);
    });
    return () => cancelAnimationFrame(id);
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [mode, openSeq, leaving, collapsing, shift, state?.snapshot.app, state?.snapshot.selectedText]);

  useLayoutEffect(() => {
    const el = scrollRef.current;
    if (el) el.scrollTo({ top: el.scrollHeight, behavior: "smooth" });
  }, [state?.turns.length, live?.answer, live?.question]);

  /** Compact → card with the full transition: pill grows into the card, the eye
   *  flies to the corner dot, content rises in. Used by Enter and by ↑ (resume). */
  const expandToCard = () => {
    blur([], 120);
    setGlass(false);
    expandPending.current = true;
    setFlying(true);
    invoke("set_panel_mode", { mode: "card" }).then(() => setMode("card"));
  };

  const switchMode = async (m: Mode) => {
    await invoke("set_panel_mode", { mode: m });
    setMode(m);
  };

  const send = async (deep: boolean) => {
    const question = input.trim();
    if (!question || status === "thinking") return;
    setInput("");
    setMetrics("");
    setStatus("thinking");
    setLive({ question, answer: "", reasoning: "" });
    if (mode === "compact") expandToCard();

    let answer = "";
    let reasoning = "";
    let frame = 0;
    let failed = false;
    const flush = () => {
      frame = 0;
      setLive((l) => (l ? { ...l, answer, reasoning } : l));
    };
    const channel = new Channel<StreamEvent>();
    channel.onmessage = (ev) => {
      if (ev.kind === "delta") answer += ev.text;
      else if (ev.kind === "reasoning") reasoning += ev.text;
      else if (ev.kind === "error") {
        failed = true;
        setLive((l) => (l ? { ...l, error: ev.message } : l));
      } else if (ev.kind === "done") setMetrics(`首字 ${ev.ttftMs ?? "–"} ms · 共 ${(ev.totalMs / 1000).toFixed(1)} s`);
      if (!frame) frame = requestAnimationFrame(flush);
    };
    try {
      await invoke("ask", { question, deep, includeContext, onEvent: channel });
    } catch (e) {
      failed = true;
      setLive((l) => (l ? { ...l, error: String(e) } : l));
    }
    cancelAnimationFrame(frame);
    flush();
    setStatus(failed ? "error" : "done");
    const next = await invoke<PanelState>("panel_state");
    setState(next);
    setLive((l) => (l?.error ? l : null)); // a failed turn is not in history; keep it visible
  };

  const onKeyDown = async (e: React.KeyboardEvent<HTMLTextAreaElement>) => {
    if (e.nativeEvent.isComposing) return;
    if (e.key === "Enter" && !e.shiftKey) {
      e.preventDefault();
      send(e.metaKey || e.ctrlKey);
    } else if (e.key === "Escape") {
      e.preventDefault();
      if (status === "thinking") invoke("stop");
      else invoke("hide_panel");
    } else if (e.key === "ArrowUp" && !input && mode === "compact" && state?.canResume) {
      e.preventDefault();
      const s = await invoke<PanelState>("resume_previous");
      setState(s);
      setStatus("done");
      expandToCard();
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
        placeholder={mode === "card" ? "继续追问…" : state?.canResume ? "问点什么… ↑ 继续上次" : "问点什么…"}
        onChange={(e) => setInput(e.target.value)}
        onKeyDown={onKeyDown}
        spellCheck={false}
      />
      <button className={`send ${input.trim() ? "ready" : ""}`} onClick={() => send(false)} aria-label="发送">
        <svg viewBox="0 0 16 16" width="14" height="14">
          <path d="M8 13V3M3.5 7.5 8 3l4.5 4.5" fill="none" stroke="currentColor" strokeWidth="1.8" strokeLinecap="round" strokeLinejoin="round" />
        </svg>
      </button>
    </div>
  );

  if (mode === "compact") {
    return (
      <div
        className={`stage compact ${leaving ? "leaving" : ""} ${quiet ? "quiet" : ""}`}
        key={`c${openSeq}`}
        style={shift ? { transform: `translateX(${DX}px)` } : undefined}
      >
        <div className="eye-slot" style={{ left: EYE.x, top: EYE.y }} onMouseDown={startDrag} title="拖动以移动">
          <FairyEye size={EYE.size} />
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
        {state?.snapshot.note && !label && <div className="chip warn">{state.snapshot.note}</div>}
        <div className="pill-slot" style={{ left: PILL.x, top: PILL.y, width: PILL.w, height: PILL.h }}>
          {composer}
        </div>
      </div>
    );
  }

  return (
    <div className={`stage card-stage ${leaving ? "leaving" : ""}`} key={`k${openSeq}`}>
      <div
        className={`card ${glass ? "glass" : ""}`}
        ref={cardRef}
        style={{ left: CARD.x, top: CARD.y, width: CARD.w, height: CARD.h, borderRadius: CARD.r }}
      >
        <div className="card-inner" ref={cardInnerRef}>
          <header className="card-head" onMouseDown={startDrag}>
            <div className="tools">
              <button onClick={newConversation} title="新对话 ⌘N" aria-label="新对话">
                <svg viewBox="0 0 16 16" width="14" height="14"><path d="M8 3.5v9M3.5 8h9" stroke="currentColor" strokeWidth="1.6" strokeLinecap="round" /></svg>
              </button>
              <button className={state?.pinned ? "on" : ""} onClick={togglePin} title="钉住：点到别处也不收起" aria-label="钉住">
                <svg viewBox="0 0 16 16" width="14" height="14"><path d="M6 2.5h4l-.6 4 2.1 2H4.5l2.1-2zM8 8.5V14" fill="none" stroke="currentColor" strokeWidth="1.4" strokeLinejoin="round" strokeLinecap="round" /></svg>
              </button>
            </div>
            {label && <span className="head-ctx">{includeContext ? label : `${label}（未附带）`}</span>}
          </header>

          <div className="scroll" ref={scrollRef}>
            {state && !state.hasApiKey && <div className="notice">还没有 API Key：在 config.json 里填 api_key 后重启。</div>}
            {turns.map((t, i) => (
              <section className="turn" key={i}>
                <div className="bubble">{t.question}</div>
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
                {live.answer ? (
                  <Markdown text={live.answer} />
                ) : (
                  !live.error && (
                    <div className="thinking-line">
                      <span className="shimmer">{live.reasoning ? `思考中 · ${live.reasoning.length} 字` : "思考中"}</span>
                    </div>
                  )
                )}
                {live.error && <div className="error">{live.error}</div>}
              </section>
            )}
          </div>

          <footer className="card-foot">
            {composer}
            <div className="hint">
              <span>↩ 发送 · ⌘↩ 深度 · esc {status === "thinking" ? "停止" : "收起"}</span>
              <span>{metrics}</span>
            </div>
          </footer>
        </div>
        {!flying && !collapsing && <div className={`dot ${status}`} style={{ left: DOT.cx - CARD.x - DOT.size / 2, top: DOT.cy - CARD.y - DOT.size / 2 }} title={metrics} />}
      </div>
      {(flying || collapsing) && (
        <div className="flyer" ref={flyerRef} style={{ left: EYE.x + DX, top: EYE.y }}>
          <FairyEye size={EYE.size} state={status === "thinking" ? "thinking" : "idle"} />
        </div>
      )}
    </div>
  );
}
