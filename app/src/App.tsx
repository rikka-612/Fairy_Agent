import { fitFigures } from "./plot/fit";
import { memo, useCallback, useEffect, useLayoutEffect, useMemo, useRef, useState, type ReactNode } from "react";
import { createPortal } from "react-dom";
import { Channel, invoke } from "@tauri-apps/api/core";
import { listen } from "@tauri-apps/api/event";
import { getCurrentWindow } from "@tauri-apps/api/window";
import "katex/dist/katex.min.css";
import { extractChecklists, parseChatMessage, renderChatMarkdown, type ChatFile } from "./markdown";
import { copyFromButton } from "./clipboard";
import { ChecklistCard, DeliverablesContext, DraftCard, FigureActions, useChecklistStates } from "./InteractiveCards";
import { FairyEye, type FairyGlitch, type FairyState } from "./FairyEye";
import { useComputerUseStatus } from "./CuOverlay";
import { ApiKeyForm } from "./Welcome";
import { SkillCard } from "./SkillCard";
import { ToolCard } from "./ToolCard";
import { WechatForm } from "./WechatForm";
import { QqForm } from "./QqForm";
import { ChatgptCard } from "./ChatgptCard";
import { BrowserBridgeCard, WorkflowCard } from "./WorkflowCard";
import { ScoutNotice, type ScoutSource } from "./ScoutNotice";
import { UsageView } from "./UsageView";
import { MicButton, useVoice } from "./Voice";
import { isActive, type MemoryOp, type Notice, type PresenceState, type Step, type Task } from "./tasks";
import "./App.css";

function onMarkdownClick(e: React.MouseEvent) {
  const target = e.target as Element;
  const copy = target.closest<HTMLButtonElement>(".code-copy-btn");
  if (copy) {
    const code = copy.parentElement?.querySelector(":scope > code");
    if (code) void copyFromButton(copy, code.textContent ?? "");
    return;
  }
  // Open links in the system browser and keep the panel on the conversation.
  const a = target.closest("a");
  if (!a) return;
  e.preventDefault();
  const href = a.getAttribute("href") ?? "";
  if (a.hasAttribute("data-blocked") || href === "#") return;
  invoke("open_link", { url: href }).catch(() => {});
}

type Mode = "compact" | "card";
type Snapshot = { app: string; windowTitle: string; selectedText: string; note: string | null; workspace: string; filePath?: string; url?: string };
type Turn = {
  question: string;
  answer: string;
  model: string;
  context: Snapshot | null;
  steps: Step[];
  screen?: boolean;
  memory?: MemoryOp[];
};
/** A past short conversation in the ← list. */
type ConversationSummary = { id: string; title: string; app: string; turnCount: number; isAgent: boolean; byFairy: boolean; updatedAt: number };
/** A snapshot of the message a main-chat message is replying to. */
type ReplyRef = { id: string; role: "user" | "fairy"; text: string };
/** In-chat consent prompt before running a Computer Use task. */
type ComputerConsent = { taskId: string; app: string; goal: string; decision?: "allowed" | "refused" | "expired" | string };
type ActionApprovalCard = {
  code: string;
  action: string;
  args: string;
  preview?: string;
  retry?: boolean;
  decision?: "allowed" | "refused";
};
/** The main conversation with Fairy (fairy.rs). */
type MainMsg = {
  id: string;
  role: "user" | "fairy";
  text: string;
  atMs: number;
  approvalTask: string | null;
  reminder: string | null;
  acked: boolean;
  form?: string;
  replyTo?: ReplyRef;
  reaction?: string;
  computerConsent?: ComputerConsent;
  taint?: string;
  scoutSources?: ScoutSource[];
  actionApproval?: ActionApprovalCard;
};
type ReplyOrigin = { left: number; top: number; width: number; height: number };
type TaskLine = { id: string; convId: string; title: string; state: string; step: string };
type MainView = { messages: MainMsg[]; tasks: TaskLine[]; pending: string[]; pendingActionApproval?: string | null; pendingWorkflowCheckpoint?: string | null };
const TRACKER_NOTICE = "tracker:notice";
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
type StreamEvent =
  | { kind: "reasoning"; text: string }
  | { kind: "delta"; text: string }
  | { kind: "look" }
  | { kind: "memory"; op: MemoryOp }
  | { kind: "delegate"; task: string; workspace: string; taskId: string }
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

/** The error text Rust sends when the user stopped the agent (shown as neutral, not red). */
const STOPPED = "agent 已停止";
type Status = "idle" | "thinking" | "done" | "error";

// What a pick puts in the box: the command itself (the backend tells the model what
// it means, fairy.rs `expand_slash`). /wechat and /watch still work when typed.
const slashCommands = [
  { name: "/usage", hint: "查看模型用量详情", input: "/usage" },
  { name: "/record", hint: "开始示范录制浏览器工作流", input: "/record" },
  { name: "/workflow", hint: "查看和运行已保存的工作流", input: "/workflow" },
  { name: "/schedule", hint: "定时任务 · 后面接一句话就是新加一个", input: "/schedule " },
  { name: "/key", hint: "更换 API Key · deep / fast / agent", input: "/key " },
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
// Opaque surfaces only (theme-zzz.css): always clear the native blur.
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

function Markdown({ text, msgId, streaming = false }: { text: string; msgId?: string; streaming?: boolean }) {
  const rendered = useMemo(() => renderChatMarkdown(text, streaming), [text, streaming]);
  const html = useMemo(() => ({ __html: rendered.html }), [rendered.html]);
  const root = useRef<HTMLDivElement>(null);
  const [mounted, setMounted] = useState<{ html: string; slots: HTMLElement[] } | null>(null);

  // Mount React controls inside markdown-it's block structure, including lists and quotes.
  useLayoutEffect(() => {
    fitFigures(root.current);
    const slots = root.current?.querySelectorAll<HTMLElement>("[data-deliverable]");
    if (slots?.length) setMounted({ html: rendered.html, slots: Array.from(slots) });
    else setMounted(null);
  }, [rendered.html]);

  return (
    <>
      <div className="md" ref={root} onClick={onMarkdownClick} dangerouslySetInnerHTML={html} />
      {mounted?.html === rendered.html && rendered.deliverables.map((card, i) => {
        const slot = mounted.slots[i];
        if (!slot) return null;
        if (card.kind === "checklist") {
          const checklistId = msgId && !streaming ? (card.index ? `${msgId}-checklist-${card.index}` : msgId) : undefined;
          return createPortal(<ChecklistCard data={card.data} msgId={checklistId} />, slot, i);
        }
        if (card.kind === "draft") return createPortal(<DraftCard data={card.data} streaming={streaming} />, slot, i);
        const svg = slot.parentElement?.querySelector<SVGSVGElement>(":scope > .chart-canvas > svg");
        return svg && !streaming ? createPortal(<FigureActions svg={svg} />, slot, i) : null;
      })}
    </>
  );
}

function FileIcon() {
  return (
    <svg className="attach-pill-ico" viewBox="0 0 16 16" width="12" height="12" aria-hidden>
      <path d="M4.5 2.5h4.7L12 5.3v8.2H4.5zM9 2.5v3h3" fill="none" stroke="currentColor" strokeWidth="1.35" strokeLinejoin="round" />
    </svg>
  );
}

function FileCapsule({ file, wechatConnected }: { file: ChatFile; wechatConnected: boolean }) {
  const [sending, setSending] = useState(false);
  const [sent, setSent] = useState(false);
  const [error, setError] = useState("");
  const open = async () => {
    setError("");
    try {
      await invoke("open_local_file", { path: file.path });
    } catch (reason) {
      setError(String(reason));
    }
  };
  const send = async () => {
    setSending(true);
    setSent(false);
    setError("");
    try {
      await invoke("wechat_send_file_cmd", { path: file.path });
      setSent(true);
    } catch (reason) {
      setError(String(reason));
    } finally {
      setSending(false);
    }
  };
  return (
    <div className="chat-file">
      <div className="chat-file-row">
        <button
          type="button"
          className="chat-file-name"
          data-tip={[file.name, file.size].filter(Boolean).join(" · ")}
          aria-label={`打开 ${file.name}`}
          onClick={open}
        >
          <FileIcon />
          <span className="attach-pill-name">{file.name}</span>
        </button>
        <div className="chat-file-actions">
          <button type="button" onClick={open} aria-label={`打开 ${file.name}`}>打开</button>
          {wechatConnected && (
            <button type="button" onClick={send} disabled={sending} aria-label={`发微信 · ${file.name}`}>
              {sending ? "发送中…" : "发微信"}
            </button>
          )}
          {wechatConnected && sent && <span role="status">已发送</span>}
        </div>
      </div>
      {error && <div className="chat-file-error" role="alert">{error}</div>}
    </div>
  );
}

function FileCapsules({ files, wechatConnected }: { files: ChatFile[]; wechatConnected: boolean }) {
  if (!files.length) return null;
  return (
    <div className="chat-files">
      {files.map((file) => <FileCapsule file={file} wechatConnected={wechatConnected} key={file.path} />)}
    </div>
  );
}

function TaskOutput({ text, msgId, wechatConnected }: { text: string; msgId: string; wechatConnected: boolean }) {
  const parsed = useMemo(() => parseChatMessage(text, true), [text]);
  return (
    <>
      {parsed.text && <Markdown text={parsed.text} msgId={msgId} />}
      <FileCapsules files={parsed.files} wechatConnected={wechatConnected} />
    </>
  );
}

/** Last path component with a trailing slash ("RikkaAgent/"), for a folder chip. */
const folderName = (p: string) => (p ? `${p.replace(/[\\/]+$/, "").split(/[\\/]/).pop()}/` : "");

/** Elapsed time since the agent took over, ticking while it runs. */
function AgentClock({ since, until, running }: { since: number; until?: number | null; running: boolean }) {
  const [now, setNow] = useState(Date.now());
  useEffect(() => {
    if (!running) return;
    const id = setInterval(() => setNow(Date.now()), 1000);
    return () => clearInterval(id);
  }, [running]);
  return <span className="agent-clock">{clock(Math.max(0, (until ?? now) - since))}</span>;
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
          <button key={i} className="memory-chip remember" onClick={() => invoke("open_profile")} title="查看记忆">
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

/** What the agent wants to do outside its workspace, with allow / refuse. */
function ApprovalBox({ task }: { task: Task }) {
  if (!task.approval) return null;
  const answer = (allow: boolean, rest = false) => invoke("answer_approval", { taskId: task.id, allow, rest });
  return (
    <div className="approval">
      <div className="approval-head">需要你确认</div>
      <div className="approval-action">{task.approval.action}</div>
      <div className="approval-reason">{task.approval.reason}</div>
      <div className="approval-buttons">
        <button onClick={() => answer(false)}>拒绝</button>
        <button onClick={() => answer(true, true)} title="允许本次及后续常规操作，高风险操作仍需单独确认">后续常规操作免确认</button>
        <button className="primary" onClick={() => answer(true)}>允许</button>
      </div>
    </div>
  );
}

/** The conversation's agent task as it runs (or how it ended, if it never became a turn). */
function TaskView({ task, wechatConnected }: { task: Task; wechatConnected: boolean }) {
  const running = isActive(task);
  return (
    <section className="turn live">
      <div className="bubble">{task.question}</div>
      <MemoryChips ops={task.memory} />
      <div className="agent-line">
        <span className="agent-tag">agent</span>
        <span title={task.workspace}>{folderName(task.workspace)}</span>
        <AgentClock since={task.startedMs} until={task.endedMs} running={running} />
      </div>
      <Steps steps={task.steps} running={running} />
      <ApprovalBox task={task} />
      {task.answer ? (
        running ? <Markdown text={task.answer} streaming /> : <TaskOutput text={task.answer} msgId={task.id} wechatConnected={wechatConnected} />
      ) : (
        running &&
        task.state !== "needsApproval" && (
          <div className="thinking-line">
            <span className="shimmer">{task.steps.length ? "执行中" : "agent 启动中"}</span>
          </div>
        )
      )}
      {task.state === "stopped" && <div className="stopped">已停止</div>}
      {task.state === "failed" && <div className="error">{task.error}</div>}
    </section>
  );
}

/** Where to get the app password a provider wants instead of the login password. */
function passwordHint(address: string): string {
  const d = address.split("@")[1]?.trim().toLowerCase() ?? "";
  if (["qq.com", "foxmail.com", "vip.qq.com"].includes(d)) return "QQ 邮箱：网页版 设置 → 账号 → 开启 IMAP/SMTP 服务，按提示生成授权码。";
  if (["163.com", "126.com", "yeah.net", "188.com"].includes(d)) return "网易邮箱：网页版 设置 → POP3/SMTP/IMAP → 开启 IMAP 服务，按提示获取授权码。";
  if (["gmail.com", "googlemail.com"].includes(d)) return "Gmail：Google 账号 → 安全性 → 开启两步验证后，在“应用专用密码”里生成一个。";
  if (["icloud.com", "me.com", "mac.com"].includes(d)) return "iCloud：Apple 账户 → 登录与安全 → App 专用密码，生成一个。";
  if (["outlook.com", "hotmail.com", "live.com", "msn.com"].includes(d)) return "微软个人邮箱可能已不支持用密码收信，可能接不上。";
  return "用邮箱的授权码或应用专用密码（在邮箱网页版的设置里，开启 IMAP 时生成）；没有的话填登录密码试试。";
}

/** Connect a mailbox: only the address and the app password. The password goes from
 *  here straight to the system keychain, never through Fairy or the model. */
function MailForm({ msgId, done }: { msgId: string; done: boolean }) {
  const [address, setAddress] = useState("");
  const [password, setPassword] = useState("");
  const [server, setServer] = useState("");
  const [needServer, setNeedServer] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const [busy, setBusy] = useState(false);
  const [ok, setOk] = useState(done);
  if (ok) return <div className="mail-form done">邮箱已接好</div>;
  const submit = async (e: React.FormEvent) => {
    e.preventDefault();
    if (busy) return;
    setBusy(true);
    setError(null);
    const r = await invoke<{ ok: boolean; error: string | null; needServer: boolean }>("mail_connect", {
      address,
      password,
      server: needServer ? server : null,
      msgId,
    }).catch((err) => ({ ok: false, error: String(err), needServer: false }));
    setBusy(false);
    if (r.ok) {
      setPassword("");
      setOk(true);
    } else {
      setError(r.error);
      if (r.needServer) setNeedServer(true);
    }
  };
  return (
    <form className="mail-form" onSubmit={submit}>
      <input type="email" placeholder="邮箱地址" value={address} onChange={(e) => setAddress(e.target.value)} autoComplete="off" spellCheck={false} />
      <input type="password" placeholder="授权码" value={password} onChange={(e) => setPassword(e.target.value)} autoComplete="off" />
      {needServer && <input placeholder="IMAP 服务器，如 imap.example.com" value={server} onChange={(e) => setServer(e.target.value)} spellCheck={false} />}
      {address.includes("@") && <div className="mail-hint">{passwordHint(address)}</div>}
      {error && <div className="mail-error">{error}</div>}
      <div className="main-approve">
        <button className="primary" type="submit" disabled={busy || !address.includes("@") || !password}>
          {busy ? "正在连接…" : "接入"}
        </button>
      </div>
      <div className="mail-hint">只读：不会发信、删信或标记已读。授权码存在系统钥匙串里。</div>
    </form>
  );
}

function McpSecretForm({ msgId, name }: { msgId: string; name: string }) {
  const [secret, setSecret] = useState("");
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const submit = async (event: React.FormEvent) => {
    event.preventDefault();
    if (busy || !secret.trim()) return;
    setBusy(true);
    setError(null);
    try {
      await invoke("mcp_save_secret", { msgId, secretName: name, secretValue: secret });
      setSecret("");
    } catch (err) {
      setError(String(err));
    } finally {
      setBusy(false);
    }
  };
  return (
    <form className="mail-form" onSubmit={submit}>
      <input
        type="password"
        aria-label={`MCP 凭据 ${name}`}
        placeholder={`钥匙串凭据 · ${name}`}
        value={secret}
        onChange={(event) => setSecret(event.target.value)}
        autoComplete="off"
        spellCheck={false}
      />
      <div className="main-approve">
        <button className="primary" type="submit" disabled={busy || !secret.trim()}>
          {busy ? "正在保存…" : "保存到钥匙串"}
        </button>
      </div>
      {error && <div className="mail-error">{error}</div>}
    </form>
  );
}

/** Collapse whitespace and trim a message down to a short single-line quote preview. */
function quoteSnippet(text: string): string {
  const flat = text.replace(/\s+/g, " ").trim();
  return flat.length > 90 ? `${flat.slice(0, 90)}…` : flat;
}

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

/** The copy icon button: shows a check (and 已复制) for a moment after copying. */
function CopyButton({ text }: { text: string }) {
  return (
    <button type="button" className="msg-copy-btn" onClick={(e) => void copyFromButton(e.currentTarget, text)} data-tip="复制" aria-label="复制">
      <svg className="msg-copy-icon" viewBox="0 0 16 16" width="13" height="13" aria-hidden>
        <rect x="5.5" y="5.5" width="7.5" height="7.5" rx="1.4" fill="none" stroke="currentColor" strokeWidth="1.4" />
        <path d="M10 3H4.4A1.4 1.4 0 0 0 3 4.4V10" fill="none" stroke="currentColor" strokeWidth="1.4" strokeLinecap="round" />
      </svg>
      <span className="msg-copy-check" aria-hidden>✓</span>
    </button>
  );
}

function MessageActions({ text, onReply }: { text: string; onReply: React.MouseEventHandler<HTMLButtonElement> }) {
  if (!text) return null;
  return (
    <div className="msg-actions">
      <CopyButton text={text} />
      <button type="button" className="msg-reply-btn" onClick={onReply} data-tip="回复" aria-label="回复">
        <svg viewBox="0 0 16 16" width="13" height="13" aria-hidden>
          <path d="M6.5 4.5 3 8l3.5 3.5M3.5 8h6a3.5 3.5 0 0 1 3.5 3.5V12" fill="none" stroke="currentColor" strokeWidth="1.5" strokeLinecap="round" strokeLinejoin="round" />
        </svg>
      </button>
    </div>
  );
}

/** How many main-chat messages show at first, and how many more each time the user
 *  scrolls up to the top. */
const MAIN_PAGE = 40;

/** One main-chat row, rendered again only when what it shows changes (`sig`). Typing
 *  in the composer or a streaming reply re-renders the chat many times a second, and
 *  redoing every row (Markdown, eyes, cards) each time made long chats lag. The row's
 *  handlers only call stable callbacks or `invoke`, so an older render's are still right. */
const ChatRow = memo(
  function ChatRow({ children }: { sig: string; children: () => ReactNode }) {
    return <>{children()}</>;
  },
  (a, b) => a.sig === b.sig,
);

/** The main conversation: only what the user and Fairy said, like a chat with a person.
 *  Fairy's tasks at work show as faint lines that open their short conversation. Only
 *  the latest `shown` messages render; scrolling to the top shows more (`onOlder`). */
const MainChat = memo(function MainChat({
  view,
  live,
  activity,
  wechatConnected,
  onOpenConv,
  onReply,
  onJumpTo,
  highlightedId,
  shown,
  hasOlder,
  onOlder,
}: {
  view: MainView | null;
  live: string | null;
  activity: string | null;
  wechatConnected: boolean;
  onOpenConv: (convId: string) => void;
  onReply: (ref: ReplyRef, el: HTMLElement | null) => void;
  onJumpTo: (msgId: string) => void;
  highlightedId: string | null;
  shown: number;
  hasOlder: boolean;
  onOlder: () => void;
}) {
  const messages = useMemo(() => (view?.messages ?? []).map((message) => {
    const { text, files } = parseChatMessage(message.text, message.role === "fairy");
    const fileNames = files.filter((file) => !text.includes(file.name)).map((file) => file.name);
    return { message, text, files, displayText: [text, ...fileNames].filter(Boolean).join("\n") };
  }), [view]);
  const messageTextById = useMemo(() => new Map(messages.map(({ message, displayText }) => [message.id, displayText])), [messages]);
  // Only the latest Fairy message's eye moves; older ones hold still (see FairyEye).
  const lastFairyId = useMemo(() => [...messages].reverse().find(({ message }) => message.role === "fairy")?.message.id, [messages]);
  // What every row may show besides its own message: approvals waiting, WeChat linked.
  const shared = JSON.stringify([view?.pending, view?.pendingActionApproval, view?.pendingWorkflowCheckpoint, wechatConnected]);
  const answer = (taskId: string, allow: boolean, rest = false) => invoke("answer_approval", { taskId, allow, rest });
  // Rows pop in once, when a message is new: not on every re-render, not when it
  // stops being the last row, and not when Fairy's streamed reply (which popped in
  // as the live row) is swapped for the saved message. (A `:last-child` animation
  // replayed on all of those and made bubbles flash whenever Fairy spoke.)
  const seenIds = useRef<Set<string> | null>(null);
  const latestId = useRef<string | undefined>(undefined);
  const enterIds = useRef(new Set<string>());
  // A saved reply arriving with or just after the end of the live row is the same
  // words, already on screen. Timed from when the live row went away (Fairy can take
  // seconds after its last streamed word before the reply is saved).
  const wasLive = useRef(false);
  const liveEndedAt = useRef(0);
  if (live !== null) wasLive.current = true;
  else if (wasLive.current) {
    wasLive.current = false;
    liveEndedAt.current = Date.now();
  }
  const justStreamed = live !== null || Date.now() - liveEndedAt.current < 3000;
  if (seenIds.current === null) {
    seenIds.current = new Set(messages.map(({ message }) => message.id));
  } else {
    const seen = seenIds.current;
    const after = latestId.current ? messages.findIndex(({ message }) => message.id === latestId.current) : -1;
    messages.forEach(({ message }, i) => {
      if (seen.has(message.id)) return;
      seen.add(message.id);
      // Older messages loaded by scrolling up are not new; a reply that was streaming
      // is already on screen.
      if (i > after && !(message.role === "fairy" && justStreamed)) enterIds.current.add(message.id);
    });
  }
  latestId.current = messages[messages.length - 1]?.message.id;
  const triggerReply = (m: MainMsg, copyText: string, e: React.MouseEvent<HTMLButtonElement>) => {
    const row = e.currentTarget.closest<HTMLElement>(".main-row");
    const bubble = row?.querySelector<HTMLElement>(m.role === "user" ? ".bubble" : ".main-say") ?? null;
    if (bubble) {
      bubble.animate([{ transform: "scale(1)" }, { transform: "scale(0.972)" }, { transform: "scale(1)" }], {
        duration: 240,
        easing: SPRING,
      });
    }
    onReply({ id: m.id, role: m.role, text: quoteSnippet(copyText) }, bubble);
  };
  return (
    <div className="main-chat">
      {messages.length === 0 && live === null && <div className="main-empty">跟 Fairy 说点什么吧。要动手的事交给它，它会派人去做、盯着进度，做完告诉你。</div>}
      {(hasOlder || messages.length > shown) && (
        <button type="button" className="main-older" onClick={onOlder}>更早的消息</button>
      )}
      {messages.slice(-shown).map(({ message: m, text, files, displayText }) => {
        const quote = m.replyTo ? quoteSnippet(messageTextById.get(m.replyTo.id) ?? m.replyTo.text.split("[附件：", 1)[0]) : "";
        const enter = enterIds.current.has(m.id) ? "enter" : "";
        const sig = `${shared}|${highlightedId === m.id}|${m.id === lastFairyId}|${enter}|${quote}|${JSON.stringify(m)}`;
        return <ChatRow key={m.id} sig={sig}>{() => {
        const actions = <MessageActions text={displayText} onReply={(e) => triggerReply(m, displayText, e)} />;
        return m.role === "user" ? (
          <div
            className={`main-row user ${enter} ${m.reaction ? "has-reaction" : ""} ${highlightedId === m.id ? "flash" : ""}`}
            data-msg-id={m.id}
            key={m.id}
          >
            {actions}
            <div className="main-user-col">
              {m.replyTo && (
                <button
                  className="main-quote"
                  onClick={() => onJumpTo(m.replyTo!.id)}
                  title="查看原消息"
                >
                  <span className={`main-quote-bar ${m.replyTo.role}`} />
                  <span className="main-quote-who">{m.replyTo.role === "fairy" ? "Fairy" : "我"}</span>
                  <span className="main-quote-text">{quote}</span>
                </button>
              )}
              <div className="main-bubble-wrap">
                <div className="bubble">
                  {text}
                  <FileCapsules files={files} wechatConnected={wechatConnected} />
                </div>
                {m.reaction && (
                  <span className="main-reaction" aria-label={`Fairy 回应了 ${m.reaction}`}>
                    {m.reaction}
                  </span>
                )}
              </div>
            </div>
          </div>
        ) : (
          <div className={`main-row fairy ${enter} ${highlightedId === m.id ? "flash" : ""}`} data-msg-id={m.id} key={m.id}>
            <div className="main-eye">
              {(() => {
                const waiting =
                  (m.computerConsent && !m.computerConsent.decision && view?.pending.includes(m.computerConsent.taskId)) ||
                  (m.approvalTask && view?.pending.includes(m.approvalTask));
                return <FairyEye size={MAIN_EYE} state={waiting ? "alert" : "idle"} still={!waiting && m.id !== lastFairyId} />;
              })()}
            </div>
            <div className="main-say">
              {text && (m.taint === TRACKER_NOTICE
                ? <p className="tracker-notice-text">{text}</p>
                : m.scoutSources || m.taint === "web:scout-reply"
                ? <ScoutNotice
                    text={text}
                    sources={m.scoutSources}
                    onOpen={(url) => { invoke("open_link", { url }).catch(() => {}); }}
                  />
                : <Markdown text={text} msgId={m.id} />)}
              <FileCapsules files={files} wechatConnected={wechatConnected} />
              {(m.form === "mail" || m.form === "mail_done") && <MailForm msgId={m.id} done={m.form === "mail_done"} />}
              {m.form === "wechat" && <WechatForm />}
              {m.form === "qq" && <QqForm />}
              {m.form === "chatgpt" && <ChatgptCard />}
              {m.form === "browser-bridge" && <BrowserBridgeCard />}
              {m.form?.startsWith("workflow:") && <WorkflowCard id={m.form.slice("workflow:".length)} />}
              {m.form?.startsWith("mcp-secret:") && <McpSecretForm msgId={m.id} name={m.form.slice("mcp-secret:".length)} />}
              {m.form === "mcp-secret-done" && <div className="mail-form done">MCP 凭据已保存</div>}
              {(m.form === "apikey" || m.form === "apikey_done" || m.form?.startsWith("apikey:")) && (
                <ApiKeyForm msgId={m.id} form={m.form} />
              )}
              {m.form?.startsWith("skill") && <SkillCard msgId={m.id} form={m.form} />}
              {m.form?.startsWith("tool") && <ToolCard msgId={m.id} form={m.form} />}
              {m.reminder && !m.acked && (
                <div className="main-approve">
                  <button onClick={() => invoke("reminder_answer", { msgId: m.id, minutes: 10 })}>10 分钟后再说</button>
                  <button className="primary" onClick={() => invoke("reminder_answer", { msgId: m.id, minutes: 0 })}>知道了</button>
                </div>
              )}
              {m.computerConsent && (
                <div className={`cu-consent ${m.computerConsent.decision ?? "pending"}`}>
                  <div className="cu-consent-head">
                    <svg className="cu-consent-ico" viewBox="0 0 16 16" width="13" height="13" aria-hidden>
                      <rect x="2" y="2.8" width="12" height="8.4" rx="1.8" fill="none" stroke="currentColor" strokeWidth="1.4" />
                      <path d="M5.5 13.5h5M8 11.2v2.3" fill="none" stroke="currentColor" strokeWidth="1.4" strokeLinecap="round" />
                    </svg>
                    <span className="cu-consent-title">Computer Use</span>
                    <span className="cu-consent-app">{m.computerConsent.app}</span>
                    {m.computerConsent.decision ? (
                      <span className={`cu-consent-state ${m.computerConsent.decision}`}>
                        {m.computerConsent.decision === "allowed" ? "已允许" : m.computerConsent.decision === "expired" ? "已过期" : "已拒绝"}
                      </span>
                    ) : (
                      !view?.pending.includes(m.computerConsent.taskId) && <span className="cu-consent-state refused">已失效</span>
                    )}
                  </div>
                  <div className="cu-consent-goal">{m.computerConsent.goal}</div>
                  {!m.computerConsent.decision && view?.pending.includes(m.computerConsent.taskId) && (
                    <div className="main-approve">
                      <button onClick={() => answer(m.computerConsent!.taskId, false)}>拒绝</button>
                      <button className="primary" onClick={() => answer(m.computerConsent!.taskId, true)}>允许 Computer Use</button>
                    </div>
                  )}
                </div>
              )}
              {!m.computerConsent && m.approvalTask && view?.pending.includes(m.approvalTask) && (
                <div className="main-approve">
                  <button onClick={() => answer(m.approvalTask!, false)}>不行</button>
                  <button onClick={() => answer(m.approvalTask!, true, true)} title="允许本次及后续常规操作，高风险操作仍需单独确认">后续常规操作免确认</button>
                  <button className="primary" onClick={() => answer(m.approvalTask!, true)}>可以</button>
                </div>
              )}
              {m.actionApproval?.preview && <pre className="action-preview">{m.actionApproval.preview}</pre>}
              {m.actionApproval && (() => {
                const card = m.actionApproval;
                const workflow = card.action === "workflow_checkpoint";
                const pending = workflow ? view?.pendingWorkflowCheckpoint : view?.pendingActionApproval;
                const answerAction = (allow: boolean) => invoke(
                  workflow ? "workflow_answer_checkpoint" : "action_approval_answer",
                  { msgId: m.id, code: card.code, allow },
                );
                return !card.decision && pending === card.code ? (
                  <div className="main-approve">
                    <button onClick={() => void answerAction(false)}>取消</button>
                    <button className="primary" onClick={() => void answerAction(true)}>{workflow ? "允许继续" : card.retry ? "重试" : "确认执行"}</button>
                  </div>
                ) : (
                  <div className={`cu-consent-state ${card.decision === "allowed" ? "allowed" : "refused"}`} style={{ marginTop: 6, display: "inline-block" }}>
                    {card.decision === "allowed" ? "已确认" : card.decision === "refused" ? "已取消" : "已失效"}
                  </div>
                )
              })()}
            </div>
            {actions}
          </div>
        );
        }}</ChatRow>;
      })}
      {live !== null && (
        <div className="main-row fairy enter">
          <div className="main-eye">
            <FairyEye size={MAIN_EYE} state="thinking" />
          </div>
          <div className="main-say">
            {activity && <span className="live-activity-pill" role="status"><i />{activity}</span>}
            {live ? <Markdown text={live} streaming /> : !activity && <span className="main-typing"><i /><i /><i /></span>}
          </div>
        </div>
      )}
      {(view?.tasks ?? []).map((t) => (
        <button className="main-task" key={t.id} onClick={() => onOpenConv(t.convId)} title="打开对话">
          <span className={`notice-mark ${t.state === "needsApproval" ? "wait" : ""}`} />
          <span className="main-task-text">
            {t.title}
            {t.step ? ` · ${t.step}` : ""}
          </span>
        </button>
      ))}
    </div>
  );
});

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

/** Show minimal vertical scrollbars only while scrolling or when the pointer is near the right edge. */
function useAutoScrollbars() {
  useEffect(() => {
    const NEAR_PX = 28;
    const HIDE_MS = 900;
    const timers = new WeakMap<HTMLElement, number>();
    const nearEls = new Set<HTMLElement>();

    const isVertScrollable = (el: HTMLElement): boolean => {
      if (el.scrollHeight <= el.clientHeight + 1) return false;
      const oy = getComputedStyle(el).overflowY;
      return oy === "auto" || oy === "scroll";
    };

    const flash = (el: HTMLElement) => {
      el.dataset.sbActive = "1";
      const prev = timers.get(el);
      if (prev !== undefined) window.clearTimeout(prev);
      timers.set(
        el,
        window.setTimeout(() => {
          delete el.dataset.sbActive;
          timers.delete(el);
        }, HIDE_MS),
      );
    };

    const onScroll = (e: Event) => {
      const target = e.target;
      if (target instanceof HTMLElement && target.scrollHeight > target.clientHeight + 1) {
        flash(target);
      }
    };

    const onWheel = (e: WheelEvent) => {
      let cur = e.target instanceof HTMLElement ? e.target : null;
      while (cur && cur !== document.documentElement) {
        if (isVertScrollable(cur)) {
          flash(cur);
          break;
        }
        cur = cur.parentElement;
      }
    };

    const clearNear = () => {
      for (const el of nearEls) delete el.dataset.sbNear;
      nearEls.clear();
    };

    const updateNear = (clientX: number, clientY: number, target: EventTarget | null) => {
      const next = new Set<HTMLElement>();
      let cur = target instanceof HTMLElement ? target : null;
      while (cur && cur !== document.documentElement) {
        if (isVertScrollable(cur)) {
          const rect = cur.getBoundingClientRect();
          const distRight = rect.right - clientX;
          if (distRight >= -4 && distRight <= NEAR_PX && clientY >= rect.top && clientY <= rect.bottom) {
            next.add(cur);
          }
        }
        cur = cur.parentElement;
      }
      for (const el of nearEls) {
        if (!next.has(el)) {
          delete el.dataset.sbNear;
          nearEls.delete(el);
        }
      }
      for (const el of next) {
        if (!nearEls.has(el)) {
          el.dataset.sbNear = "1";
          nearEls.add(el);
        }
      }
    };

    const onPointerMove = (e: PointerEvent) => {
      // Keep the scrollbar visible while dragging its thumb even if the pointer drifts slightly.
      if (e.buttons & 1 && nearEls.size > 0) return;
      updateNear(e.clientX, e.clientY, e.target);
    };

    const onPointerUp = (e: PointerEvent) => {
      updateNear(e.clientX, e.clientY, e.target);
    };

    document.addEventListener("scroll", onScroll, { capture: true, passive: true });
    document.addEventListener("wheel", onWheel, { passive: true });
    document.addEventListener("pointermove", onPointerMove, { passive: true });
    document.addEventListener("pointerup", onPointerUp, { passive: true });
    document.documentElement.addEventListener("mouseleave", clearNear);
    window.addEventListener("blur", clearNear);
    return () => {
      document.removeEventListener("scroll", onScroll, true);
      document.removeEventListener("wheel", onWheel);
      document.removeEventListener("pointermove", onPointerMove);
      document.removeEventListener("pointerup", onPointerUp);
      document.documentElement.removeEventListener("mouseleave", clearNear);
      window.removeEventListener("blur", clearNear);
      clearNear();
    };
  }, []);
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
const MAIN_EYE = 34;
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
  useAutoScrollbars();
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
  const [wechatConnected, setWechatConnected] = useState(false);
  const checklists = useChecklistStates();
  const [draggingFiles, setDraggingFiles] = useState(false);
  const [inputFocused, setInputFocused] = useState(false);
  const [slashDismissed, setSlashDismissed] = useState<string | null>(null);
  const [slashIndex, setSlashIndex] = useState(0);
  const [showUsage, setShowUsage] = useState(false);
  const [showScrollBottom, setShowScrollBottom] = useState(false);
  const usageReturnScrollRef = useRef<{ atBottom: boolean; top: number } | null>(null);
  useEffect(() => {
    let active = true;
    let updated = false;
    const subscription = listen<boolean>("wechat:connection", ({ payload }) => {
      updated = true;
      if (active) setWechatConnected(payload);
    });
    subscription.then(() => invoke<{ connected: boolean }>("wechat_status")).then(({ connected }) => {
      if (active && !updated) setWechatConnected(connected);
    }).catch(() => {});
    return () => {
      active = false;
      subscription.then((unlisten) => unlisten()).catch(() => {});
    };
  }, []);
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
  // A guess at what the user will say next, shown grey in the input (Tab takes it).
  const [suggestion, setSuggestion] = useState("");
  const suggestSeq = useRef(0);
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
  const [pastedImages, setPastedImages] = useState<string[]>([]);
  const [attachedFiles, setAttachedFiles] = useState<{ name: string; path: string; size: number }[]>([]);
  const fileInputRef = useRef<HTMLInputElement>(null);
  const chipRef = useRef<HTMLButtonElement>(null);
  const noteChipRef = useRef<HTMLDivElement>(null);
  const eyeSlotRef = useRef<HTMLDivElement>(null);
  const pillSlotRef = useRef<HTMLDivElement>(null);

  const inputRef = useRef<HTMLTextAreaElement>(null);
  // Hold Space to talk (local Whisper, voice.rs). Whether the input holds dictated text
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
  const mainScrollEntry = useRef<HTMLDivElement | null>(null);
  const mainAtBottom = useRef(true);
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
  const refresh = useCallback(async (prepareMain = false) => {
    const s = await invoke<PanelState>("panel_state");
    if (prepareMain && s.view === "main") await refreshMain();
    takeState(s, !prepareMain);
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
      setNotices(payload.notices.filter((n) => n.convId !== convIdRef.current)),
    );
    const unRestore = listen("panel:restore", () => {
      // Back from the eye: what the task did meanwhile (and it now counts as seen).
      invoke<PanelState>("panel_state").then(takeState);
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
      setDraggingFiles(false);
      blur([], 150);
      setTimeout(() => invoke("finish_hide"), 170);
    });
    const un = listen("panel:open", async () => {
      // Fetch first, then reset everything in one batch: clearing `leaving` before the
      // await would paint the previous session's content for a frame (a visible flash)
      // until the remount below starts the entrance animation from transparent.
      await refresh(true);
      foldAnims.current.forEach((a) => a.cancel());
      foldAnims.current = [];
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
      unRestore.then((f) => f());
      unScreen.then((f) => f());
      unTask.then((f) => f());
      unConv.then((f) => f());
      unPresence.then((f) => f());
      unMain.then((f) => f());
      unExpired.then((f) => f());
      unDebug.then((f) => f());
      stopChatTrace();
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
      setPastedImages([]);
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

  const pasteH = pastedImages.length > 0 ? 52 : 0;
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
  }, [input, mode, openSeq]);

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
    if (mode === "card" && state?.view === "main" && el) {
      const entering = mainScrollEntry.current !== el;
      mainScrollEntry.current = el;
      if (entering) {
        // Back in the main chat: start again from the latest page.
        mainLimit.current = 120;
        setMainShown(MAIN_PAGE);
      }
      if (entering || mainAtBottom.current) {
        el.scrollTo({ top: el.scrollHeight, behavior: "instant" });
        mainAtBottom.current = true;
      }
    } else {
      mainScrollEntry.current = null;
      el?.scrollTo({ top: el.scrollHeight, behavior: "smooth" });
    }
  }, [mode, openSeq, state?.turns.length, state?.view, mainView, mainLive, mainLiveActivity, live?.answer, live?.question, agentTask?.steps.length, agentTask?.answer, agentTask?.state]);

  /** Compact → card with the full transition: pill grows into the card, the eye
   *  flies to the corner dot, content rises in. Used by Enter and by ↑ (resume). */
  const canAskSelection = includeContext && !!state?.snapshot.selectedText;
  /** The conversation's agent task is still at work (it runs on when the panel goes). */
  const agentBusy = isActive(agentTask);
  /** The card shows the main conversation with Fairy. */
  const isMain = mode === "card" && state?.view === "main";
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
  const openUsage = useCallback(() => {
    const el = scrollRef.current;
    if (el) {
      const dist = el.scrollHeight - el.clientHeight - el.scrollTop;
      usageReturnScrollRef.current = { atBottom: dist <= 24, top: el.scrollTop };
    } else {
      usageReturnScrollRef.current = { atBottom: true, top: 0 };
    }
    dictatedRef.current = false;
    setInput("");
    setSlashDismissed(null);
    setSlashIndex(0);
    setShowScrollBottom(false);
    setShowUsage(true);
    if (mode === "compact") expandToCard();
  }, [mode]);

  useLayoutEffect(() => {
    if (showUsage) return;
    const saved = usageReturnScrollRef.current;
    if (!saved) return;
    usageReturnScrollRef.current = null;
    const el = scrollRef.current;
    if (!el) return;
    el.style.scrollBehavior = "auto";
    el.scrollTop = saved.atBottom ? el.scrollHeight : saved.top;
    el.style.scrollBehavior = "";
    const dist = el.scrollHeight - el.clientHeight - el.scrollTop;
    if (isMain) mainAtBottom.current = dist <= 24;
    setShowScrollBottom(dist > 140);
  }, [showUsage, isMain]);

  useEffect(() => {
    if (!showUsage) return;
    const onKey = (e: KeyboardEvent) => {
      if (e.key === "Escape") {
        e.preventDefault();
        e.stopPropagation();
        setShowUsage(false);
        requestAnimationFrame(() => inputRef.current?.focus());
      }
    };
    window.addEventListener("keydown", onKey, true);
    return () => window.removeEventListener("keydown", onKey, true);
  }, [showUsage]);

  const fillSlashCommand = (command: (typeof slashCommands)[number]) => {
    if (command.name === "/usage") {
      openUsage();
      return;
    }
    fillComposer(command.input);
  };
  const busy = status === "thinking" || agentBusy;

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

  const compressPastedImage = (blob: Blob): Promise<string | null> =>
    new Promise((resolve) => {
      const url = URL.createObjectURL(blob);
      const img = new Image();
      img.onload = () => {
        URL.revokeObjectURL(url);
        const MAX_EDGE = 1568;
        const scale = Math.min(1, MAX_EDGE / Math.max(img.naturalWidth || 1, img.naturalHeight || 1));
        const w = Math.max(1, Math.round(img.naturalWidth * scale));
        const h = Math.max(1, Math.round(img.naturalHeight * scale));
        const canvas = document.createElement("canvas");
        canvas.width = w;
        canvas.height = h;
        const ctx = canvas.getContext("2d");
        if (!ctx) return resolve(null);
        ctx.fillStyle = "#ffffff";
        ctx.fillRect(0, 0, w, h);
        ctx.drawImage(img, 0, 0, w, h);
        resolve(canvas.toDataURL("image/jpeg", 0.85));
      };
      img.onerror = () => {
        URL.revokeObjectURL(url);
        resolve(null);
      };
      img.src = url;
    });

  const readFileBase64 = (file: Blob): Promise<string> =>
    new Promise((resolve, reject) => {
      const reader = new FileReader();
      reader.onload = () => {
        const res = typeof reader.result === "string" ? reader.result : "";
        const idx = res.indexOf(",");
        resolve(idx >= 0 ? res.slice(idx + 1) : res);
      };
      reader.onerror = () => reject(reader.error ?? new Error("读取文件失败"));
      reader.readAsDataURL(file);
    });

  const addFileObjects = async (files: File[]) => {
    const imgFiles: File[] = [];
    const docFiles: File[] = [];
    for (const f of files) {
      if (f.type.startsWith("image/")) imgFiles.push(f);
      else docFiles.push(f);
    }
    if (imgFiles.length > 0) {
      const urls = await Promise.all(imgFiles.slice(0, 4).map(compressPastedImage));
      const valid = urls.filter((u): u is string => !!u);
      if (valid.length > 0) {
        setPastedImages((prev) => [...prev, ...valid].slice(0, 4));
      }
    }
    for (const f of docFiles.slice(0, 5)) {
      if (f.size > 25 * 1024 * 1024) continue;
      try {
        const dataBase64 = await readFileBase64(f);
        const saved = await invoke<{ name: string; path: string; size: number }>("save_chat_attachment", {
          name: f.name || "attachment",
          dataBase64,
        });
        setAttachedFiles((prev) => {
          if (prev.some((x) => x.path === saved.path)) return prev;
          return [...prev, saved].slice(0, 5);
        });
      } catch (err) {
        invoke("frontend_log", { msg: `save_chat_attachment failed: ${err}` });
      }
    }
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
        setAttachedFiles((prev) => {
          const next = [...prev];
          for (const path of payload.paths) {
            if (next.length >= 5) break;
            if (!path || next.some((file) => file.path === path)) continue;
            const name = path.split(/[/\\]/).pop() || path;
            next.push({ name, path, size: 0 });
          }
          return next;
        });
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
    void addFileObjects(files);
  };

  const send = async (deep: boolean) => {
    if (input.trim().toLowerCase() === "/usage") {
      openUsage();
      return;
    }
    // With selected text, pasted images, or attached files, an empty input is still valid.
    const imgs = pastedImages;
    const files = attachedFiles;
    const question =
      input.trim() ||
      (files.length > 0
        ? (files.length > 1 ? "请看看我发的这些文件" : "请看看我发的这个文件")
        : imgs.length > 0
          ? (imgs.length > 1 ? "看看这些图" : "看看这张图")
          : canAskSelection ? DEFAULT_SELECTION_QUESTION : "");
    if (!question || busy) return;
    const dictated = dictatedRef.current && !!input.trim();
    dictatedRef.current = false;
    setInput("");
    setPastedImages([]);
    setAttachedFiles([]);
    setMetrics("");
    setStatus("thinking");
    const pinnedScreen = (attachScreen && !!state?.screenThumb) || imgs.length > 0;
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
        pendingTaskRef.current = ev.taskId;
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
      await invoke("ask", { question, deep, includeContext, attachScreen, voice: dictated, images: imgs, files, onEvent: channel });
    } catch (e) {
      failed = true;
      setLive((l) => (l ? { ...l, error: String(e) } : l));
    }
    clearTimeout(frame);
    flush();
    setStatus(failed ? "error" : "done");
    takeState(await invoke<PanelState>("panel_state"));
    pendingTaskRef.current = null;
    setLive((l) => (l?.error ? l : null)); // a failed turn is not in history; keep it visible
  };

  /** ↓ in the launcher (or a Fairy notice): the main conversation with Fairy. */
  const openMain = async () => {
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
    el.scrollTop = el.scrollHeight - anchor.gap;
    el.style.scrollBehavior = "";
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
    if (input.trim().toLowerCase() === "/usage") {
      openUsage();
      return;
    }
    // A bare /schedule shows the list; with words after it, it goes to Fairy to add.
    if (input.trim().toLowerCase() === "/schedule" && pastedImages.length === 0 && attachedFiles.length === 0) {
      setInput("");
      window.dispatchEvent(new Event(SCHEDULE_OPEN));
      return;
    }
    const imgs = pastedImages;
    const files = attachedFiles;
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
    setPastedImages([]);
    setAttachedFiles([]);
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
        const cleaned = reply.trim();
        // Suppress the internal `[静默]` marker while streaming (e.g. when Fairy only reacts with an emoji).
        const silentPrefix =
          cleaned === "[" ||
          cleaned === "[静" ||
          cleaned === "[静默" ||
          cleaned === "[静默]" ||
          cleaned === "【" ||
          cleaned === "【静" ||
          cleaned === "【静默" ||
          cleaned === "【静默】";
        setMainLive(silentPrefix ? "" : cleaned);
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
      // A running agent keeps working: Esc parks the card at the screen edge (docks);
      // a streaming quick answer just stops.
      if (!isMain && status === "thinking" && live?.workspace === undefined && !agentBusy) invoke("stop");
      else invoke("hide_panel");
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
    if (status === "thinking" && !agentBusy) invoke("stop");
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
  const taskShown = agentTask && !agentTask.settled && (isActive(agentTask) || !live) ? agentTask : null;
  const liveShown = live && !isActive(agentTask) ? live : null;
  // Guess the next line whenever the conversation on screen settles on a new state.
  const settled = mode === "card" && status !== "thinking" && mainLive === null && !agentBusy && !collapsing;
  const suggestionMessage = mainView?.messages.filter((message) => message.taint !== TRACKER_NOTICE).slice(-1)[0]?.id;
  useEffect(() => {
    const id = ++suggestSeq.current;
    setSuggestion("");
    if (!settled) return;
    const t = window.setTimeout(async () => {
      const next = await invoke<string>("suggest_next").catch(() => "");
      if (id === suggestSeq.current) setSuggestion(next);
    }, 250);
    return () => clearTimeout(t);
  }, [settled, state?.convId, state?.view, state?.turns.length, suggestionMessage]);
  const ghost = settled && !(isMain && input.startsWith("/")) && suggestion && suggestion !== input && suggestion.startsWith(input) ? suggestion : "";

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
    <div className={`composer in-${mode} ${pastedImages.length > 0 ? "has-paste" : ""}`}>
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
      {pastedImages.length > 0 && (
        <div className="paste-strip">
          {pastedImages.map((src, idx) => (
            <div className="paste-thumb" key={idx}>
              <img src={src} alt="" />
              <button
                type="button"
                className="paste-del"
                aria-label="移除图片"
                onClick={() => setPastedImages((prev) => prev.filter((_, i) => i !== idx))}
              >
                ×
              </button>
            </div>
          ))}
        </div>
      )}
      <div className="composer-row">
        <div className="input-wrap">
          {ghost && (
            <div className="ghost" aria-hidden>
              <span className="ghost-typed">{input}</span>
              {ghost.slice(input.length)}
            </div>
          )}
          <textarea
            ref={inputRef}
            rows={1}
            value={input}
            placeholder={
              voice.phase === "recording"
                ? "正在听… 松开空格结束（Esc 取消）"
                : voice.phase === "transcribing"
                  ? "正在转成文字…"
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
            if (list.length > 0) void addFileObjects(list);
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
          <button className={`send ${input.trim() || pastedImages.length > 0 || attachedFiles.length > 0 ? "ready" : ""}`} onClick={sendMain} aria-label="发送" disabled={mainLive !== null}>
            <svg viewBox="0 0 16 16" width="14" height="14">
              <path d="M8 13V3M3.5 7.5 8 3l4.5 4.5" fill="none" stroke="currentColor" strokeWidth="1.8" strokeLinecap="round" strokeLinejoin="round" />
            </svg>
          </button>
        ) : busy ? (
          <button
            className="send stop"
            onClick={() => (agentBusy && agentTask ? invoke("stop_task", { taskId: agentTask.id }) : invoke("stop"))}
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
        style={{ position: "absolute", top: 0, left: dx, width: 460 }}
      >
        <div className="eye-slot" ref={eyeSlotRef} style={{ left: EYE.x, top: EYE.y, }} onMouseDown={startDrag} title="拖动">
          <FairyEye key={eyeSeq} size={EYE.size} state={launcherState} glitch={launcherGlitch} />
        </div>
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
                        {h.byFairy ? <span className="history-badge fairy">Fairy</span> : h.isAgent && <span className="history-badge">agent</span>}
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
            {showUsage ? (
              <>
                <button
                  type="button"
                  className="usage-back-btn"
                  onMouseDown={(e) => e.stopPropagation()}
                  onClick={() => {
                    setShowUsage(false);
                    requestAnimationFrame(() => inputRef.current?.focus());
                  }}
                >
                  <svg viewBox="0 0 16 16" width="13" height="13" fill="none" aria-hidden>
                    <path d="M10 3.5 5.5 8 10 12.5" stroke="currentColor" strokeWidth="1.7" strokeLinecap="round" strokeLinejoin="round" />
                  </svg>
                  <span>返回</span>
                </button>
                <span className="head-ctx main-title">Usage</span>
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
                {label && <span className="head-ctx">{includeContext ? label : `${label}（未附带）`}</span>}
              </>
            )}
              </>
            )}
          </header>
          {showUsage ? (
            <div className="scroll usage-scroll">
              <UsageView />
            </div>
          ) : (
          <>
          {!isMain && notices.length > 0 && (
            <div className="notice-strip">
              <NoticeRow n={notices[0]} onOpen={openNotice} more={notices.length - 1} />
            </div>
          )}

          <DeliverablesContext.Provider value={{ wechatConnected, fillComposer, checklists }}>
          <div className="scroll-wrap">
          <div className="scroll" ref={scrollRef} onScroll={(event) => {
            const el = event.currentTarget;
            const dist = el.scrollHeight - el.clientHeight - el.scrollTop;
            if (isMain) {
              mainAtBottom.current = dist <= 24;
              const more = mainHasOlder || mainShown < (mainView?.messages.length ?? 0);
              if (el.scrollTop < 120 && more && !olderAnchor.current) showOlder();
            }
            setShowScrollBottom(dist > 140);
          }}>
            {state && !state.hasApiKey && <div className="notice">还没有 API Key：在 config.json 里填 api_key 后重启。</div>}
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
              />
            )}
            {!isMain && turns.map((t, i) => (
              <section className="turn" key={`${state?.convId}-${i}`}>
                <div className="bubble">{t.question}</div>
                {t.screen && <div className="screen-note">附了屏幕截图</div>}
                <MemoryChips ops={t.memory} />
                {t.steps.length > 0 && (
                  <details className="steps-done">
                    <summary>agent 执行了 {t.steps.filter((x) => x.kind === "tool").length} 步</summary>
                    <Steps steps={t.steps} running={false} />
                  </details>
                )}
                <TaskOutput text={t.answer} msgId={`${state?.convId}-turn-${i}`} wechatConnected={wechatConnected} />
                {t.answer && (
                  <div className="turn-foot msg-actions">
                    <CopyButton text={t.answer} />
                  </div>
                )}
              </section>
            ))}
            {!isMain && taskShown && <TaskView key={taskShown.id} task={taskShown} wechatConnected={wechatConnected} />}
            {!isMain && liveShown && (
              <section className="turn live">
                <div className="bubble">{liveShown.question}</div>
                {liveShown.looked && state?.screenThumb && (
                  <div className="screen-look">
                    <img src={state.screenThumb} alt="" />
                    <span>{attachScreen ? "附带了屏幕截图" : "看了一眼屏幕"}</span>
                  </div>
                )}
                <MemoryChips ops={liveShown.memory} />
                {liveShown.workspace !== undefined && (
                  <div className="agent-line">
                    <span className="agent-tag">agent</span>
                    <span title={liveShown.workspace}>{folderName(liveShown.workspace)}</span>
                    {liveShown.agentSince !== undefined && <AgentClock since={liveShown.agentSince} running={status === "thinking"} />}
                  </div>
                )}
                <Steps steps={liveShown.steps} running={!liveShown.answer && !liveShown.error} />
                {liveShown.answer ? (
                  <Markdown text={liveShown.answer} streaming={status === "thinking"} />
                ) : (
                  !liveShown.error && (
                    <div className="thinking-line">
                      <span className="shimmer">
                        {liveShown.workspace !== undefined
                          ? liveShown.steps.length
                            ? "执行中"
                            : "agent 启动中"
                          : liveShown.reasoning
                            ? `思考中 · ${liveShown.reasoning.length} 字`
                            : "思考中"}
                      </span>
                    </div>
                  )
                )}
                {liveShown.error && <div className={liveShown.error === STOPPED ? "stopped" : "error"}>{liveShown.error === STOPPED ? "已停止" : liveShown.error}</div>}
              </section>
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
                el.scrollTo({ top: el.scrollHeight, behavior: "smooth" });
                mainAtBottom.current = true;
                setShowScrollBottom(false);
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
                      onClick={() => setAttachedFiles((prev) => prev.filter((_, i) => i !== idx))}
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
          </footer>
          </>
          )}
        </div>
        {draggingFiles && <div className="card-dropzone" role="status"><span>松开以添加文件</span></div>}
        {!collapsing && dock !== "docked" && (
          <div
            className={`dot ${agentBusy ? "thinking" : status} ${flying ? "arriving" : ""}`}
            style={{ right: 26 - DOT.size / 2, top: 26 - DOT.size / 2 }}
            title={metrics}
          />
        )}
      </div>
      {(flying || collapsing) && (
        <div className="flyer" ref={flyerRef} style={{ left: EYE.x + dx, top: EYE.y }}>
          <FairyEye size={EYE.size} state={status === "thinking" ? "thinking" : "idle"} />
        </div>
      )}
    </div>
  );
}
