import { AttachmentDraft, emptyDraft } from "./chatFiles";
import { useCallback, useEffect, useLayoutEffect, useMemo, useRef, useState } from "react";
import { Channel, invoke } from "@tauri-apps/api/core";
import { listen } from "@tauri-apps/api/event";
import { getCurrentWindow } from "@tauri-apps/api/window";
import { ComposerGhost, useComposerSuggestion } from "./ComposerSuggestion";
import { extractChecklists } from "./markdown";
import { DeliverablesContext, useChecklistStates } from "./InteractiveCards";
import { FairyEye, type FairyGlitch, type FairyState } from "./FairyEye";
import { useComputerUseStatus } from "./CuOverlay";
import { UsageView } from "./UsageView";
import { SettingsView } from "./SettingsView";
import { MicButton, useVoice } from "./Voice";
import { isActive, type MemoryOp, type Notice, type PresenceState, type Step, type Task } from "./tasks";
import {
  FileIcon, MainChat, ShortTurns,
  cleanMainStream, folderName, useWechatConnection, MAIN_PAGE,
  type ConversationSummary, type MainMsg, type MainView, type ReplyRef, type Snapshot, type StreamEvent, type Turn,
} from "./ChatTimeline";
import "./App.css";

type ModelState = {
  models: { slug: string; displayName: string }[];
  model: string;
  effort: string;
  efforts: string[];
};

function effortLabel(value: string) {
  if (!value) return "Auto";
  if (value.toLowerCase() === "xhigh") return "XHigh";
  return value[0].toUpperCase() + value.slice(1).toLowerCase();
}

function EffortSlider({ options: { efforts, effort }, saving, onSelect }: {
  options: ModelState;
  saving: boolean;
  onSelect: (value: string) => Promise<void>;
}) {
  const [drag, setDrag] = useState<number | null>(null);
  const [pending, setPending] = useState<string | null>(null);
  const last = efforts.length - 1;
  const active = Math.max(0, efforts.indexOf(pending ?? effort));
  const position = Math.min(last, drag ?? active);
  const index = Math.round(position);
  const label = effortLabel(efforts[index]);
  const offset = (step: number) => last ? `${step / last * 100}%` : "50%";

  const commit = async (step: number) => {
    const value = efforts[step];
    if (saving || value === effort) return;
    setPending(value);
    try {
      await onSelect(value);
    } finally {
      setPending(null);
    }
  };

  const pointerStep = (event: React.PointerEvent<HTMLDivElement>) => {
    const { left, width } = event.currentTarget.getBoundingClientRect();
    // The end stops sit one track radius inside each edge.
    return Math.max(0, Math.min(last, (event.clientX - left - 13) * last / (width - 26)));
  };

  return (
    <div className="model-effort">
      {label}
      <div className="effort-slider" role="slider" tabIndex={0} aria-label="Thinking effort"
        aria-valuemin={0} aria-valuemax={last} aria-valuenow={index} aria-valuetext={label}
        aria-disabled={saving} data-dragging={drag !== null}
        onKeyDown={e => {
          if (e.key !== "ArrowLeft" && e.key !== "ArrowRight") return;
          e.preventDefault();
          e.stopPropagation();
          if (drag === null) void commit(Math.max(0, Math.min(last, active + (e.key === "ArrowRight" ? 1 : -1))));
        }}
        onPointerDown={e => {
          if (saving || !e.isPrimary || e.button !== 0) return;
          e.currentTarget.focus();
          e.currentTarget.setPointerCapture(e.pointerId);
        }}
        onPointerMove={e => {
          if (!e.currentTarget.hasPointerCapture(e.pointerId) || !e.isPrimary || saving) return;
          const raw = pointerStep(e);
          const nearest = Math.round(raw);
          const delta = raw - nearest;
          const damped = nearest + Math.sign(delta) * Math.pow(Math.abs(delta) * 2, 1.65) * 0.5;
          setDrag(damped);
        }}
        onPointerUp={e => {
          if (!e.currentTarget.hasPointerCapture(e.pointerId) || !e.isPrimary) return;
          setDrag(null);
          void commit(Math.round(pointerStep(e)));
        }}
        onLostPointerCapture={() => setDrag(null)}
      >
        <div className="effort-rail">
          <span className="effort-fill" style={{ width: offset(position) }} />
          {efforts.map((value, step) => (
            <span key={value} className="effort-dot" data-filled={step <= position}
              style={{ left: offset(step) }} />
          ))}
          <span className="effort-thumb" style={{ left: offset(position) }} />
        </div>
      </div>
    </div>
  );
}

function ModelControls({ short }: { short: boolean }) {
  const root = useRef<HTMLDivElement>(null);
  const [options, setOptions] = useState<ModelState>();
  const [menu, setMenu] = useState(false);
  const [error, setError] = useState("");
  const [saving, setSaving] = useState(false);
  const version = useRef(0);

  useEffect(() => {
    const refresh = () => {
      const request = ++version.current;
      const load = async (fetch: boolean) => {
        const result = await invoke<ModelState>("model_state", { short, fetch });
        if (request === version.current) setOptions(result);
      };
      void load(false).then(() => load(true)).catch(e => setError(String(e)));
    };
    refresh();
    const unModel = listen("model:changed", refresh);
    const unCg = listen("chatgpt:changed", refresh);
    return () => {
      version.current++;
      unModel.then(f => f()).catch(() => {});
      unCg.then(f => f()).catch(() => {});
    };
  }, [short]);

  useEffect(() => {
    if (!menu) return;
    const outside = (e: PointerEvent) => {
      if (!root.current?.contains(e.target as Node)) setMenu(false);
    };
    document.addEventListener("pointerdown", outside, true);
    return () => document.removeEventListener("pointerdown", outside, true);
  }, [menu]);

  const select = async (model: string, effort: string | null) => {
    if (!options || saving) return;
    version.current++;
    setSaving(true);
    setError("");
    try {
      setOptions(await invoke<ModelState>("set_model", {
        short, model, effort,
      }));
    } catch (e) {
      setError(String(e));
    } finally {
      setSaving(false);
    }
  };

  if (!options) return error ? <span role="alert">{error}</span> : null;
  const modelName = options.models.find(m => m.slug === options.model)?.displayName || options.model || "Model";
  return (
    <div className="model-controls" ref={root} onMouseDown={e => e.preventDefault()}>
      {error && <span role="alert">{error}</span>}
      <button className="model-trigger" type="button" disabled={saving} aria-expanded={menu}
        onClick={() => setMenu(open => !open)}>
        <span>{modelName}</span>
        <span>{effortLabel(options.effort)}</span>
      </button>
      {menu && <div className="model-menu">
        <div className="model-list">
          {options.models.map(m => (
            <button key={m.slug} type="button" aria-pressed={m.slug === options.model}
              onClick={() => void select(m.slug, null)}>
              <span>{m.displayName}</span>
              {m.slug === options.model && (
                <svg aria-hidden="true" width="16" height="16" viewBox="0 0 16 16">
                  <path d="M3 8l3 3 7-7" fill="none" stroke="currentColor" strokeWidth="2"
                    strokeLinecap="round" strokeLinejoin="round" />
                </svg>
              )}
            </button>
          ))}
        </div>
        {options.efforts.length > 0 && (
          <EffortSlider options={options} saving={saving}
            onSelect={value => select(options.model, value)} />
        )}
      </div>}
    </div>
  );
}

type Mode = "compact" | "card";
type ReplyOrigin = { left: number; top: number; width: number; height: number };
type PanelState = {
  mode: Mode;
  snapshot: Snapshot;
  continued: boolean;
  canResume: boolean;
  turns: Turn[];
  pinned: boolean;
  /** Launcher x offset inside the window: 0, or more when the card unfolds leftward. */
  dx: number;
  /** The card window's size `[w, h]` (logical px); the user can resize it. */
  card: [number, number];
  model: string;
  deepModel: string;
  hasApiKey: boolean;
  /** Thumbnail of the front window, captured at summon (null until ready / no permission). */
  screenThumb: string | null;
  screenUnavailable?: boolean;
  /** The conversation on screen (null: nothing asked yet). */
  convId: string | null;
  /** Its agent task: running, or ended without becoming a turn (failed / stopped). */
  task: Task | null;
  /** Background tasks of other conversations that need the user or are running. */
  notices: Notice[];
  /** Past short conversations, newest first. */
  history: ConversationSummary[];
  /** What the card shows: a short conversation, or the main conversation with Fairy. */
  view: "short" | "main";
};
type Live = {
  question: string;
  answer: string;
  startedMs: number;
  error?: string;
  delegated?: boolean;
  steps: Step[];
  /** Keep the attachments of this exact turn, even if the hotkey captures a new window. */
  pasted?: string[];
  screenThumb?: string | null;
  looked?: boolean;
  /** Memory saved or searched while answering. */
  memory: MemoryOp[];
};

/** Modifier shown in shortcut hints: ⌘ on macOS, Ctrl elsewhere (the Win key is the OS's). */

/** The error text Rust sends when the user stopped the agent (shown as neutral, not red). */
const STOPPED = "agent 已停止";
type Status = "idle" | "thinking" | "done" | "error";

// What a pick puts in the box: the command itself (the backend tells the model what
// it means, fairy.rs `expand_slash`). /wechat and /watch still work when typed.
const slashCommands = [
  { name: "/compact", hint: "立即压缩当前对话上下文", input: "/compact" },
  { name: "/usage", hint: "查看模型用量详情", input: "/usage" },
  { name: "/record", hint: "开始示范录制浏览器工作流", input: "/record" },
  { name: "/workflow", hint: "查看和运行已保存的工作流", input: "/workflow" },
  { name: "/schedule", hint: "定时任务 · 后面接一句话就是新加一个", input: "/schedule " },
];

// Geometry shared by the layout and the expand animation, in window coordinates.
// The window origin never moves between launcher and card; when the card has to
// unfold to the left, the window is card-wide from the start and the launcher is
// drawn `dx` (from Rust) in from its left edge.
// The card floats inside the window with room for its CSS shadow (same on both systems).
// w / h follow the card window's size, which the user can drag (setCardWindow).
const CARD = { x: 14, y: 14, w: 532, h: 492, r: 20 };
const PILL = { x: 16, y: 120, w: 428, h: 50 };
const INPUT_LINE_H = 20;
const INPUT_MAX_H = 120; // up to 6 lines before scrolling
const EYE = { x: 16, y: 8, size: 64 };
// Sent when the input is empty but there is selected text to ask about.
const DEFAULT_SELECTION_QUESTION = "解释一下选中的内容";
const DOT = { cx: CARD.x + CARD.w - 26, cy: CARD.y + 26, size: 10 };
/** The card window is `[w, h]` (logical px, from lib.rs): the card is inset 14 px (28 px
 *  at the bottom, for its shadow), and the status dot follows its top-right corner. */
function setCardWindow([w, h]: [number, number]) {
  CARD.w = w - 28;
  CARD.h = h - 48;
  DOT.cx = CARD.x + CARD.w - 26;
}
const SPRING = "cubic-bezier(.32,.72,0,1)"; // the iOS sheet curve

type Region = { x: number; y: number; w: number; h: number; r: number };
const cardRegion = (): Region => ({ x: CARD.x, y: CARD.y, w: CARD.w, h: CARD.h, r: CARD.r });
/** The eye the card folds into when it docks (same size as the dock's eye, dock.rs). */
const DOCK_EYE = 48;
/** Card → eye fold (ms); dock.rs (panel hide, flight start) and Dock.tsx (eye bloom) follow it. */
const CARD_FOLD_MS = 420;
/** clip-path that shrinks the card to a circle the size of that eye, on the status dot. */
const dockClip = () => {
  const t = DOT.cy - DOCK_EYE / 2 - CARD.y;
  const l = DOT.cx - DOCK_EYE / 2 - CARD.x;
  return `inset(${t}px ${CARD.w - l - DOCK_EYE}px ${CARD.h - t - DOCK_EYE}px ${l}px round ${DOCK_EYE / 2}px)`;
};
/** Native macOS blur under these rects; the web surfaces above them are translucent. */
// The themed surfaces are opaque, so clear any native blur.
const blur = (_regions: Region[], fadeMs: number) => invoke("set_vibrancy", { regions: [], fadeMs }).catch(() => {});

/** Keyframes for the eye's flight from its launcher spot (card coordinates) to the
 *  corner dot along a quadratic Bézier lifted above both ends; reversed to fly back. */
function eyeArc(dx: number, fadeEnd = false): Keyframe[] {
  const x0 = EYE.x + dx + EYE.size / 2, y0 = EYE.y + EYE.size / 2;
  const x2 = DOT.cx, y2 = DOT.cy;
  const x1 = (x0 + x2) / 2, y1 = Math.min(y0, y2) - 70;
  const endScale = DOT.size / EYE.size;
  return Array.from({ length: 13 }, (_, i) => {
    const p = i / 12;
    const x = (1 - p) ** 2 * x0 + 2 * (1 - p) * p * x1 + p ** 2 * x2;
    const y = (1 - p) ** 2 * y0 + 2 * (1 - p) * p * y1 + p ** 2 * y2;
    const s = 1 + (endScale - 1) * p ** 1.4;
    const kf: Keyframe = { transform: `translate(${x - x0}px, ${y - y0}px) scale(${s})`, offset: p };
    if (fadeEnd) {
      kf.opacity = p < 0.72 ? 1 : Math.max(0, 1 - (p - 0.72) / 0.28);
    }
    return kf;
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
const pillRegion = (dx: number, h = PILL.h) => ({ x: PILL.x + dx, y: PILL.y, w: PILL.w, h, r: PILL.h / 2 });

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
      title={on ? "取消附带截图" : "附带截图"}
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

const relTime = (epochSec: number) => {
  const diff = Math.max(0, Math.floor(Date.now() / 1000) - epochSec);
  if (diff < 60) return "刚刚";
  if (diff < 3600) return `${Math.floor(diff / 60)} 分钟前`;
  if (diff < 86400) return `${Math.floor(diff / 3600)} 小时前`;
  return `${Math.floor(diff / 86400)} 天前`;
};

/** Damped spring curve (Apple-style tactile settle: ζ = 0.88, ω = 16.5), normalized to [0, 1]. */
function replySpring(t: number): number {
  if (t <= 0) return 0;
  if (t >= 1) return 1;
  const zeta = 0.88;
  const w = 16.5;
  const wd = w * Math.sqrt(1 - zeta * zeta);
  const raw = (x: number) => 1 - Math.exp(-zeta * w * x) * (Math.cos(wd * x) + ((zeta * w) / wd) * Math.sin(wd * x));
  return raw(t) / raw(1);
}

const NOTICE_LABEL: Record<Notice["kind"], string> = { approval: "要你确认", done: "做完了", failed: "没做成", running: "在做", fairy: "Fairy" };

/** One background task that needs the user: what it is, and what to do about it. */
function NoticeRow({ n, onOpen, more }: { n: Notice; onOpen: (n: Notice) => void; more?: number }) {
  const answer = (allow: boolean, rest = false) => invoke("answer_approval", { taskId: n.taskId, allow, rest });
  return (
    <div className={`notice-row n-${n.kind}`} onMouseDown={(e) => e.preventDefault()}>
      <span className="notice-mark" />
      <button className="notice-text" onClick={() => onOpen(n)} title="打开对话">
        <span className="notice-kind">{n.fairy ? "Fairy" : NOTICE_LABEL[n.kind]}</span>
        <span className="notice-body">{n.kind === "done" || n.kind === "running" ? n.title : n.text}</span>
      </button>
      {n.kind === "approval" ? (
        <>
          <button className="notice-btn" onClick={() => answer(false)}>拒绝</button>
          <button className="notice-btn" onClick={() => answer(true, true)} title="允许本次及后续常规操作，高风险操作仍需单独确认">常规免问</button>
          <button className="notice-btn primary" onClick={() => answer(true)}>允许</button>
        </>
      ) : n.kind !== "running" ? (
        <button className="notice-x" title="知道了" aria-label="知道了" onClick={() => invoke("dismiss_notice", { taskId: n.taskId })}>
          <svg viewBox="0 0 16 16" width="10" height="10"><path d="M4.5 4.5l7 7M11.5 4.5l-7 7" stroke="currentColor" strokeWidth="1.6" strokeLinecap="round" /></svg>
        </button>
      ) : null}
      {!!more && <span className="notice-more">+{more}</span>}
    </div>
  );
}

const trackerKinds = { mail_reply: "邮件", web_watch: "网页", mcp_watch: "MCP", goal: "目标" };
type Tracker = {
  id: string;
  title: string;
  kind: keyof typeof trackerKinds;
  state: "active" | "triggered" | "paused" | "completed" | "expired";
  last_checked: number;
  last_summary: string;
};

function lastTrackerCheck(checked: number) {
  if (!checked) return "尚未检查";
  const minutes = Math.max(0, Math.floor((Date.now() / 1000 - checked) / 60));
  if (minutes < 1) return "刚刚检查";
  if (minutes < 60) return `${minutes} 分钟前`;
  if (minutes < 1440) return `${Math.floor(minutes / 60)} 小时前`;
  return `${Math.floor(minutes / 1440)} 天前`;
}

/** Fairy's eye beside her messages in the main chat (px; App.css .main-eye matches). */
const EMPTY_MAIN_MSGS: MainMsg[] = [];
function ChecklistPill({
  messages,
  checklists,
  onJumpTo,
}: {
  messages: MainMsg[];
  checklists: ReturnType<typeof useChecklistStates>;
  onJumpTo: (msgId: string) => void;
}) {
  const [open, setOpen] = useState(false);
  const [pending, setPending] = useState<Set<string>>(() => new Set());
  const [error, setError] = useState("");
  const root = useRef<HTMLDivElement>(null);
  const pill = useRef<HTMLButtonElement>(null);

  const parsed = useMemo(() => {
    const out: Array<{ msgId: string; checklistId: string; title: string; items: ReturnType<typeof extractChecklists>[number]["data"]["items"] }> = [];
    for (let i = messages.length - 1; i >= 0; i--) {
      const m = messages[i];
      if (m.role !== "fairy" || !m.id) continue;
      const cards = extractChecklists(m.text);
      for (let j = cards.length - 1; j >= 0; j--) {
        const card = cards[j];
        const checklistId = card.index ? `${m.id}-checklist-${card.index}` : m.id;
        out.push({ msgId: m.id, checklistId, title: card.data.title, items: card.data.items });
      }
    }
    return out;
  }, [messages]);

  const active = useMemo(() => {
    const out: Array<{
      msgId: string;
      checklistId: string;
      title: string;
      completed: number;
      remaining: number;
      items: Array<{ id: string; text: string; done: boolean; note?: string }>;
    }> = [];
    for (const entry of parsed) {
      const items = entry.items.map((item) => ({
        ...item,
        done: checklists.states.get(`${entry.checklistId}:${item.id}`) ?? item.done,
      }));
      const completed = items.filter((item) => item.done).length;
      const remaining = items.length - completed;
      if (remaining > 0) {
        out.push({ ...entry, items, completed, remaining });
      }
    }
    return out;
  }, [parsed, checklists.states]);

  const totalRemaining = active.reduce((sum, entry) => sum + entry.remaining, 0);

  useEffect(() => {
    if (active.length === 0) setOpen(false);
  }, [active.length]);

  useEffect(() => {
    if (!open) return;
    const closeOutside = (event: PointerEvent) => {
      if (event.target instanceof Node && !root.current?.contains(event.target)) setOpen(false);
    };
    const closeOnEscape = (event: KeyboardEvent) => {
      if (event.key !== "Escape") return;
      event.stopPropagation();
      setOpen(false);
      pill.current?.focus();
    };
    document.addEventListener("pointerdown", closeOutside);
    document.addEventListener("keydown", closeOnEscape, true);
    return () => {
      document.removeEventListener("pointerdown", closeOutside);
      document.removeEventListener("keydown", closeOnEscape, true);
    };
  }, [open]);

  async function toggleItem(checklistId: string, itemId: string, done: boolean) {
    const key = `${checklistId}:${itemId}`;
    if (pending.has(key)) return;
    setError("");
    setPending((previous) => new Set(previous).add(key));
    try {
      await checklists.toggle(checklistId, itemId, done);
    } catch (reason) {
      setError(`清单更新失败 · ${reason}`);
    } finally {
      setPending((previous) => {
        const next = new Set(previous);
        next.delete(key);
        return next;
      });
    }
  }

  if (active.length === 0) return null;
  const tip = active.length > 1
    ? `${active.length} 份清单 · ${totalRemaining} 项待办`
    : `${totalRemaining} 项待办`;

  return (
    <div className="tracker-head" ref={root} onMouseDown={(event) => event.stopPropagation()}>
      <button
        ref={pill}
        className="tracker-pill"
        type="button"
        data-tip={tip}
        data-tip-side="below"
        aria-expanded={open}
        aria-controls={open ? "checklist-popover" : undefined}
        onClick={() => { setOpen(!open); setError(""); }}
      >
        todo · {totalRemaining}
      </button>
      {open && (
        <div id="checklist-popover" className="tracker-popover checklist-popover" role="region" aria-label="待办清单">
          {error && <p className="tracker-error" role="alert">{error}</p>}
          <ul>
            {active.map((entry) => (
              <li className="tracker-row" key={entry.checklistId}>
                <div className="checklist-popover-head">
                  <button
                    type="button"
                    className="checklist-popover-title"
                    title="定位到消息"
                    onClick={() => {
                      setOpen(false);
                      onJumpTo(entry.msgId);
                    }}
                  >
                    {entry.title}
                  </button>
                  <span className="checklist-count">{entry.completed}/{entry.items.length}</span>
                </div>
                <ul className="checklist-items checklist-popover-items">
                  {entry.items.map((item) => {
                    const key = `${entry.checklistId}:${item.id}`;
                    const busy = pending.has(key);
                    return (
                      <li className={`checklist-item${item.done ? " done" : ""}`} key={item.id}>
                        <label className="checklist-label">
                          <input
                            type="checkbox"
                            checked={item.done}
                            aria-disabled={busy}
                            onChange={(e) => { if (!busy) void toggleItem(entry.checklistId, item.id, e.currentTarget.checked); }}
                          />
                          <span className="checklist-box" aria-hidden="true" />
                          <span className="checklist-text">{item.text}</span>
                        </label>
                      </li>
                    );
                  })}
                </ul>
              </li>
            ))}
          </ul>
        </div>
      )}
    </div>
  );
}

function TrackerPill() {
  const [trackers, setTrackers] = useState<Tracker[]>([]);
  const [open, setOpen] = useState(false);
  const [pending, setPending] = useState<Set<string>>(() => new Set());
  const [error, setError] = useState("");
  const [, setClock] = useState(0);
  const root = useRef<HTMLDivElement>(null);
  const pill = useRef<HTMLButtonElement>(null);
  const request = useRef(0);
  const refresh = useCallback(async () => {
    const sequence = ++request.current;
    const items = await invoke<Tracker[]>("trackers_list");
    if (sequence === request.current) setTrackers(items);
  }, []);

  useEffect(() => {
    let mounted = true;
    const load = () => {
      if (mounted) refresh().catch(() => {});
    };
    const unlisten = listen("trackers:changed", load);
    unlisten.then(load).catch(load);
    return () => {
      mounted = false;
      request.current++;
      unlisten.then((un) => un()).catch(() => {});
    };
  }, [refresh]);

  useEffect(() => {
    if (!open) return;
    const closeOutside = (event: PointerEvent) => {
      if (event.target instanceof Node && !root.current?.contains(event.target)) setOpen(false);
    };
    const closeOnEscape = (event: KeyboardEvent) => {
      if (event.key !== "Escape") return;
      event.stopPropagation();
      setOpen(false);
      pill.current?.focus();
    };
    document.addEventListener("pointerdown", closeOutside);
    document.addEventListener("keydown", closeOnEscape, true);
    const timer = window.setInterval(() => setClock((clock) => clock + 1), 60_000);
    return () => {
      document.removeEventListener("pointerdown", closeOutside);
      document.removeEventListener("keydown", closeOnEscape, true);
      window.clearInterval(timer);
    };
  }, [open]);

  const ongoing = trackers.filter((tracker) => tracker.state !== "completed" && tracker.state !== "expired");
  const activeCount = ongoing.length;
  useEffect(() => {
    if (activeCount === 0) setOpen(false);
  }, [activeCount]);

  async function act(command: string, tracker: Tracker, args: Record<string, boolean> = {}) {
    const key = `${tracker.id}:${command}`;
    setPending((previous) => new Set(previous).add(key));
    setError("");
    try {
      await invoke(command, { id: tracker.id, ...args });
      await refresh();
    } catch (reason) {
      setError(String(reason));
    } finally {
      setPending((previous) => {
        const next = new Set(previous);
        next.delete(key);
        return next;
      });
    }
  }

  if (activeCount === 0) return null;
  return (
    <div className="tracker-head" ref={root} onMouseDown={(event) => event.stopPropagation()}>
      <button
        ref={pill}
        className="tracker-pill"
        type="button"
        data-tip="持续跟踪"
        data-tip-side="below"
        aria-expanded={open}
        aria-controls={open ? "tracker-popover" : undefined}
        onClick={() => { setOpen(!open); setError(""); }}
      >
        watching · {activeCount}
      </button>
      {open && (
        <div id="tracker-popover" className="tracker-popover" role="region" aria-label="持续跟踪器">
          {error && <p className="tracker-error" role="alert">{error}</p>}
          <ul>
            {ongoing.map((tracker) => {
              const paused = tracker.state === "paused";
              const checking = pending.has(`${tracker.id}:tracker_run_now`);
              const mutating = pending.has(`${tracker.id}:tracker_toggle_pause`) || pending.has(`${tracker.id}:tracker_delete`);
              return (
                <li className="tracker-row" key={tracker.id}>
                  <div className="tracker-row-title">
                    <strong>{tracker.title}</strong>
                    <span className="tracker-kind">{trackerKinds[tracker.kind]}</span>
                  </div>
                  <div className="tracker-meta">{paused && "已暂停 · "}{lastTrackerCheck(tracker.last_checked)}</div>
                  {tracker.last_summary && <p className="tracker-summary">{tracker.last_summary}</p>}
                  <div className="tracker-actions">
                    <button type="button" disabled={checking || mutating} onClick={() => void act("tracker_run_now", tracker)}>
                      {checking ? "检查中…" : "立即检查"}
                    </button>
                    <button type="button" disabled={mutating} onClick={() => void act("tracker_toggle_pause", tracker, { paused: !paused })}>
                      {paused ? "恢复" : "暂停"}
                    </button>
                    <button type="button" disabled={mutating} onClick={() => void act("tracker_delete", tracker)}>结束</button>
                  </div>
                </li>
              );
            })}
          </ul>
        </div>
      )}
    </div>
  );
}

type ScheduleItem = {
  id: string;
  kind: string;
  title: string;
  text: string;
  next_run: number;
  rule: string;
  repeats: boolean;
  by: string;
  sender: string | null;
};

const scheduleKinds: Record<string, string> = { remind: "提醒", routine: "例行任务", followup: "跟进", mail_digest: "邮件摘要" };
/** Asks the schedule pill to open (the `/schedule` command). */
const SCHEDULE_OPEN = "fairy:schedule-open";

function scheduleWhen(secs: number) {
  const at = new Date(secs * 1000);
  const time = at.toLocaleTimeString("zh-CN", { hour: "2-digit", minute: "2-digit", hour12: false });
  const today = new Date();
  today.setHours(0, 0, 0, 0);
  const days = Math.floor((new Date(at).setHours(0, 0, 0, 0) - today.getTime()) / 86_400_000);
  if (days === 0) return `今天 ${time}`;
  if (days === 1) return `明天 ${time}`;
  if (days === 2) return `后天 ${time}`;
  const date = at.toLocaleDateString("zh-CN", {
    year: at.getFullYear() === today.getFullYear() ? undefined : "numeric", month: "numeric", day: "numeric", weekday: "short",
  });
  return `${date} ${time}`;
}

function scheduleSource(item: ScheduleItem) {
  if (item.by === "email") return `来自${item.sender || "邮件"}`;
  if (item.by === "fairy" || item.by === "reflect") return "Fairy 安排的";
  return "";
}

function SchedulePill() {
  const [items, setItems] = useState<ScheduleItem[]>([]);
  const [open, setOpen] = useState(false);
  const [pending, setPending] = useState<Set<string>>(() => new Set());
  const [error, setError] = useState("");
  const [, setClock] = useState(0);
  const root = useRef<HTMLDivElement>(null);
  const pill = useRef<HTMLButtonElement>(null);
  const request = useRef(0);
  const refresh = useCallback(async () => {
    const sequence = ++request.current;
    const list = await invoke<ScheduleItem[]>("schedule_list");
    if (sequence === request.current) setItems(list);
  }, []);

  useEffect(() => {
    let mounted = true;
    const load = () => {
      if (mounted) refresh().catch(() => {});
    };
    const unlisten = listen("schedule:changed", load);
    unlisten.then(load).catch(load);
    const show = () => {
      load();
      setError("");
      setOpen(true);
    };
    window.addEventListener(SCHEDULE_OPEN, show);
    return () => {
      mounted = false;
      request.current++;
      unlisten.then((un) => un()).catch(() => {});
      window.removeEventListener(SCHEDULE_OPEN, show);
    };
  }, [refresh]);

  useEffect(() => {
    if (!open) return;
    const closeOutside = (event: PointerEvent) => {
      if (event.target instanceof Node && !root.current?.contains(event.target)) setOpen(false);
    };
    const closeOnEscape = (event: KeyboardEvent) => {
      if (event.key !== "Escape") return;
      event.stopPropagation();
      setOpen(false);
      pill.current?.focus();
    };
    document.addEventListener("pointerdown", closeOutside);
    document.addEventListener("keydown", closeOnEscape, true);
    const timer = window.setInterval(() => setClock((clock) => clock + 1), 60_000);
    return () => {
      document.removeEventListener("pointerdown", closeOutside);
      document.removeEventListener("keydown", closeOnEscape, true);
      window.clearInterval(timer);
    };
  }, [open]);

  async function cancel(item: ScheduleItem) {
    setPending((previous) => new Set(previous).add(item.id));
    setError("");
    try {
      await invoke("schedule_delete", { id: item.id });
      await refresh();
    } catch (reason) {
      setError(String(reason));
    } finally {
      setPending((previous) => {
        const next = new Set(previous);
        next.delete(item.id);
        return next;
      });
    }
  }

  // Hidden while empty, unless `/schedule` asked to see the (empty) list.
  if (items.length === 0 && !open) return null;
  return (
    <div className="tracker-head" ref={root} onMouseDown={(event) => event.stopPropagation()}>
      <button
        ref={pill}
        className="tracker-pill"
        type="button"
        data-tip="定时任务"
        data-tip-side="below"
        aria-expanded={open}
        aria-controls={open ? "schedule-popover" : undefined}
        onClick={() => { setOpen(!open); setError(""); }}
      >
        schedule · {items.length}
      </button>
      {open && (
        <div id="schedule-popover" className="tracker-popover" role="region" aria-label="定时任务">
          {error && <p className="tracker-error" role="alert">{error}</p>}
          {items.length === 0 ? (
            <p className="schedule-empty">还没有定时任务。可以输入 /schedule 加一句话，比如“/schedule 每个工作日 9 点提醒我看邮件”。</p>
          ) : (
            <ul>
              {items.map((item) => {
                const source = scheduleSource(item);
                const about = item.text && item.text !== item.title ? item.text : "";
                return (
                  <li className="tracker-row schedule-row" key={item.id}>
                    <div className="tracker-row-title">
                      <strong>{item.title}</strong>
                      <span className="tracker-kind">{scheduleKinds[item.kind] ?? item.kind}</span>
                    </div>
                    <div className="tracker-meta">
                      {scheduleWhen(item.next_run)}{item.repeats && ` · ${item.rule}`}{source && ` · ${source}`}
                    </div>
                    {about && <p className="tracker-summary">{about}</p>}
                    <div className="tracker-actions">
                      <button type="button" disabled={pending.has(item.id)} onClick={() => void cancel(item)}>
                        {pending.has(item.id) ? "取消中…" : "取消"}
                      </button>
                    </div>
                  </li>
                );
              })}
            </ul>
          )}
        </div>
      )}
    </div>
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
  // Bumped when the card is resized (re-renders, refits the native blur).
  const [cardTick, setCardTick] = useState(0);
  const [input, setInput] = useState("");
  const [includeContext, setIncludeContext] = useState(true);
  // Screenshot of the front window: sent when the model asks for it, or always when
  // the user pins it with the thumbnail button.
  const [attachScreen, setAttachScreen] = useState(false);
  const [live, setLive] = useState<Live | null>(null);
  // The agent task of the conversation on screen (owned by the backend; see tasks.rs).
  const [agentTask, setAgentTask] = useState<Task | null>(null);
  // Background tasks of other conversations that need the user.
  const [notices, setNotices] = useState<Notice[]>([]);
  const convIdRef = useRef<string | null>(null);
  const viewRef = useRef<"short" | "main">("short");
  const pendingTaskRef = useRef<string | null>(null);
  const bubbleRef = useRef<HTMLDivElement>(null);
  // The main conversation with Fairy, and Fairy's reply while it streams in.
  const [mainView, setMainView] = useState<MainView | null>(null);
  const [mainLive, setMainLive] = useState<string | null>(null);
  const [mainLiveActivity, setMainLiveActivity] = useState<string | null>(null);
  const mainStream = useRef(0);
  const wechatConnected = useWechatConnection();
  const checklists = useChecklistStates();
  const [draggingFiles, setDraggingFiles] = useState(false);
  const [inputFocused, setInputFocused] = useState(false);
  const [slashDismissed, setSlashDismissed] = useState<string | null>(null);
  const [slashIndex, setSlashIndex] = useState(0);
  const [compactStatus, setCompactStatus] = useState<{ target: string | null; text: string } | null>(null);
  const [page, setPage] = useState<"usage" | "settings" | null>(null);
  const [showScrollBottom, setShowScrollBottom] = useState(false);
  const pageReturnScrollRef = useRef<{ atBottom: boolean; top: number } | null>(null);
  const cuStatus = useComputerUseStatus();
  const showCdpPill = !!cuStatus.taskId && !cuStatus.fullOverlay;
  const mainRequest = useRef(0);
  // How many of the latest messages to fetch (grows as the user scrolls up past them),
  // and how many of those to render.
  const mainLimit = useRef(120);
  const [mainShown, setMainShown] = useState(MAIN_PAGE);
  // The newest refresh in flight: an older one's result is dropped, so whoever needs
  // the fresh view waits for this one.
  const mainPending = useRef<Promise<void>>(Promise.resolve());
  const refreshMain = useCallback(() => {
    const request = ++mainRequest.current;
    const done = (async () => {
      try {
        const next = await invoke<MainView>("main_state", { limit: mainLimit.current });
        if (request === mainRequest.current) setMainView(next);
      } catch (error) {
        invoke("frontend_log", { msg: `main_state failed: ${error}` });
      }
    })();
    mainPending.current = done;
    return done;
  }, []);
  // Main-chat reply target (pill resting above the top-left of the composer) and its FLIP flight.
  const [replyTo, setReplyTo] = useState<ReplyRef | null>(null);
  const [replySeq, setReplySeq] = useState(0);
  const [replyFlying, setReplyFlying] = useState(false);
  const [highlightedId, setHighlightedId] = useState<string | null>(null);
  const replyOriginRef = useRef<{ rect: ReplyOrigin; bg: string } | null>(null);
  const replyPillRef = useRef<HTMLDivElement>(null);
  const replyFlyerRef = useRef<HTMLDivElement>(null);
  const highlightTimerRef = useRef(0);
  // ← list of past short conversations (launcher only).
  const drawerRef = useRef<HTMLDivElement>(null);
  const [historyOpen, setHistoryOpen] = useState(false);
  const [historyClosing, setHistoryClosing] = useState(false);
  const [historyIdx, setHistoryIdx] = useState(0);
  const historyCloseTimer = useRef(0);
  const [status, setStatus] = useState<Status>("idle");
  const [metrics, setMetrics] = useState("");
  const [flying, setFlying] = useState(false);
  const [leaving, setLeaving] = useState(false);
  const [windowVisible, setWindowVisible] = useState(false);
  const [pendingPaint, setPendingPaint] = useState<{ generation: number; request: number } | null>(null);
  const [glass, setGlass] = useState(false);
  // The card's own fade-in is for opening straight into a card; when the launcher
  // expands into it, the morph is the entrance.
  const [cardIntro, setCardIntro] = useState(true);
  const [collapsing, setCollapsing] = useState(false); // card → launcher in progress ("+")
  // Docking (see dock.rs): the card folds into the eye, which then lives in the dock
  // window at the screen edge until it is recalled and the card unfolds again.
  const [dock, setDock] = useState<"none" | "folding" | "docked" | "unfolding">("none");
  const [restored, setRestored] = useState(false);
  const [eyeSeq, setEyeSeq] = useState(0);
  // Which launcher eye's glitch-in has finished playing (then its two extra animated
  // clone SVGs are dropped). Keyed, so a fresh eye never renders one frame without it.
  const [glitchPlayed, setGlitchPlayed] = useState("");
  const foldAnims = useRef<Animation[]>([]);
  const [shift, setShift] = useState(false); // launcher drawn at card offset until the window shrinks
  const [quiet, setQuiet] = useState(false); // launcher shown without its entrance animation
  const [{ images: pastedImages, files: attachedFiles, reading, error: attachmentError }, showFiles] = useState(emptyDraft);
  const [attachments] = useState(() => new AttachmentDraft(showFiles));
  const shortRequest = useRef(0);
  // Switching chats detaches the old stream from this view. Its backend
  // task still finishes and notifies the conversation that started it.
  const leaveDraft = useCallback(() => {
    shortRequest.current++;
    pendingTaskRef.current = null;
    attachments.clear();
  }, [attachments]);
  const fileInputRef = useRef<HTMLInputElement>(null);
  const chipRef = useRef<HTMLButtonElement>(null);
  const noteChipRef = useRef<HTMLDivElement>(null);
  const eyePress = useRef<{ id: number; x: number; y: number; dragged: boolean } | null>(null);
  const panelOpenRequest = useRef(0);
  const pillSlotRef = useRef<HTMLDivElement>(null);

  const inputRef = useRef<HTMLTextAreaElement>(null);
  // Hold Space to dictate using the configured native speech provider. Whether the input holds dictated text
  // (sent along, so the model allows for transcription errors; cleared with the input).
  const dictatedRef = useRef(false);
  const voice = useVoice(inputRef, setInput, () => (dictatedRef.current = true));
  useEffect(() => {
    if (!input) dictatedRef.current = false;
  }, [input]);
  const composingRef = useRef(false);
  const compositionEndAtRef = useRef(0);
  const [inputH, setInputH] = useState(INPUT_LINE_H);
  const compactHRef = useRef(204);
  const scrollRef = useRef<HTMLDivElement>(null);
  const mainScrollEntry = useRef<string>("");
  const mainAtBottom = useRef(true);
  const lastScrollTopRef = useRef(0);
  const progScrollUntilRef = useRef(0);
  const cardRef = useRef<HTMLDivElement>(null);
  const cardInnerRef = useRef<HTMLDivElement>(null);
  const flyerRef = useRef<HTMLDivElement>(null);
  const expandPending = useRef(false);

  /** Take a panel state: the conversation, its task and the notices go with it. */
  const takeState = useCallback((s: PanelState, fetchMain = true) => {
    if (s.card) setCardWindow(s.card);
    setState(s);
    convIdRef.current = s.convId;
    viewRef.current = s.view;
    setAgentTask(s.task);
    setNotices(s.notices);
    if (s.view === "main" && fetchMain) refreshMain();
  }, [refreshMain]);
  const refresh = useCallback(async (openRequest?: number) => {
    const s = await invoke<PanelState>("panel_state");
    if (openRequest !== undefined) {
      if (openRequest !== panelOpenRequest.current) return;
      if (s.view === "main") await refreshMain();
      if (openRequest !== panelOpenRequest.current) return;
    }
    takeState(s, openRequest === undefined);
    setMode(s.mode);
  }, [takeState, refreshMain]);

  useEffect(() => {
    // Dev-only scripted keys (see the debug thread in lib.rs), e.g. "Enter", "ArrowUp",
    // "meta+n", or "text=hi" to fill the input.
    // Dev builds only: log what moves in the main chat (animations starting, rows
    // mounting and unmounting), to find out why a bubble flashes.
    let stopChatTrace = () => {};
    if (import.meta.env.DEV) {
      const log = (msg: string) => invoke("frontend_log", { msg: `[chat-trace] ${msg}` }).catch(() => {});
      const rowName = (el: Element | null) => (el ? el.getAttribute("data-msg-id") ?? "live" : "-");
      const onAnim = (e: AnimationEvent) => {
        const el = e.target as HTMLElement;
        if (!el.closest?.(".main-chat")) return;
        log(`anim ${e.animationName} on .${(el.getAttribute("class") ?? el.tagName).trim().replace(/\s+/g, ".").slice(0, 50)} row=${rowName(el.closest(".main-row"))}`);
      };
      document.addEventListener("animationstart", onAnim, true);
      const observer = new MutationObserver((records) => {
        for (const r of records) {
          if (!(r.target instanceof HTMLElement) || !r.target.classList.contains("main-chat")) continue;
          r.addedNodes.forEach((n) => n instanceof HTMLElement && n.classList.contains("main-row") && log(`+row ${rowName(n)} ${n.className}`));
          r.removedNodes.forEach((n) => n instanceof HTMLElement && n.classList.contains("main-row") && log(`-row ${rowName(n)}`));
        }
      });
      observer.observe(document.body, { childList: true, subtree: true });
      stopChatTrace = () => { document.removeEventListener("animationstart", onAnim, true); observer.disconnect(); };
    }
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
    const unScreen = listen("panel:screen", () => refresh());
    const unTask = listen<Task>("task:update", ({ payload: t }) => {
      if (t.convId === convIdRef.current || t.id === pendingTaskRef.current) setAgentTask(t);
    });
    // A task's answer became a turn of its conversation: show the turn.
    const unConv = listen<string>("conv:changed", ({ payload }) => {
      if (payload === convIdRef.current) invoke<PanelState>("panel_state").then(takeState);
    });
    const unMain = listen("main:changed", () => {
      if (viewRef.current === "main") invoke<PanelState>("panel_state").then(takeState);
    });
    const unPresence = listen<PresenceState>("presence:state", ({ payload }) =>
      setNotices(payload.notices.filter((n) => viewRef.current === "main" || n.convId !== convIdRef.current)),
    );
    const unRestore = listen("panel:restore", () => {
      // Back from the eye: what the task did meanwhile (and it now counts as seen).
      panelOpenRequest.current += 1;
      invoke<PanelState>("panel_state").then(takeState);
      setWindowVisible(true);
      setLeaving(false);
      setRestored(true);
      setEyeSeq((n) => n + 1);
      setDock("unfolding");
    });
    const unHide = listen("panel:hide", () => {
      setPage(null);
      // Exit animation, then let Rust order the window out. Ending fully transparent
      // means the next show starts from a blank frame instead of flashing old content.
      setLeaving(true);
      setDraggingFiles(false);
      blur([], 150);
      setTimeout(() => invoke("finish_hide"), 170);
    });
    const unHidden = listen("window:hidden", () => {
      setPage(null);
      panelOpenRequest.current += 1;
      setWindowVisible(false);
      setLeaving(true);
    }, { target: "main" });
    const un = listen<number>("panel:open", async ({ payload: generation }) => {
      // Keep the stage blank until the fresh mode and content can render together.
      const request = ++panelOpenRequest.current;
      leaveDraft();
      setWindowVisible(false);
      await refresh(request);
      if (request !== panelOpenRequest.current) return;
      foldAnims.current.forEach((a) => a.cancel());
      foldAnims.current = [];
      setRestored(false);
      setDock("none");
      setLeaving(false);
      setWindowVisible(true);
      setCardIntro(true);
      setCollapsing(false);
      setShift(false);
      setQuiet(false);
      setInput("");
      setIncludeContext(true);
      setAttachScreen(false);
      setLive(null);
      mainStream.current += 1;
      setMainLive(null);
      setMainLiveActivity(null);
      setReplyTo(null);
      setReplyFlying(false);
      clearTimeout(historyCloseTimer.current);
      setHistoryOpen(false);
      setHistoryClosing(false);
      setHistoryIdx(0);
      setMetrics("");
      setFlying(false);
      setStatus("idle");
      setOpenSeq((n) => n + 1); // remount → replay the entrance animation
      setPendingPaint({ generation, request });
    }, { target: "main" });
    refresh();
    return () => {
      un.then((f) => f());
      unHide.then((f) => f());
      unHidden.then((f) => f());
      unDock.then((f) => f());
      unRestore.then((f) => f());
      unScreen.then((f) => f());
      unTask.then((f) => f());
      unConv.then((f) => f());
      unPresence.then((f) => f());
      unMain.then((f) => f());
      unDebug.then((f) => f());
      stopChatTrace();
    };
  }, [refresh, leaveDraft]);

  // Wait for the fresh stage to commit and paint before asking macOS to reveal it.
  useLayoutEffect(() => {
    if (!pendingPaint) return;
    const { generation, request } = pendingPaint;
    let revealFrame = 0;
    const frame = requestAnimationFrame(() => {
      if (request !== panelOpenRequest.current) return;
      inputRef.current?.focus();
      revealFrame = requestAnimationFrame(() => {
        if (request === panelOpenRequest.current) {
          void invoke("panel_painted", { generation }).catch(() => {});
        }
      });
    });
    return () => {
      cancelAnimationFrame(frame);
      cancelAnimationFrame(revealFrame);
    };
  }, [pendingPaint]);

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
        blur([cardRegion()], 320);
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
      const a = flyer.animate(eyeArc(dx, true), { duration: 680, easing: SPRING, fill: "forwards" });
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

  // "+" in the card: the expand transition played backwards. Content fades, the card
  // folds back into the pill, the dot flies home and grows into the eye; then the
  // window shrinks under an identical-looking launcher with a fresh short conversation.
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
      takeState(await invoke<PanelState>("new_conversation"));
      setLive(null);
      mainStream.current += 1;
      setMainLive(null);
      setMainLiveActivity(null);
      setReplyTo(null);
      setReplyFlying(false);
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
      for (const el of [pillSlotRef.current, chipRef.current, noteChipRef.current, bubbleRef.current, drawerRef.current]) {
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
              { clipPath: dockClip(), opacity: 1, offset: 0.82 },
              { clipPath: dockClip(), opacity: 0 },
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
      for (const el of [pillSlotRef.current, chipRef.current, noteChipRef.current, bubbleRef.current, drawerRef.current]) {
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
          // Unfold smoothly from the dot spot with an instant soft fade-in (no sudden pop).
          card.animate(
            [
              { clipPath: dockClip(), opacity: 0 },
              { clipPath: dockClip(), opacity: 1, offset: 0.14 },
              { clipPath: FULL_CLIP, opacity: 1 },
            ],
            {
              duration: 380,
              easing: "cubic-bezier(0.3, 0, 0.15, 1)",
              fill: "both",
            },
          ),
        );
      const inner = cardInnerRef.current;
      if (inner) anims.push(inner.animate([{ opacity: 0 }, { opacity: 1 }], { duration: 220, delay: 160, easing: SPRING, fill: "both" }));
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
      [...foldAnims.current, ...anims].forEach((a) => a.cancel());
      foldAnims.current = [];
      setDock("none");
      if (mode === "card") {
        setGlass(true);
        blur([cardRegion()], 280);
      }
      requestAnimationFrame(() => inputRef.current?.focus());
    }).catch(() => {});
    return () => {
      cancelled = true;
      cancelAnimationFrame(raf);
      cancelAnimationFrame(raf2);
    };
  }, [dock, mode]);

  const pasteH = (pastedImages.length > 0 ? 52 : 0) + (reading || attachmentError ? 26 : 0);
  const pillH = PILL.h + Math.max(0, inputH - INPUT_LINE_H) + pasteH;

  // Auto-grow the textarea as text wraps past one line (up to INPUT_MAX_H).
  useLayoutEffect(() => {
    const el = inputRef.current;
    if (!el) return;
    el.style.height = "0px";
    const next = Math.max(INPUT_LINE_H, Math.min(INPUT_MAX_H, el.scrollHeight));
    el.style.height = `${next}px`;
    el.style.overflowY = el.scrollHeight > INPUT_MAX_H ? "auto" : "hidden";
    setInputH((prev) => (prev === next ? prev : next));
  }, [input, mode, openSeq, page]);

  const glitchKey = `${eyeSeq}:${openSeq}`;
  useEffect(() => {
    if (mode !== "compact" || quiet) return;
    const t = window.setTimeout(() => setGlitchPlayed(glitchKey), 360);
    return () => clearTimeout(t);
  }, [mode, quiet, glitchKey]);

  // Grow/shrink the compact launcher window downward when the pill expands past 1 line.
  useEffect(() => {
    if (mode !== "compact" || historyOpen || historyClosing || leaving || collapsing || shift || dock !== "none") {
      compactHRef.current = 204;
      return;
    }
    const target = 204 + Math.max(0, inputH - INPUT_LINE_H) + pasteH;
    if (target === compactHRef.current) return;
    compactHRef.current = target;
    invoke<number>("set_compact_height", { height: target })
      .then((d) => setState((s) => (s ? { ...s, dx: d } : s)))
      .catch(() => {});
  }, [inputH, pasteH, mode, historyOpen, historyClosing, leaving, collapsing, shift, dock]);

  // Keep the native blur in sync with the visible surfaces.
  useEffect(() => {
    if (leaving || collapsing || shift || dock !== "none" || expandPending.current || flying) return;
    if (mode === "card") {
      setGlass(true);
      blur([cardRegion()], 300);
      return;
    }
    const id = requestAnimationFrame(() => {
      // Pill first: expanding keeps exactly this region (index 0) a moment longer.
      const regions: Region[] = [pillRegion(dx, pillH)];
      // Layout box, not getBoundingClientRect(): the chip is mid entrance animation
      // (translated/scaled), and the blur must sit where it will come to rest.
      const chip = chipRef.current;
      if (chip && chip.offsetWidth) {
        regions.push({ x: chip.offsetLeft + dx, y: chip.offsetTop, w: chip.offsetWidth, h: chip.offsetHeight, r: chip.offsetHeight / 2 });
      }
      const drawer = drawerRef.current;
      if (historyOpen && !historyClosing && drawer && drawer.offsetHeight) {
        regions.push({ x: PILL.x + dx, y: PILL.y + pillH + 8, w: PILL.w, h: drawer.offsetHeight, r: 18 });
      }
      blur(regions, historyOpen ? 260 : 320);
    });
    return () => cancelAnimationFrame(id);
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [mode, openSeq, leaving, collapsing, shift, dx, dock, pillH, cardTick, historyOpen, historyClosing, state?.history.length, state?.snapshot.app, state?.snapshot.selectedText]);

  useLayoutEffect(() => {
    const el = scrollRef.current;
    if (!el) {
      mainScrollEntry.current = "";
      return;
    }
    const key = `${mode}:${state?.view ?? ""}:${state?.convId ?? ""}:${openSeq}`;
    const entering = mainScrollEntry.current !== key;
    mainScrollEntry.current = key;
    if (entering) {
      mainAtBottom.current = true;
      setShowScrollBottom(false);
      if (mode === "card" && state?.view === "main") {
        // Back in the main chat: start again from the latest page.
        mainLimit.current = 120;
        setMainShown(MAIN_PAGE);
      }
    }
    if (entering || mainAtBottom.current) {
      progScrollUntilRef.current = performance.now() + 120;
      el.scrollTo({ top: el.scrollHeight, behavior: "instant" });
      lastScrollTopRef.current = el.scrollTop;
      mainAtBottom.current = true;
    }
  }, [mode, openSeq, state?.convId, state?.turns.length, state?.view, mainView, mainLive, mainLiveActivity, live?.answer, live?.question, agentTask?.steps.length, agentTask?.answer, agentTask?.state]);

  /** Compact → card with the full transition: pill grows into the card, the eye
   *  flies to the corner dot, content rises in. Used by Enter and by ↑ (resume). */
  const canAskSelection = includeContext && !!state?.snapshot.selectedText;
  /** The conversation's agent task is still at work (it runs on when the panel goes). */
  const steering = useRef(false);
  const [steerError, setSteerError] = useState("");
  const agentBusy = isActive(agentTask) && agentTask?.backend !== "quick";
  /** The card shows the main conversation with Fairy. */
  const isMain = mode === "card" && state?.view === "main";
  const compactTarget = isMain ? null : state?.convId ?? "";
  // Never submit a key pasted with a retired shortcut, including in short chats.
  const legacyKeyInput = /^\/(?:api)?key\s+\S/i.test(input.trimStart());
  const localCommand = input.trim().toLowerCase() === "/compact";
  const slashMatches = isMain && inputFocused && input !== slashDismissed && /^\/[a-z]*$/i.test(input)
    ? slashCommands.filter(({ name }) => name.startsWith(input.toLowerCase()))
    : [];
  const slashActive = Math.min(slashIndex, slashMatches.length - 1);
  const fillComposer = (value: string) => {
    dictatedRef.current = false;
    setInput(value);
    setSlashDismissed(value);
    setSlashIndex(0);
    requestAnimationFrame(() => {
      inputRef.current?.focus();
      inputRef.current?.setSelectionRange(value.length, value.length);
    });
  };
  const openPage = useCallback((next: "usage" | "settings") => {
    const el = scrollRef.current;
    if (el) {
      const dist = el.scrollHeight - el.clientHeight - el.scrollTop;
      pageReturnScrollRef.current = { atBottom: dist <= 24, top: el.scrollTop };
    } else {
      pageReturnScrollRef.current = { atBottom: true, top: 0 };
    }
    if (next === "usage") {
      dictatedRef.current = false;
      setInput("");
      setSlashDismissed(null);
      setSlashIndex(0);
    }
    setShowScrollBottom(false);
    setPage(next);
    if (mode === "compact") expandToCard();
  }, [mode]);

  useLayoutEffect(() => {
    if (page) return;
    const saved = pageReturnScrollRef.current;
    if (!saved) return;
    pageReturnScrollRef.current = null;
    const el = scrollRef.current;
    if (!el) return;
    el.style.scrollBehavior = "auto";
    progScrollUntilRef.current = performance.now() + 120;
    el.scrollTop = saved.atBottom ? el.scrollHeight : saved.top;
    el.style.scrollBehavior = "";
    lastScrollTopRef.current = el.scrollTop;
    const dist = el.scrollHeight - el.clientHeight - el.scrollTop;
    mainAtBottom.current = dist <= 24;
    setShowScrollBottom(false);
  }, [page, isMain]);

  useEffect(() => {
    if (!page) return;
    const onKey = (e: KeyboardEvent) => {
      if (e.key === "Escape") {
        e.preventDefault();
        e.stopPropagation();
        setPage(null);
        requestAnimationFrame(() => inputRef.current?.focus());
      }
    };
    window.addEventListener("keydown", onKey, true);
    return () => window.removeEventListener("keydown", onKey, true);
  }, [page]);

  const runCompactCommand = (value: string) => {
    if (value.trim().toLowerCase() !== "/compact") return false;
    dictatedRef.current = false;
    setInput("");
    setSlashDismissed(null);
    setSlashIndex(0);
    const pending = { target: compactTarget, text: "正在压缩上下文" };
    setCompactStatus(pending);
    const finish = (text: string) => setCompactStatus((status) => status === pending ? { ...pending, text } : status);
    void invoke<string>("compact_context", { convId: compactTarget }).then(finish, (error) => finish(String(error)));
    return true;
  };

  const fillSlashCommand = (command: (typeof slashCommands)[number]) => {
    if (runCompactCommand(command.input)) return;
    if (command.name === "/usage") {
      openPage("usage");
      return;
    }
    fillComposer(command.input);
  };
  const busy = status === "thinking" || isActive(agentTask);

  const expandToCard = () => {
    // The launcher keeps its blur until the opaque card covers it (see the morph
    // effect); dropping it here showed the pill washed out for a frame.
    setGlass(false);
    setCardIntro(false);
    expandPending.current = true;
    setFlying(true);
    (async () => {
      await resizeFor("card");
      setMode("card");
    })();
  };


  useEffect(() => {
    const subscription = getCurrentWindow().onDragDropEvent(({ payload }) => {
      // The over event only moves the pointer. Keep the file state from enter.
      if (payload.type === "over") return;
      if (payload.type === "enter") {
        setDraggingFiles(payload.paths.length > 0);
        return;
      }
      setDraggingFiles(false);
      if (payload.type === "drop") {
        for (const path of payload.paths) {
          if (path) attachments.addPath({ name: path.split(/[/\\]/).pop() || path, path, size: 0 });
        }
      }
    }).catch(() => null);
    return () => { subscription.then((unlisten) => unlisten?.()); };
  }, []);

  const onPaste = (e: React.ClipboardEvent<HTMLTextAreaElement>) => {
    const dt = e.clipboardData;
    if (!dt) return;
    const files: File[] = [];
    for (const item of Array.from(dt.items)) {
      if (item.kind === "file") {
        const f = item.getAsFile();
        if (f) files.push(f);
      }
    }
    if (files.length === 0) {
      for (const f of Array.from(dt.files)) {
        files.push(f);
      }
    }
    if (files.length === 0) return;
    e.preventDefault();
    attachments.add(files);
  };

  const send = async (deep: boolean) => {
    if (legacyKeyInput || runCompactCommand(input)) return;
    if (input.trim().toLowerCase() === "/usage") {
      openPage("usage");
      return;
    }
    // With selected text, pasted images, or attached files, an empty input is still valid.
    const draft = await attachments.ready();
    if (!draft) return;
    const { images: imgs, files } = draft;
    const question =
      input.trim() ||
      (files.length > 0
        ? (files.length > 1 ? "请看看我发的这些文件" : "请看看我发的这个文件")
        : imgs.length > 0
          ? (imgs.length > 1 ? "看看这些图" : "看看这张图")
          : canAskSelection ? DEFAULT_SELECTION_QUESTION : "");
    if (agentBusy && agentTask && input.trim()) {
      if (files.length || imgs.length) {
        setSteerError("追加指令仅支持文字，请先移除附件");
        return;
      }
      if (steering.current) return;
      steering.current = true;
      try {
        await invoke("steer_task", { taskId: agentTask.id, message: input.trim() });
        setInput(current => current === input ? "" : current);
        setSteerError("");
      } catch (error) {
        setSteerError(String(error));
      } finally {
        steering.current = false;
      }
      return;
    }
    if (!question || busy) return;
    const request = ++shortRequest.current;
    const dictated = dictatedRef.current && !!input.trim();
    dictatedRef.current = false;
    setInput("");
    attachments.clear();
    setMetrics("");
    setStatus("thinking");
    const pinnedScreen = attachScreen && !!state?.screenThumb;
    const startedMs = Date.now();
    setLive({ question, answer: "", startedMs, steps: [], pasted: imgs, screenThumb: state?.screenThumb, looked: pinnedScreen, memory: [] });
    if (mode === "compact") expandToCard();

    let answer = "";
    let steps: Step[] = [];
    let delegated = false;
    let looked = pinnedScreen;
    let memory: MemoryOp[] = [];
    let frame = 0;
    let failed = false;
    const flush = () => {
      frame = 0;
      setLive((l) => (l?.startedMs === startedMs ? { ...l, answer, steps, delegated, looked, memory } : l));
    };
    const channel = new Channel<StreamEvent>();
    channel.onmessage = (ev) => {
      if (request !== shortRequest.current) return;
      if (ev.kind === "delta") answer += ev.text;
      else if (ev.kind === "look") looked = true;
      else if (ev.kind === "memory") memory = [...memory, ev.op];
      else if (ev.kind === "delegate") {
        // Anything streamed before the hand-off was the router's preamble, not the answer.
        answer = "";
        delegated = true;
        pendingTaskRef.current = ev.taskId;
      } else if (ev.kind === "step") steps = [...steps, ev.step];
      else if (ev.kind === "stepDone")
        steps = steps.map((st) => (st.id === ev.id ? { ...st, ok: ev.ok, durMs: ev.durMs, detail: ev.detail ?? st.detail } : st));
      else if (ev.kind === "error") {
        failed = ev.message !== STOPPED; // stopping is the user's choice, not a failure
        setLive((l) => (l?.startedMs === startedMs ? { ...l, error: ev.message } : l));
      } else if (ev.kind === "done") {
        const total = `共 ${(ev.totalMs / 1000).toFixed(1)} s`;
        setMetrics(ev.ttftMs == null ? total : `首字 ${ev.ttftMs} ms · ${total}`);
      }
      // A timer, not requestAnimationFrame: a hidden (docked) window gets no frames,
      // and the dock still needs the live steps.
      if (!frame) frame = window.setTimeout(flush, 16);
    };
    try {
      await invoke("ask", { question, deep, includeContext, attachScreen, voice: dictated, images: imgs, files, startedMs, onEvent: channel });
    } catch (e) {
      failed = true;
      setLive((l) => (l?.startedMs === startedMs ? { ...l, error: String(e) } : l));
    }
    clearTimeout(frame);
    if (request !== shortRequest.current) return;
    flush();
    setStatus(failed ? "error" : "done");
    const panel = await invoke<PanelState>("panel_state");
    if (request !== shortRequest.current) return;
    takeState(panel);
    pendingTaskRef.current = null;
    setLive((l) => (l?.startedMs === startedMs && !l.error ? null : l));
  };

  /** ↓ in the launcher (or a Fairy notice): the main conversation with Fairy. */
  const openMain = async () => {
    leaveDraft();
    if (historyOpen) closeHistory();
    const s = await invoke<PanelState>("open_main");
    await refreshMain();
    takeState(s, false);
    setLive(null);
    setStatus("idle");
    setMetrics("");
    if (mode === "compact") expandToCard();
    requestAnimationFrame(() => inputRef.current?.focus());
  };

  /** Open a short conversation (a Fairy task's, from the main view). */
  const openConversation = async (convId: string) => {
    leaveDraft();
    takeState(await invoke<PanelState>("open_conversation", { id: convId }));
    setLive(null);
    setReplyTo(null);
    setReplyFlying(false);
    setStatus("done");
    setMetrics("");
  };

  /** A notice was clicked: Fairy's open the main conversation, a task's its short one. */
  const openNotice = async (n: Notice) => {
    if (n.fairy) return openMain();
    leaveDraft();
    if (historyOpen) closeHistory();
    const s = await invoke<PanelState>("open_task", { taskId: n.taskId });
    takeState(s);
    setLive(null);
    setStatus("done");
    if (mode === "compact") expandToCard();
  };

  const history = state?.history ?? [];

  /** ← in the launcher: past short conversations. */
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
    leaveDraft();
    clearTimeout(historyCloseTimer.current);
    setHistoryOpen(false);
    setHistoryClosing(false);
    const s = await invoke<PanelState>("open_conversation", { id });
    takeState(s);
    setLive(null);
    setStatus("done");
    expandToCard();
  };

  const deleteHistory = async (id: string) => {
    const s = await invoke<PanelState>("delete_conversation", { id });
    takeState(s);
    setHistoryIdx((i) => Math.max(0, Math.min(i, s.history.length - 1)));
  };

  useEffect(() => {
    if (!historyOpen || !drawerRef.current) return;
    const active = drawerRef.current.querySelector<HTMLElement>(".history-item.active");
    active?.scrollIntoView({ block: "nearest" });
  }, [historyOpen, historyIdx]);

  const startReply = useCallback((ref: ReplyRef, bubbleEl: HTMLElement | null) => {
    if (bubbleEl) {
      const r = bubbleEl.getBoundingClientRect();
      const bg = getComputedStyle(bubbleEl).backgroundColor;
      replyOriginRef.current = { rect: { left: r.left, top: r.top, width: r.width, height: r.height }, bg };
      setReplyFlying(true);
    } else {
      replyOriginRef.current = null;
      setReplyFlying(false);
    }
    setReplyTo(ref);
    setReplySeq((n) => n + 1);
    requestAnimationFrame(() => inputRef.current?.focus());
  }, []);

  const clearReply = useCallback(() => {
    replyOriginRef.current = null;
    setReplyTo(null);
    setReplyFlying(false);
    requestAnimationFrame(() => inputRef.current?.focus());
  }, []);

  const mainViewRef = useRef(mainView);
  mainViewRef.current = mainView;
  const mainShownRef = useRef(mainShown);
  mainShownRef.current = mainShown;
  const jumpAfterRender = useRef<string | null>(null);
  const jumpToMessage = useCallback((msgId: string) => {
    const scroller = scrollRef.current;
    if (!scroller) return;
    const el = Array.from(scroller.querySelectorAll<HTMLElement>("[data-msg-id]")).find((n) => n.dataset.msgId === msgId);
    if (!el) {
      // Older than the rows on screen: show down to it, then jump.
      const list = mainViewRef.current?.messages ?? [];
      const at = list.findIndex((m) => m.id === msgId);
      if (at >= 0 && list.length - at > mainShownRef.current) {
        jumpAfterRender.current = msgId;
        setMainShown(list.length - at);
      }
      return;
    }
    mainAtBottom.current = false;
    el.scrollIntoView({ behavior: "smooth", block: "center" });
    clearTimeout(highlightTimerRef.current);
    setHighlightedId(msgId);
    highlightTimerRef.current = window.setTimeout(() => setHighlightedId(null), 1200);
  }, []);
  useEffect(() => {
    const id = jumpAfterRender.current;
    if (!id) return;
    jumpAfterRender.current = null;
    requestAnimationFrame(() => jumpToMessage(id));
  }, [mainShown, jumpToMessage]);

  // Older messages: render the next page above, or fetch more when all fetched ones
  // show. The distance from the bottom is kept, so the view does not jump.
  const olderAnchor = useRef<{ gap: number; view: MainView | null; fetching: boolean } | null>(null);
  const mainHasOlder = (mainView?.messages.length ?? 0) >= mainLimit.current;
  const showOlder = useCallback(() => {
    const el = scrollRef.current;
    const loaded = mainViewRef.current?.messages.length ?? 0;
    const fetching = mainShownRef.current >= loaded;
    if (fetching && loaded < mainLimit.current) return;
    if (el) olderAnchor.current = { gap: el.scrollHeight - el.scrollTop, view: mainViewRef.current, fetching };
    setMainShown((n) => n + MAIN_PAGE);
    if (fetching) {
      mainLimit.current += 120;
      void refreshMain();
    }
  }, [refreshMain]);
  useLayoutEffect(() => {
    const anchor = olderAnchor.current;
    const el = scrollRef.current;
    if (!anchor || !el) return;
    el.style.scrollBehavior = "auto"; // the scroller is smooth; this must not glide
    progScrollUntilRef.current = performance.now() + 120;
    el.scrollTop = el.scrollHeight - anchor.gap;
    el.style.scrollBehavior = "";
    lastScrollTopRef.current = el.scrollTop;
    if (!anchor.fetching || mainView !== anchor.view) olderAnchor.current = null;
  }, [mainShown, mainView]);
  const openConvRef = useRef(openConversation);
  openConvRef.current = openConversation;
  const openConvStable = useCallback((convId: string) => void openConvRef.current(convId), []);

  // Apple-style FLIP bubble → capsule flight: shrinks the quoted message bubble along a
  // gentle spring arc and lands it on the top-left corner of the composer.
  useLayoutEffect(() => {
    if (!replyFlying || !replyTo) return;
    const origin = replyOriginRef.current;
    const pill = replyPillRef.current;
    const card = cardRef.current;
    const flyer = replyFlyerRef.current;
    if (!origin || !pill || !card || !flyer || window.matchMedia("(prefers-reduced-motion: reduce)").matches) {
      setReplyFlying(false);
      return;
    }
    const cardRect = card.getBoundingClientRect();
    // Positions below are in the card's frame; the flyer sits in the footer.
    const baseRect = (flyer.offsetParent ?? card).getBoundingClientRect();
    const ox = baseRect.left - cardRect.left;
    const oy = baseRect.top - cardRect.top;
    const dstRect = pill.getBoundingClientRect();
    const pillStyle = getComputedStyle(pill);
    const dstBg = pillStyle.backgroundColor;
    // The flyer lands as the pill looks (ring included), so swapping them shows nothing.
    const dstShadow = pillStyle.boxShadow;
    // A bubble painted with a gradient has a transparent background colour: start
    // from the pill's colour then, not from nothing.
    const transparent = (c: string) => c === "transparent" || /rgba\([^)]*,\s*0\)$/.test(c);
    const srcBg = transparent(origin.bg) ? dstBg : origin.bg;
    const x0 = origin.rect.left - cardRect.left - ox;
    const y0 = Math.max(50, Math.min(cardRect.height - 64, origin.rect.top - cardRect.top)) - oy;
    const w0 = Math.min(origin.rect.width, cardRect.width - 44);
    const h0 = Math.min(origin.rect.height, 136);
    const x2 = dstRect.left - cardRect.left - ox;
    const y2 = dstRect.top - cardRect.top - oy;
    const w2 = dstRect.width;
    const h2 = dstRect.height;
    const dx = x2 - x0;
    const cx = x0 + dx * 0.56;
    const cy = y0 + (y2 - y0) * 0.28 - (Math.abs(dx) > 60 ? 18 : 6);

    const steps = 24;
    const frames: Keyframe[] = [];
    for (let i = 0; i <= steps; i++) {
      const t = i / steps;
      const p = replySpring(t);
      const q = Math.max(0, Math.min(1.015, p));
      const u = Math.max(0, Math.min(1, p));
      const x = (1 - q) * (1 - q) * x0 + 2 * (1 - q) * q * cx + q * q * x2;
      const y = (1 - q) * (1 - q) * y0 + 2 * (1 - q) * q * cy + q * q * y2;
      const w = w0 + (w2 - w0) * u;
      const h = h0 + (h2 - h0) * u;
      const r = 18 + (h2 / 2 - 18) * u;
      const lift = Math.sin(Math.min(1, t) * Math.PI);
      const kf: Keyframe = {
        transform: `translate3d(${x.toFixed(2)}px, ${y.toFixed(2)}px, 0)`,
        width: `${w.toFixed(2)}px`,
        height: `${h.toFixed(2)}px`,
        borderRadius: `${r.toFixed(2)}px`,
        boxShadow: `0 ${(2 + lift * 10).toFixed(1)}px ${(6 + lift * 18).toFixed(1)}px -4px rgba(15, 20, 60, ${(0.06 + lift * 0.18).toFixed(3)})`,
        offset: t,
      };
      if (i === 0) kf.backgroundColor = srcBg;
      if (i === steps) {
        kf.backgroundColor = dstBg;
        kf.boxShadow = dstShadow;
      }
      frames.push(kf);
    }

    const anim = flyer.animate(frames, { duration: 400, easing: "linear", fill: "forwards" });
    const inner = flyer.querySelector<HTMLElement>(".reply-flyer-inner");
    const innerAnim = inner?.animate(
      [
        { opacity: 0, transform: "scale(0.92)", offset: 0 },
        { opacity: 0, transform: "scale(0.94)", offset: 0.36 },
        { opacity: 1, transform: "none", offset: 0.82 },
        { opacity: 1, transform: "none", offset: 1 },
      ],
      { duration: 400, easing: "ease-out", fill: "forwards" },
    );
    let cancelled = false;
    anim.finished
      .then(() => {
        if (!cancelled) setReplyFlying(false);
      })
      .catch(() => {});
    return () => {
      cancelled = true;
      anim.cancel();
      innerAnim?.cancel();
    };
  }, [replySeq, replyFlying, replyTo]);

  /** Say something to Fairy; its reply streams in. */
  const sendMain = async () => {
    if (legacyKeyInput || runCompactCommand(input)) return;
    if (input.trim().toLowerCase() === "/usage") {
      openPage("usage");
      return;
    }
    // A bare /schedule shows the list; with words after it, it goes to Fairy to add.
    const draft = await attachments.ready();
    if (!draft) return;
    const { images: imgs, files } = draft;
    if (input.trim().toLowerCase() === "/schedule" && !imgs.length && !files.length) {
      setInput("");
      window.dispatchEvent(new Event(SCHEDULE_OPEN));
      return;
    }
    const text =
      input.trim() ||
      (files.length > 0
        ? (files.length > 1 ? "请看看我发的这些文件" : "请看看我发的这个文件")
        : imgs.length > 0 ? (imgs.length > 1 ? "看看这些图" : "看看这张图") : "");
    if (!text || mainLive !== null) return;
    const dictated = dictatedRef.current && !!input.trim();
    dictatedRef.current = false;
    const target = replyTo;
    setInput("");
    attachments.clear();
    setReplyTo(null);
    setReplyFlying(false);
    replyOriginRef.current = null;
    const stream = ++mainStream.current;
    setMainLiveActivity(null);
    setMainLive("");
    let reply = "";
    let frame = 0;
    const channel = new Channel<StreamEvent>();
    channel.onmessage = (ev) => {
      if (mainStream.current !== stream) return;
      if (ev.kind === "step" && ev.step.kind === "tool") {
        setMainLiveActivity(ev.step.text);
      } else if (ev.kind === "done" || ev.kind === "error") {
        setMainLiveActivity(null);
      }
      if (ev.kind !== "delta") return;
      setMainLiveActivity(null);
      reply += ev.text;
      if (!frame) frame = window.setTimeout(() => {
        frame = 0;
        if (mainStream.current !== stream) return;
        setMainLive(cleanMainStream(reply));
      }, 16);
    };
    try {
      await invoke("main_ask", { text, replyTo: target?.id ?? null, voice: dictated, images: imgs, files, onEvent: channel });
    } catch (e) {
      invoke("frontend_log", { msg: `main_ask failed: ${e}` });
    }
    clearTimeout(frame);
    if (mainStream.current === stream) setMainLiveActivity(null);
    // The reply is saved and announced (main:changed), which starts a refresh of its
    // own; ours may be dropped for it. Take the streamed text away only once the view
    // that holds the saved reply is in, or the reply blinks out and back.
    await refreshMain();
    let pending = mainPending.current;
    while (true) {
      await pending;
      if (pending === mainPending.current) break;
      pending = mainPending.current;
    }
    if (mainStream.current === stream) setMainLive(null);
  };

  const onKeyDown = async (e: React.KeyboardEvent<HTMLTextAreaElement>) => {
    if (e.nativeEvent.isComposing || composingRef.current || e.nativeEvent.keyCode === 229 || e.key === "Process") return;
    // WebKit/WKWebView fires compositionend right before the Enter/Escape keydown
    // that committed or cancelled IME composition (with isComposing=false).
    if ((e.key === "Enter" || e.key === "Escape") && performance.now() - compositionEndAtRef.current < 80) {
      e.preventDefault();
      compositionEndAtRef.current = 0;
      return;
    }
    if (voice.onKeyDown(e)) return;
    if (slashActive >= 0) {
      if (e.key === "ArrowUp" || e.key === "ArrowDown") {
        e.preventDefault();
        const change = e.key === "ArrowUp" ? -1 : 1;
        setSlashIndex((slashActive + change + slashMatches.length) % slashMatches.length);
        return;
      }
      if (e.key === "Escape") {
        e.preventDefault();
        setSlashDismissed(input);
        return;
      }
      if ((e.key === "Enter" || e.key === "Tab") && !e.shiftKey) {
        e.preventDefault();
        fillSlashCommand(slashMatches[slashActive]);
        return;
      }
    }
    if (e.key === "Tab" && ghost) {
      e.preventDefault();
      setInput(ghost);
      return;
    }
    if (e.key === "Enter" && !e.shiftKey) {
      e.preventDefault();
      if (mode === "compact" && historyOpen && !historyClosing && history.length > 0) {
        const chosen = history[Math.min(historyIdx, history.length - 1)];
        if (chosen) return pickHistory(chosen.id);
      }
      if (isMain) sendMain();
      else send(e.metaKey || e.ctrlKey);
    } else if (e.key === "Escape") {
      e.preventDefault();
      if (mode === "compact" && historyOpen) {
        closeHistory();
        return;
      }
      if (isMain && replyTo) {
        clearReply();
        return;
      }
      // Dismissing the panel is separate from the explicit Stop button.
      invoke("hide_panel");
    } else if (mode === "compact" && !input && historyOpen && !historyClosing && (e.key === "ArrowDown" || e.key === "ArrowUp")) {
      // Inside the ← list: move the selection (↑ past the top closes it).
      e.preventDefault();
      if (e.key === "ArrowDown") setHistoryIdx((i) => (history.length ? (i + 1) % history.length : 0));
      else if (historyIdx <= 0) closeHistory();
      else setHistoryIdx((i) => i - 1);
    } else if (e.key === "ArrowLeft" && !input && mode === "compact") {
      e.preventDefault();
      if (historyOpen && !historyClosing) closeHistory();
      else openHistory();
    } else if (e.key === "ArrowDown" && !input && mode === "compact") {
      e.preventDefault();
      openMain();
    } else if (e.key === "ArrowUp" && !input && mode === "compact" && state?.canResume) {
      e.preventDefault();
      leaveDraft();
      const s = await invoke<PanelState>("resume_previous");
      takeState(s);
      setStatus("done");
      expandToCard();
    } else if (e.key === "ArrowUp" && !input && mode === "card" && status !== "thinking" && !e.metaKey && !e.ctrlKey && !e.altKey && !e.shiftKey) {
      e.preventDefault();
      newConversation();
    } else if (e.key === "n" && (e.metaKey || e.ctrlKey)) {
      e.preventDefault();
      newConversation();
    }
  };

  /** "+" / ⌘N / ↑: a fresh short conversation. From the card (a short one or the main
   *  conversation) it folds back into the launcher; agent tasks keep running. */
  const newConversation = async () => {
    leaveDraft();
    if (mode === "card") {
      if (collapsing) return;
      blur([], 120);
      setGlass(false);
      setCollapsing(true);
      return;
    }
    takeState(await invoke<PanelState>("new_conversation"));
    setLive(null);
    setStatus("idle");
    setMetrics("");
    if (mode === "compact") setOpenSeq((n) => n + 1);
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
  const taskShown = agentTask && (agentBusy || !live || live.delegated || agentTask.state === "stopped") ? agentTask : null;
  const liveShown = taskShown ? null : live;
  // Guess the next line whenever the conversation on screen settles on a new state.
  const ghost = useComposerSuggestion(input, {
    settled: mode === "card" && !page && !legacyKeyInput && !busy && mainLive === null && !collapsing,
    view: state?.view,
    conversationId: state?.convId,
    turnCount: state?.turns.length,
    mainMessages: mainView?.messages,
  });

  // Drag the card's bottom-left corner: it grows left and down, its top-right corner stays.
  const resizeRef = useRef<{ sx: number; sy: number; w: number; h: number; raf: number; last: [number, number] } | null>(null);
  const resizeSyncRef = useRef<{ inFlight: boolean; pending: { w: number; h: number; done: boolean } | null }>({
    inFlight: false,
    pending: null,
  });
  const applyCardSize = async (w: number, h: number, done: boolean) => {
    const sync = resizeSyncRef.current;
    if (sync.inFlight) {
      sync.pending = { w, h, done: done || Boolean(sync.pending?.done) };
      return;
    }
    sync.inFlight = true;
    let cur: { w: number; h: number; done: boolean } | null = { w, h, done };
    try {
      while (cur) {
        const next = cur;
        sync.pending = null;
        const r = await invoke<{ dx: number; w: number; h: number }>("set_card_size", next).catch(() => null);
        if (r) {
          setCardWindow([r.w, r.h]);
          setState((s) => (s ? { ...s, dx: r.dx, card: [r.w, r.h] } : s));
          if (next.done) setCardTick((n) => n + 1);
        }
        cur = sync.pending;
      }
    } finally {
      sync.inFlight = false;
    }
  };
  const startResize = (e: React.PointerEvent<HTMLDivElement>) => {
    if (e.button !== 0) return;
    e.preventDefault();
    e.stopPropagation();
    e.currentTarget.setPointerCapture(e.pointerId);
    const w = CARD.w + 28, h = CARD.h + 48;
    resizeRef.current = { sx: e.screenX, sy: e.screenY, w, h, raf: 0, last: [w, h] };
  };
  const moveResize = (e: React.PointerEvent<HTMLDivElement>) => {
    const r = resizeRef.current;
    if (!r) return;
    r.last = [r.w - (e.screenX - r.sx), r.h + (e.screenY - r.sy)];
    if (r.raf) return;
    r.raf = requestAnimationFrame(() => {
      if (!resizeRef.current) return;
      resizeRef.current.raf = 0;
      applyCardSize(resizeRef.current.last[0], resizeRef.current.last[1], false);
    });
  };
  const endResize = (e: React.PointerEvent<HTMLDivElement>) => {
    const r = resizeRef.current;
    if (!r) return;
    resizeRef.current = null;
    if (r.raf) cancelAnimationFrame(r.raf);
    if (e.currentTarget.hasPointerCapture(e.pointerId)) e.currentTarget.releasePointerCapture(e.pointerId);
    applyCardSize(r.last[0], r.last[1], true);
  };

  const composer = (
    <div className={`composer in-${mode} ${pastedImages.length || reading || attachmentError ? "has-paste" : ""}`}>
      {steerError && agentBusy && <div role="alert">{steerError}</div>}
      {legacyKeyInput && <div className="slash-popover compaction-status" role="alert">请在左上角设置中填写密钥，当前输入不会发送。</div>}
      {!input && compactStatus?.target === compactTarget && (
        <div className="slash-popover compaction-status" role="status">{compactStatus.text}</div>
      )}
      {slashMatches.length > 0 && (
        <div className="slash-popover" id="slash-commands" role="listbox" aria-label="快捷命令">
          {slashMatches.map((command, index) => (
            <div
              id={`slash-command-${index}`}
              className="slash-option"
              role="option"
              aria-selected={index === slashActive}
              key={command.name}
              onMouseMove={() => setSlashIndex(index)}
              onMouseDown={(e) => e.preventDefault()}
              onClick={() => fillSlashCommand(command)}
            >
              <span className="slash-name">{command.name}</span>
              <span className="slash-hint">{command.hint}</span>
            </div>
          ))}
        </div>
      )}
      {(reading || attachmentError) && (
        <div className="attachment-status" role={attachmentError ? "alert" : "status"}>
          <span>{attachmentError || "正在读取附件…"}</span>
          {attachmentError && <button type="button" onClick={() => attachments.dismissError()} aria-label="忽略附件错误">×</button>}
        </div>
      )}
      {pastedImages.length > 0 && (
        <div className="paste-strip">
          {pastedImages.map((src, idx) => (
            <div className="paste-thumb" key={idx}>
              <img src={src} alt="" />
              <button
                type="button"
                className="paste-del"
                aria-label="移除图片"
                onClick={() => attachments.remove("images", idx)}
              >
                ×
              </button>
            </div>
          ))}
        </div>
      )}
      <div className="composer-row">
        <div className="input-wrap">
          {ghost && <ComposerGhost input={input} suggestion={ghost} />}
          <textarea
            ref={inputRef}
            rows={1}
            value={input}
            placeholder={
              voice.phase === "recording"
                ? voice.partial || (voice.provider === "doubao" ? "豆包转写中… Esc 取消" : "正在听… 松开空格结束（Esc 取消）")
                : voice.phase === "transcribing"
                  ? voice.partial || "正在转成文字…"
                  : ghost
                ? ""
                : isMain
                ? "跟 Fairy 说…"
                : mode === "card"
                ? "继续追问…"
                : canAskSelection
                  ? "问点什么… 回车直接解释选中内容"
                  : state?.canResume
                    ? "问点什么… ↑ 上次 · ← 历史 · ↓ Fairy"
                    : "问点什么…"
            }
            onChange={(e) => {
              setInput(e.target.value);
              setCompactStatus(null);
              setSteerError("");
              setSlashDismissed(null);
              setSlashIndex(0);
              if (e.target.value && historyOpen) closeHistory();
            }}
            aria-controls={slashActive >= 0 ? "slash-commands" : undefined}
            aria-activedescendant={slashActive >= 0 ? `slash-command-${slashActive}` : undefined}
            aria-autocomplete={isMain ? "list" : undefined}
            onPaste={onPaste}
            onCompositionStart={() => {
              composingRef.current = true;
            }}
            onCompositionEnd={() => {
              composingRef.current = false;
              compositionEndAtRef.current = performance.now();
            }}
            onKeyDown={onKeyDown}
            onKeyUp={voice.onKeyUp}
            onFocus={() => setInputFocused(true)}
            onBlur={() => {
              setInputFocused(false);
              voice.onBlur();
            }}
            spellCheck={false}
          />
        </div>
        <input
          ref={fileInputRef}
          type="file"
          multiple
          style={{ display: "none" }}
          onChange={(e) => {
            const list = e.target.files ? Array.from(e.target.files) : [];
            e.target.value = "";
            if (list.length > 0) attachments.add(list);
          }}
        />
        <button
          type="button"
          className="attach-btn"
          data-tip="添加文件"
          aria-label="添加文件"
          onClick={() => fileInputRef.current?.click()}
        >
          <svg viewBox="0 0 16 16" width="14" height="14" aria-hidden>
            <path d="M10.8 4.2 5.9 9.1a1.6 1.6 0 1 0 2.3 2.3l5.1-5.1a3 3 0 1 0-4.2-4.2L3.8 7.4a4.4 4.4 0 1 0 6.2 6.2l4.1-4.1" fill="none" stroke="currentColor" strokeWidth="1.4" strokeLinecap="round" strokeLinejoin="round" />
          </svg>
        </button>
        <MicButton v={voice} />
        {isMain ? (
          <button className={`send ${input.trim() || pastedImages.length > 0 || attachedFiles.length > 0 ? "ready" : ""}`} onClick={sendMain} aria-label="发送" disabled={mainLive !== null && !localCommand}>
            <svg viewBox="0 0 16 16" width="14" height="14">
              <path d="M8 13V3M3.5 7.5 8 3l4.5 4.5" fill="none" stroke="currentColor" strokeWidth="1.8" strokeLinecap="round" strokeLinejoin="round" />
            </svg>
          </button>
        ) : busy && !localCommand && !(agentBusy && input.trim()) ? (
          <button
            className="send stop"
            onClick={() => (agentTask && isActive(agentTask) ? invoke("stop_task", { taskId: agentTask.id }) : invoke("stop"))}
            aria-label="停止"
            data-tip="停止"
          >
            <svg viewBox="0 0 16 16" width="12" height="12">
              <rect x="3.5" y="3.5" width="9" height="9" rx="2" fill="currentColor" />
            </svg>
          </button>
        ) : (
          <button className={`send ${input.trim() || canAskSelection || pastedImages.length > 0 || attachedFiles.length > 0 ? "ready" : ""}`} onClick={() => send(false)} aria-label="发送">
            <svg viewBox="0 0 16 16" width="14" height="14">
              <path d="M8 13V3M3.5 7.5 8 3l4.5 4.5" fill="none" stroke="currentColor" strokeWidth="1.8" strokeLinecap="round" strokeLinejoin="round" />
            </svg>
          </button>
        )}
      </div>
    </div>
  );

  const stageVisibility = windowVisible ? undefined : "hidden";
  if (mode === "compact") {
    const launcherState: FairyState = notices.some((n) => n.kind === "approval")
      ? "alert"
      : notices.some((n) => n.kind === "running")
        ? "thinking"
        : "idle";
    const launcherGlitch: FairyGlitch = dock === "folding" || dock === "docked" ? "out" : !quiet && glitchPlayed !== glitchKey ? "in" : null;
    return (
      <div
        className={`stage compact ${leaving ? "leaving" : ""} ${quiet ? "quiet" : ""} ${restored ? "restored" : ""} ${dock !== "none" ? "docking" : ""}`}
        key={`c${openSeq}`}
        style={{ position: "absolute", top: 0, left: dx, width: 460, visibility: stageVisibility }}
      >
        <button
          type="button"
          className="eye-slot"
          style={{ left: EYE.x, top: EYE.y }}
          aria-label="进入 Fairy Live"
          title="点击进入 Fairy Live · 拖动移动面板"
          onPointerDown={(e) => {
            if (e.button !== 0 || !e.isPrimary) return;
            eyePress.current = { id: e.pointerId, x: e.screenX, y: e.screenY, dragged: false };
            e.currentTarget.setPointerCapture(e.pointerId);
          }}
          onPointerMove={(e) => {
            const press = eyePress.current;
            if (!press || press.id !== e.pointerId || press.dragged || !(e.buttons & 1)) return;
            if (!e.currentTarget.hasPointerCapture(e.pointerId)) return;
            if (Math.hypot(e.screenX - press.x, e.screenY - press.y) < 5) return;
            // Native dragging can consume pointerup or leave a trailing click.
            press.dragged = true;
            e.currentTarget.releasePointerCapture(e.pointerId);
            void getCurrentWindow().startDragging();
          }}
          onPointerCancel={() => { eyePress.current = null; }}
          onClick={(e) => {
            const press = eyePress.current;
            eyePress.current = null;
            if (e.detail && (!press || press.dragged)) return;
            void invoke("live_show").catch((err) => setCompactStatus({ target: compactTarget, text: String(err) }));
          }}
        >
          <FairyEye key={eyeSeq} size={EYE.size} state={launcherState} glitch={windowVisible ? launcherGlitch : null} still={!windowVisible} />
        </button>
        {notices.length > 0 && (
          <div className="eye-bubble" ref={bubbleRef} style={{ left: EYE.x + EYE.size + 10, top: 18, maxWidth: PILL.x + PILL.w - (EYE.x + EYE.size + 10) }}>
            <NoticeRow n={notices[0]} onOpen={openNotice} more={notices.length - 1} />
          </div>
        )}
        {label && (
          <button
            ref={chipRef}
            className={`chip ${includeContext ? "" : "off"}`}
            onClick={() => setIncludeContext((v) => !v)}
            title="切换上下文"
          >
            <span className="chip-dot" />
            {label}
          </button>
        )}
        {state?.snapshot.note && !label && <div className="chip warn" ref={noteChipRef}>{state.snapshot.note}</div>}
        {state?.screenUnavailable && !pastedImages.length && (
          <span className="screen-unavailable" title="无法截取这个窗口，请手动粘贴截图"
            style={{ position: "absolute", right: 460 - PILL.x - PILL.w, top: 82 }}>截图不可用</span>
        )}
        {state?.screenThumb && (
          <ScreenThumb
            src={state.screenThumb}
            on={attachScreen}
            onToggle={() => setAttachScreen((v) => !v)}
            style={{ position: "absolute", right: 460 - PILL.x - PILL.w, top: 82 }}
          />
        )}
        <div className="pill-slot" ref={pillSlotRef} style={{ left: PILL.x, top: PILL.y, width: PILL.w, minHeight: PILL.h }}>
          {composer}
        </div>
        {historyOpen && (
          <div
            ref={drawerRef}
            className={`history-drawer ${historyClosing ? "closing" : ""}`}
            style={{ left: PILL.x, top: PILL.y + pillH + 8, width: PILL.w }}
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
                        {h.byFairy && <span className="history-badge fairy">Fairy</span>}
                        {h.app && !h.byFairy && <span>{h.app}</span>}
                        <span>{h.turnCount > 0 ? `${h.turnCount} 轮` : "进行中"}</span>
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
      style={{ visibility: stageVisibility }}
    >
      <div
        className={`card ${glass ? "glass" : ""}`}
        ref={cardRef}
        style={{ left: CARD.x, top: CARD.y, right: CARD.x, bottom: 48 - CARD.y, borderRadius: CARD.r }}
      >
        <div
          className="card-resize"
          title="调整大小"
          onPointerDown={startResize}
          onPointerMove={moveResize}
          onPointerUp={endResize}
          onPointerCancel={endResize}
        />
        <div className="card-inner" ref={cardInnerRef}>
          <header className="card-head" onMouseDown={startDrag}>
            {page ? (
              <>
                <button
                  type="button"
                  className="usage-back-btn"
                  onMouseDown={(e) => e.stopPropagation()}
                  onClick={() => {
                    setPage(null);
                    requestAnimationFrame(() => inputRef.current?.focus());
                  }}
                >
                  <svg viewBox="0 0 16 16" width="13" height="13" fill="none" aria-hidden>
                    <path d="M10 3.5 5.5 8 10 12.5" stroke="currentColor" strokeWidth="1.7" strokeLinecap="round" strokeLinejoin="round" />
                  </svg>
                  <span>返回</span>
                </button>
                <span className="head-ctx main-title">{page === "settings" ? "设置" : "Usage"}</span>
              </>
            ) : (
              <>
            <div className="tools">
              <button onClick={newConversation} data-tip="新对话" data-tip-side="below" data-tip-align="start" aria-label="新对话">
                <svg viewBox="0 0 16 16" width="14" height="14"><path d="M8 3.5v9M3.5 8h9" stroke="currentColor" strokeWidth="1.6" strokeLinecap="round" /></svg>
              </button>
              <button className={state?.pinned ? "on" : ""} onClick={togglePin} data-tip={state?.pinned ? "取消钉住" : "钉住"} data-tip-side="below" aria-label="钉住" aria-pressed={!!state?.pinned}>
                <svg viewBox="0 0 16 16" width="14" height="14"><path d="M6 2.5h4l-.6 4 2.1 2H4.5l2.1-2zM8 8.5V14" fill="none" stroke="currentColor" strokeWidth="1.4" strokeLinejoin="round" strokeLinecap="round" /></svg>
              </button>
              <button type="button" onClick={() => openPage("settings")} data-tip="设置" data-tip-side="below" aria-label="设置">
                <svg viewBox="0 0 24 24" width="16" height="16" fill="none" stroke="currentColor" strokeWidth="2" strokeLinejoin="round" aria-hidden>
                  <path d="M10 2h4l.6 2.6 1.7.7 2.3-1.4 2.8 2.8-1.4 2.3.7 1.7 2.3.6v3.4l-2.3.6-.7 1.7 1.4 2.3-2.8 2.8-2.3-1.4-1.7.7L14 24h-4l-.6-2.6-1.7-.7-2.3 1.4-2.8-2.8L4 17l-.7-1.7-2.3-.6v-3.4l2.3-.6L4 9 2.6 6.7l2.8-2.8 2.3 1.4 1.7-.7Z" transform="translate(1.2 .3) scale(.9)" />
                  <circle cx="12" cy="12" r="3.3" />
                </svg>
              </button>
            </div>
            {isMain ? (
              <>
                {showCdpPill && (
                  <div className="tracker-head" onMouseDown={(e) => e.stopPropagation()}>
                    <button
                      type="button"
                      className="tracker-pill cdp-head-pill"
                      data-tip="打开浏览器"
                      data-tip-side="below"
                      aria-label="打开浏览器"
                      onClick={() => invoke("cdp_browser_open").catch(() => {})}
                    >
                      <span className="cdp-head-dot" />
                      chrome
                    </button>
                  </div>
                )}
                <ChecklistPill messages={mainView?.messages ?? EMPTY_MAIN_MSGS} checklists={checklists} onJumpTo={jumpToMessage} />
                <TrackerPill />
                <SchedulePill />
                <span className="head-ctx main-title">Fairy</span>
              </>
            ) : (
              <>
                {state?.screenThumb && (
                  <ScreenThumb src={state.screenThumb} on={attachScreen} onToggle={() => setAttachScreen((v) => !v)} small />
                )}
                {state?.screenUnavailable && !pastedImages.length && (
                  <span className="screen-unavailable" title="请手动粘贴截图">截图不可用</span>
                )}
                {label && <span className="head-ctx">{includeContext ? label : `${label}（未附带）`}</span>}
              </>
            )}
              </>
            )}
          </header>
          {page === "settings" ? <SettingsView /> : page === "usage" ? (
            <div className="scroll usage-scroll">
              <UsageView />
            </div>
          ) : null}
          <div style={{ display: page ? "none" : "contents" }}>
          {!isMain && notices.length > 0 && (
            <div className="notice-strip">
              <NoticeRow n={notices[0]} onOpen={openNotice} more={notices.length - 1} />
            </div>
          )}

          <DeliverablesContext.Provider value={{ wechatConnected, fillComposer, checklists }}>
          <div className="scroll-wrap">
          <div className="scroll" ref={scrollRef} onWheel={(event) => {
            if (event.deltaY < 0) {
              mainAtBottom.current = false;
              progScrollUntilRef.current = 0;
            }
          }} onScroll={(event) => {
            const el = event.currentTarget;
            const top = el.scrollTop;
            const prev = lastScrollTopRef.current;
            lastScrollTopRef.current = top;
            const dist = el.scrollHeight - el.clientHeight - top;
            if (isMain) {
              const more = mainHasOlder || mainShown < (mainView?.messages.length ?? 0);
              if (top < 120 && more && !olderAnchor.current) showOlder();
            }
            if (olderAnchor.current || performance.now() < progScrollUntilRef.current) {
              if (dist <= 24) setShowScrollBottom(false);
              return;
            }
            if (dist <= 24) {
              mainAtBottom.current = true;
              setShowScrollBottom(false);
            } else if (top < prev - 2) {
              mainAtBottom.current = false;
              setShowScrollBottom(true);
            } else if (top > prev + 2) {
              setShowScrollBottom(false);
            }
          }}>
            {state && !state.hasApiKey && <div className="notice">在左上角设置中登录 ChatGPT 或配置 API Key。</div>}
            {isMain && (
              <MainChat
                view={mainView}
                live={mainLive}
                activity={mainLiveActivity}
                wechatConnected={wechatConnected}
                onOpenConv={openConvStable}
                onReply={startReply}
                onJumpTo={jumpToMessage}
                highlightedId={highlightedId}
                shown={mainShown}
                hasOlder={mainHasOlder}
                onOlder={showOlder}
                animateEyes={windowVisible}
              />
            )}
            {!isMain && (
              <ShortTurns turns={turns} id={state?.convId ?? null} task={taskShown} stream={liveShown} wechatConnected={wechatConnected}
                screen={<>
                  {!!liveShown?.pasted?.length && <div className="screen-look">
                    {liveShown.pasted.map((src, i) => <img key={i} src={src} alt={`附图 ${i + 1}`} />)}
                    <span>附了 {liveShown.pasted.length} 张图片</span>
                  </div>}
                  {liveShown?.looked && liveShown.screenThumb && <div className="screen-look">
                    <img src={liveShown.screenThumb} alt="" />
                    <span>{attachScreen ? "附带了屏幕截图" : "看了一眼屏幕"}</span>
                  </div>}
                </>} />
            )}
          </div>
          {showScrollBottom && (
            <button
              type="button"
              className="scroll-bottom-btn"
              aria-label="回到底部"
              title="回到底部"
              onClick={() => {
                const el = scrollRef.current;
                if (!el) return;
                mainAtBottom.current = true;
                progScrollUntilRef.current = performance.now() + 600;
                setShowScrollBottom(false);
                el.scrollTo({ top: el.scrollHeight, behavior: "smooth" });
              }}
            >
              <svg viewBox="0 0 16 16" width="14" height="14" fill="none" aria-hidden>
                <path d="M8 3.5v8.5M4.5 8.8 8 12.3l3.5-3.5" stroke="currentColor" strokeWidth="1.7" strokeLinecap="round" strokeLinejoin="round" />
              </svg>
            </button>
          )}
          </div>
          </DeliverablesContext.Provider>

          <footer className="card-foot">
            {/* The flying copy lives in the footer, not in the card: adding a child to the
                card (a flex column) re-laid-out every message, ~13 ms. */}
            {isMain && replyFlying && replyTo && (
              <div className={`reply-flyer from-${replyTo.role}`} ref={replyFlyerRef} aria-hidden>
                <div className="reply-flyer-inner">
                  <svg className="reply-pill-ico" viewBox="0 0 16 16" width="11" height="11" aria-hidden>
                    <path d="M6.5 4.5 3 8l3.5 3.5M3.5 8h6a3.5 3.5 0 0 1 3.5 3.5V12" fill="none" stroke="currentColor" strokeWidth="1.5" strokeLinecap="round" strokeLinejoin="round" />
                  </svg>
                  <span className="reply-pill-who">{replyTo.role === "fairy" ? "Fairy" : "我"}</span>
                  <span className="reply-pill-text">{replyTo.text}</span>
                </div>
              </div>
            )}
            {isMain && replyTo && (
              <div className="reply-row">
                <div
                  className={`reply-pill from-${replyTo.role}`}
                  ref={replyPillRef}
                  style={{ opacity: replyFlying ? 0 : 1 }}
                >
                  <svg className="reply-pill-ico" viewBox="0 0 16 16" width="11" height="11" aria-hidden>
                    <path d="M6.5 4.5 3 8l3.5 3.5M3.5 8h6a3.5 3.5 0 0 1 3.5 3.5V12" fill="none" stroke="currentColor" strokeWidth="1.5" strokeLinecap="round" strokeLinejoin="round" />
                  </svg>
                  <span className="reply-pill-who">{replyTo.role === "fairy" ? "Fairy" : "我"}</span>
                  <span className="reply-pill-text">{replyTo.text}</span>
                  <button className="reply-pill-x" onClick={clearReply} data-tip="取消回复" aria-label="取消回复">
                    <svg viewBox="0 0 16 16" width="9" height="9">
                      <path d="M4.5 4.5l7 7M11.5 4.5l-7 7" stroke="currentColor" strokeWidth="1.7" strokeLinecap="round" />
                    </svg>
                  </button>
                </div>
              </div>
            )}
            {attachedFiles.length > 0 && (
              <div className="attach-row">
                {attachedFiles.map((f, idx) => (
                  <div className="attach-pill" key={`${f.path}-${idx}`} title={f.name}>
                    <FileIcon />
                    <span className="attach-pill-name">{f.name}</span>
                    <button
                      type="button"
                      className="attach-pill-x"
                      data-tip="移除"
                      aria-label={`移除 ${f.name}`}
                      onClick={() => attachments.remove("files", idx)}
                    >
                      <svg viewBox="0 0 16 16" width="9" height="9">
                        <path d="M4.5 4.5l7 7M11.5 4.5l-7 7" stroke="currentColor" strokeWidth="1.7" strokeLinecap="round" />
                      </svg>
                    </button>
                  </div>
                ))}
              </div>
            )}
            {composer}
            {mode === "card" && windowVisible && <ModelControls key={String(isMain)} short={!isMain} />}
          </footer>
          </div>
        </div>
        {draggingFiles && <div className="card-dropzone" role="status"><span>松开以添加文件</span></div>}
        {!collapsing && dock !== "docked" && (
          <div
            className={`dot ${agentBusy ? "thinking" : status} ${flying ? "arriving" : ""}`}
            title={metrics}
            style={{ right: 26 - DOT.size / 2, top: 26 - DOT.size / 2 }}
          />
        )}
      </div>
      {(flying || collapsing) && (
        <div className="flyer" ref={flyerRef} style={{ left: EYE.x + dx, top: EYE.y }}>
          <FairyEye size={EYE.size} state={status === "thinking" ? "thinking" : "idle"} still={!windowVisible} />
        </div>
      )}
    </div>
  );
}
