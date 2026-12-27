import { Fragment, createContext, useContext, memo, useEffect, useLayoutEffect, useMemo, useRef, useState, type ReactNode } from "react";
import { createPortal } from "react-dom";
import { invoke } from "@tauri-apps/api/core";
import { listen } from "@tauri-apps/api/event";
import "katex/dist/katex.min.css";
import { fitFigures } from "./plot/fit";
import { parseChatMessage, renderChatMarkdown, type ChatFile } from "./markdown";
import { copyFromButton } from "./clipboard";
import { ChecklistCard, DraftCard, FigureActions } from "./InteractiveCards";
import { FairyEye } from "./FairyEye";
import { SkillCard } from "./SkillCard";
import { ToolCard } from "./ToolCard";
import { WechatForm } from "./WechatForm";
import { QqForm } from "./QqForm";
import { ChatgptCard } from "./ChatgptCard";
import { BrowserBridgeCard, WorkflowCard } from "./WorkflowCard";
import { ScoutNotice, type ScoutSource } from "./ScoutNotice";
import { isActive, legacyCommand, type MemoryOp, type Step, type Task, type TimelineMessage } from "./tasks";

const MAIN_EYE = 34;
const SPRING = "cubic-bezier(.32,.72,0,1)";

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

export type Snapshot = { app: string; windowTitle: string; selectedText: string; note: string | null; workspace: string; filePath?: string; url?: string };
export type Turn = {
  question: string;
  answer: string;
  model: string;
  context: Snapshot | null;
  steps: Step[];
  messages?: TimelineMessage[];
  startedMs?: number;
  durMs?: number;
  screen?: boolean;
  memory?: MemoryOp[];
};
/** A past short conversation in the ← list. */
export type ConversationSummary = { id: string; title: string; app: string; turnCount: number; isAgent: boolean; byFairy: boolean; updatedAt: number };
/** A snapshot of the message a main-chat message is replying to. */
export type ReplyRef = { id: string; role: "user" | "fairy"; text: string };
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
export type MainMsg = {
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
type TaskLine = { id: string; convId: string; title: string; state: string; step: string };
export type MainView = { messages: MainMsg[]; tasks: TaskLine[]; pending: string[]; pendingActionApproval?: string | null; pendingWorkflowCheckpoint?: string | null };
export const TRACKER_NOTICE = "tracker:notice";
export type StreamEvent =
  | { kind: "reasoning"; text: string }
  | { kind: "delta"; text: string }
  | { kind: "look" }
  | { kind: "memory"; op: MemoryOp }
  | { kind: "delegate"; task: string; workspace: string; taskId: string }
  | { kind: "step"; step: Step }
  | { kind: "summary"; text: string }
  | { kind: "message"; id: string; role: string; text: string }
  | { kind: "stepDone"; id: string; ok: boolean; durMs: number; detail?: string }
  | { kind: "done"; content: string; ttftMs: number | null; totalMs: number }
  | { kind: "error"; message: string };
export function Markdown({ text, msgId, streaming = false }: { text: string; msgId?: string; streaming?: boolean }) {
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

export function FileIcon() {
  return (
    <svg className="attach-pill-ico" viewBox="0 0 16 16" width="12" height="12" aria-hidden>
      <path d="M4.5 2.5h4.7L12 5.3v8.2H4.5zM9 2.5v3h3" fill="none" stroke="currentColor" strokeWidth="1.35" strokeLinejoin="round" />
    </svg>
  );
}

export const PreviewFileContext = createContext<((file: ChatFile) => void) | null>(null);

function FileCapsule({ file, wechatConnected }: { file: ChatFile; wechatConnected: boolean }) {
  const preview = useContext(PreviewFileContext);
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
          aria-label={`${preview ? "预览" : "打开"} ${file.name}`}
          onClick={preview ? () => preview(file) : open}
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
export const folderName = (p: string) => (p ? `${p.replace(/[\\/]+$/, "").split(/[\\/]/).pop()}/` : "");

const secs = (ms: number) => (ms < 10_000 ? `${(ms / 1000).toFixed(1)}s` : `${Math.round(ms / 1000)}s`);
/**
 * What memory did for this answer: "记住了 …" (click opens profile.md to review or
 * edit) and "想起了 …" (past conversations recall found).
 */
export function MemoryChips({ ops }: { ops?: MemoryOp[] }) {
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

function formatDuration(seconds: number) {
  const minutes = Math.floor(seconds / 60);
  const remaining = seconds % 60;
  return minutes ? `${minutes}m${remaining ? ` ${remaining}s` : ""}` : `${seconds}s`;
}

export function ThinkingLine({
  startedMs,
  summary,
  canExpand = false,
  open = false,
  onToggle,
}: {
  startedMs: number;
  summary?: string | null;
  canExpand?: boolean;
  open?: boolean;
  onToggle?: () => void;
}) {
  const [now, setNow] = useState(Date.now);
  const seconds = Math.floor(Math.max(0, now - startedMs) / 1000);

  useEffect(() => {
    let timeout: number;
    const tick = () => {
      const now = Date.now();
      setNow(now);
      timeout = window.setTimeout(tick, 1000 - Math.max(0, now - startedMs) % 1000);
    };
    tick();
    return () => window.clearTimeout(timeout);
  }, [startedMs]);

  const hasSummary = !!summary?.trim();
  const text = hasSummary ? summary!.trim() : (seconds === 0 ? "Thinking" : `Thinking for ${formatDuration(seconds)}`);
  const content = (
    <>
      <span className="thinking-indicator" aria-hidden="true" />
      <span className="thinking-text">
        <span className="shimmer">{text}</span>
        {hasSummary && canExpand && <StepChevron />}
      </span>
    </>
  );
  if (hasSummary && canExpand) {
    return (
      <button type="button" className="thinking-line summary-line" aria-expanded={open} onClick={onToggle}>
        {content}
      </button>
    );
  }
  return (
    <div className="thinking-line" role={hasSummary ? "status" : "timer"} aria-label={hasSummary ? text : "Thinking"}>
      {content}
    </div>
  );
}

function StepChevron() {
  return (
    <svg className="step-chevron" viewBox="0 0 12 12" width="12" height="12" aria-hidden="true">
      <path d="m4.5 3 3 3-3 3" fill="none" stroke="currentColor" strokeWidth="1.5" strokeLinecap="round" strokeLinejoin="round" />
    </svg>
  );
}

function interjection(step: Step) {
  if (step.kind !== "note") return null;
  if (step.id.startsWith("steer-")) return step.text.replace(/^中途追加指令：/, "");
  if (step.id.startsWith("queued-steer-")) return step.text.replace(/^已排队的追加指令：/, "");
  return null;
}

function CompletedSteps({ steps, durMs }: { steps: Step[]; durMs?: number }) {
  const rows: ReactNode[] = [];
  let start = 0;
  for (let i = 0; i <= steps.length; i++) {
    const text = i < steps.length ? interjection(steps[i]) : null;
    if (i < steps.length && text === null) continue;
    const group = steps.slice(start, i);
    if (group.some(step => step.stepType !== "think")) {
      rows.push(
        <details key={start} className="steps-done">
          <summary className="steps-toggle">
            <span className="step-label">{thoughtLabel({ durMs: start === 0 && i === steps.length ? durMs : undefined, steps: group })}</span><StepChevron />
          </summary>
          <Steps steps={group} running={false} />
        </details>
      );
    }
    if (text !== null) rows.push(<UserMessage key={steps[i].id} text={text} />);
    start = i + 1;
  }
  return <>{rows}</>;
}

function stepDisplayText(step: Step): string {
  const text = step.text.trim();
  const generic = /^(Running a command|Using a tool|Editing files|Reading files)$/i.test(text);
  if (text && !generic) return text;
  const legacy = legacyCommand(step);
  if (legacy) return legacy.split("\n").find((line) => line.trim()) ?? legacy;
  const detail = step.detail?.split("\n").find((line) => line.trim());
  if (detail) return detail.length > 72 ? `${detail.slice(0, 72)}\u2026` : detail;
  if (step.stepType === "command") return "Running command";
  if (step.stepType === "file") return "Reading or editing file";
  return "Using tool";
}

export const Steps = memo(function Steps({ steps, running }: { steps: Step[]; running: boolean }) {
  const visible = steps.filter((step) => step.stepType !== "think");
  if (!visible.length) return null;
  return (
    <ol className="steps">
      {visible.map((step) => {
        if (step.kind === "note" || step.stepType === "summary") {
          const text = interjection(step);
          if (text !== null) return <li key={step.id}><UserMessage text={text} /></li>;
          return <li key={step.id} className="step-note">{step.text}</li>;
        }
        const rawDetail = step.detail ?? legacyCommand(step) ?? (step.stepType ? undefined : step.text);
        const detail = rawDetail?.trim() ? rawDetail : undefined;
        const active = running && step.ok === null;
        const row = (
          <>
            <span className="step-label">{stepDisplayText(step)}</span>
            {detail && <StepChevron />}
            {step.ok === false && <span className="step-failure">Failed</span>}
            {!active && step.durMs !== null && step.durMs >= 300 && <span className="step-duration">{secs(step.durMs)}</span>}
          </>
        );
        return (
          <li key={step.id} data-active={active || undefined}>
            {detail ? (
              <details className="step-details">
                <summary className="step-row">{row}</summary>
                <ul className="step-detail">
                  <li><code>{detail}</code></li>
                </ul>
              </details>
            ) : <div className="step-row">{row}</div>}
          </li>
        );
      })}
    </ol>
  );
});

type ArchiveCategory = "command" | "read" | "edit" | "tool";

function archiveCategory(step: Step): ArchiveCategory {
  if (step.stepType === "file") return /^(read|view)/i.test(step.text) ? "read" : "edit";
  if (step.stepType === "command" || step.stepType === "read" || step.stepType === "edit") return step.stepType;
  return legacyCommand(step) ? "command" : "tool";
}

const archiveLabels = {
  command: ["Running", "Ran", "command"],
  read: ["Reading", "Read", "file"],
  edit: ["Editing", "Edited", "file"],
  tool: ["Using", "Used", "tool"],
} as const;

/** Old-style grouped view for the tools/commands between two agent messages. */
function GroupedSteps({ steps }: { steps: Step[] }) {
  type Item = { kind: "note"; step: Step } | { kind: "group"; category: ArchiveCategory; steps: Step[] };
  const items: Item[] = [];
  for (const step of steps) {
    if (step.stepType === "think") continue;
    if (step.kind === "note" || step.stepType === "summary") {
      items.push({ kind: "note", step });
      continue;
    }
    const category = archiveCategory(step);
    const last = items[items.length - 1];
    if (last?.kind === "group" && last.category === category) last.steps.push(step);
    else items.push({ kind: "group", category, steps: [step] });
  }
  if (!items.length) return null;
  return (
    <ol className="steps archived-steps">
      {items.map((item) => {
        if (item.kind === "note") return <li key={item.step.id} className="step-note">{item.step.text}</li>;
        const first = item.steps[0];
        const [, past, noun] = archiveLabels[item.category];
        const count = item.category === "edit" || item.category === "read"
          ? item.steps.reduce((total, step) => total + Math.max(1, step.detail?.split("\n").filter((path) => path.trim()).length ?? 0), 0)
          : item.steps.length;
        const label = `${past} ${count === 1 ? `a ${noun}` : `${count} ${noun}s`}`;
        const detailLines = item.steps.map((step) => step.detail ?? legacyCommand(step) ?? stepDisplayText(step));
        return (
          <li key={first.id}>
            <details className="step-details">
              <summary className="step-row">
                <span className="step-label">{label}</span>
                <StepChevron />
                {item.steps.some((step) => step.ok === false) && <span className="step-failure">Failed</span>}
              </summary>
              <ul className="step-detail">
                {detailLines.map((line, index) => <li key={`${first.id}-${index}`}><code>{line}</code></li>)}
              </ul>
            </details>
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

function UserCopy({ text }: { text: string }) {
  return text ? <div className="msg-actions user-copy"><CopyButton text={text} /></div> : null;
}

export function UserMessage({ text }: { text: string }) {
  return (
    <div className="user-message">
      <div className="bubble">{text}</div>
      <UserCopy text={text} />
    </div>
  );
}

function MessageActions({ text, onReply, showCopy }: { text: string; onReply: React.MouseEventHandler<HTMLButtonElement>; showCopy: boolean }) {
  if (!text) return null;
  return (
    <div className="msg-actions">
      {showCopy && <CopyButton text={text} />}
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
export const MAIN_PAGE = 40;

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
export const MainChat = memo(function MainChat({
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
  emptyHint = true,
  animateEyes = true,
  showMessageEyes = true,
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
  emptyHint?: boolean;
  animateEyes?: boolean;
  showMessageEyes?: boolean;
}) {
  const messages = useMemo(() => (view?.messages ?? []).map((message) => {
    const { text, files } = parseChatMessage(message.text, message.role === "fairy");
    const fileNames = files.filter((file) => !text.includes(file.name)).map((file) => file.name);
    return { message, text, files, displayText: [text, ...fileNames].filter(Boolean).join("\n") };
  }), [view]);
  const messageTextById = useMemo(() => new Map(messages.map(({ message, displayText }) => [message.id, displayText])), [messages]);
  // Only the latest Fairy message and pending approvals have animated eyes.
  const lastFairyId = useMemo(() => [...messages].reverse().find(({ message }) => message.role === "fairy")?.message.id, [messages]);
  // Shared row settings: pending approvals, WeChat connection, and Fairy eye visibility.
  const shared = JSON.stringify([view?.pending, view?.pendingActionApproval, view?.pendingWorkflowCheckpoint, wechatConnected, showMessageEyes]);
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
    if (view) seenIds.current = new Set(messages.map(({ message }) => message.id));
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
    <div className="main-chat" onAnimationEnd={(event) => {
      const row = event.target;
      if (event.animationName !== "zzz-pop" || !(row instanceof HTMLElement) || !row.classList.contains("main-row")) return;
      const id = row.dataset.msgId;
      if (id) enterIds.current.delete(id);
      row.classList.remove("enter");
    }}>
      {emptyHint && messages.length === 0 && live === null && <div className="main-empty">跟 Fairy 说点什么吧。要动手的事交给它，它会派人去做、盯着进度，做完告诉你。</div>}
      {(hasOlder || messages.length > shown) && (
        <button type="button" className="main-older" onClick={onOlder}>更早的消息</button>
      )}
      {messages.slice(-shown).map(({ message: m, text, files, displayText }) => {
        const quote = m.replyTo ? quoteSnippet(messageTextById.get(m.replyTo.id) ?? m.replyTo.text.split("[附件：", 1)[0]) : "";
        const enter = enterIds.current.has(m.id) ? "enter" : "";
        const waiting = !!(
          (m.computerConsent && !m.computerConsent.decision && view?.pending.includes(m.computerConsent.taskId)) ||
          (m.approvalTask && view?.pending.includes(m.approvalTask))
        );
        const action = m.actionApproval;
        const workflow = action?.action === "workflow_checkpoint";
        const pendingAction = workflow ? view?.pendingWorkflowCheckpoint : view?.pendingActionApproval;
        const actionWaiting = !!action && !action.decision && pendingAction === action.code;
        const animateEye = m.role === "fairy" && animateEyes && (waiting || m.id === lastFairyId);
        const sig = `${shared}|${highlightedId === m.id}|${animateEye}|${enter}|${quote}|${JSON.stringify(m)}`;
        return <ChatRow key={m.id} sig={sig}>{() => {
        const actions = <MessageActions text={displayText} onReply={(e) => triggerReply(m, displayText, e)} showCopy={m.role === "fairy"} />;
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
              <UserCopy text={displayText} />
            </div>
          </div>
        ) : (
          <div className={`main-row fairy ${enter} ${highlightedId === m.id ? "flash" : ""}`} data-msg-id={m.id} key={m.id}>
            {showMessageEyes && (
              <div className="main-eye">
                <FairyEye size={MAIN_EYE} state={waiting ? "alert" : "idle"} still={!animateEye} />
              </div>
            )}
            <div className={"main-say" + (waiting || actionWaiting ? " approval-card" : "")}>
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
              {m.form === "apikey_done" && <div className="mail-form done">API Key 已保存</div>}
              {(m.form === "apikey" || m.form?.startsWith("apikey:")) && <div className="mail-form done">密钥配置已移到左上角的设置。</div>}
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
              {action?.preview && <pre className="action-preview">{action.preview}</pre>}
              {action && (() => {
                const answerAction = (allow: boolean) => invoke(
                  workflow ? "workflow_answer_checkpoint" : "action_approval_answer",
                  { msgId: m.id, code: action.code, allow },
                );
                return actionWaiting ? (
                  <div className="main-approve">
                    <button onClick={() => void answerAction(false)}>取消</button>
                    <button className="primary" onClick={() => void answerAction(true)}>{workflow ? "允许继续" : action.retry ? "重试" : "确认执行"}</button>
                  </div>
                ) : (
                  <div className={`cu-consent-state ${action.decision === "allowed" ? "allowed" : "refused"}`} style={{ marginTop: 6, display: "inline-block" }}>
                    {action.decision === "allowed" ? "已确认" : action.decision === "refused" ? "已取消" : "已失效"}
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
          {showMessageEyes && (
            <div className="main-eye">
              <FairyEye size={MAIN_EYE} state="thinking" still={!animateEyes} />
            </div>
          )}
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


function thoughtLabel({ durMs, steps }: Pick<Turn, "durMs" | "steps">) {
  let elapsed = durMs;
  if (elapsed == null) {
    let start = Infinity;
    let lastStart = 0;
    let end = 0;
    let total = 0;
    for (const { atMs, durMs } of steps) {
      const duration = durMs ?? 0;
      start = Math.min(start, atMs);
      lastStart = Math.max(lastStart, atMs);
      end = Math.max(end, atMs + duration);
      total += duration;
    }
    elapsed = lastStart > start ? end - start : total || undefined;
  }
  if (elapsed == null) return "Thought";
  if (elapsed < 1000) return "Thought";
  return `Thought for ${formatDuration(Math.round(elapsed / 1000))}`;
}

type PendingTurn = Pick<Task, "question" | "steps" | "answer" | "memory" | "startedMs"> & { error?: string };

function ShortTurn({ saved, task, stream, msgId, wechatConnected, screen }: {
  saved?: Turn;
  task?: Task | null;
  stream?: PendingTurn | null;
  msgId: string;
  wechatConnected: boolean;
  screen?: ReactNode;
}) {
  const turn = (saved ?? task ?? stream)!;
  const completedMessages = saved?.messages ?? task?.messages ?? [];
  const running = task ? isActive(task) : !!stream && !stream.error;
  const failure = task?.state === "failed" ? task.error : stream?.error;
  const stopped = task?.state === "stopped" || failure === "agent 已停止";
  const complete = !!saved || task?.state === "done" || (!task && !!stream?.answer && !failure);
  const [phase, setPhase] = useState<"working" | "revealed" | "shown">(complete ? "shown" : "working");
  const progress = useRef<HTMLDivElement>(null);
  const collapsing = complete && phase === "working";
  const [stepsOpen, setStepsOpen] = useState(false);
  const summary = task?.summary?.trim() ?? "";
  const hasSummary = summary.length > 0;
  // Resumed legacy tasks stored follow-up messages among tool steps. Keep
  // them visible even when the progress disclosure is closed.
  const timelineMessages = [...(task?.messages ?? [])];
  turn.steps.forEach((step, stepCount) => {
    const text = interjection(step);
    if (text !== null && !timelineMessages.some((m) => m.id === step.id)) {
      timelineMessages.push({ id: step.id, role: "user", text, stepCount });
    }
  });
  timelineMessages.sort((a, b) => a.stepCount - b.stepCount);
  const segments: { message: TimelineMessage; priorSteps: Step[] }[] = [];
  let cursor = 0;
  for (const message of timelineMessages) {
    const end = Math.max(cursor, Math.min(message.stepCount ?? 0, turn.steps.length));
    segments.push({ message, priorSteps: turn.steps.slice(cursor, end).filter((step) => interjection(step) === null) });
    cursor = end;
  }
  const currentSteps = turn.steps.slice(cursor).filter((step) => interjection(step) === null);
  const hasSteps = currentSteps.some((step) => step.stepType !== "think");
  const showSteps = task ? hasSummary && stepsOpen : hasSteps;

  useLayoutEffect(() => {
    if (!complete) {
      setPhase("working");
      return;
    }
    if (!collapsing) return;
    const element = progress.current;
    if (!element || matchMedia("(prefers-reduced-motion: reduce)").matches) {
      setPhase("shown");
      return;
    }
    const height = element.getBoundingClientRect().height;
    if (!height || !element.animate) {
      setPhase("shown");
      return;
    }
    const animation = element.animate([
      { height: `${height}px`, opacity: 1 },
      { height: "0px", opacity: 0 },
    ], { duration: 240, easing: "cubic-bezier(.22,.75,.25,1)", fill: "forwards" });
    animation.onfinish = () => setPhase("revealed");
    return () => animation.cancel();
  }, [complete, collapsing]);

  const startedMs = turn.startedMs;
  const durMs = saved?.durMs ?? (task?.endedMs != null ? task.endedMs - task.startedMs : undefined);
  return (
    <section data-msg-id={msgId} className={!saved || collapsing ? "turn live" : "turn"}>
      <UserMessage text={turn.question} />
      {saved?.screen ? <div className="screen-note">附了屏幕截图</div> : screen}
      <MemoryChips ops={turn.memory} />
      {(!complete || collapsing) && (
        <div className="turn-progress" data-collapsing={collapsing || undefined} ref={progress} inert={collapsing}>
          {segments.map(({ message, priorSteps }) => (
            <Fragment key={message.id}>
              {priorSteps.length > 0 && <GroupedSteps steps={priorSteps} />}
              {message.role === "user"
                ? <UserMessage text={message.text} />
                : <div className="agent-progress-message">{message.text}</div>}
            </Fragment>
          ))}
          {(running && task?.state !== "needsApproval" || collapsing) && startedMs != null && (
            <ThinkingLine
              startedMs={startedMs}
              summary={task ? summary : undefined}
              canExpand={!!task && hasSummary && hasSteps}
              open={stepsOpen}
              onToggle={() => setStepsOpen((open) => !open)}
            />
          )}
          {showSteps && (
            <div className={task ? "executed-steps" : "executed-steps plain"}>
              <Steps steps={currentSteps} running={running && !collapsing} />
            </div>
          )}
        </div>
      )}
      {!complete && task && <ApprovalBox task={task} />}
      {complete && !collapsing && (
        <>
          <CompletedSteps steps={turn.steps} durMs={durMs} />
          {completedMessages.map((message) => message.role === "user"
            ? <UserMessage key={message.id} text={message.text} />
            : <div key={message.id} className="agent-progress-message">{message.text}</div>)}
          {turn.answer && (
            <div className={phase === "revealed" ? "turn-answer-reveal" : undefined}>
              {running && !saved ? <Markdown text={turn.answer} streaming /> : <TaskOutput text={turn.answer} msgId={msgId} wechatConnected={wechatConnected} />}
              {saved && <div className="turn-foot msg-actions"><CopyButton text={turn.answer} /></div>}
            </div>
          )}
        </>
      )}
      {!complete && turn.answer && failure && <Markdown text={turn.answer} />}
      {stopped ? <div className="stopped">已停止</div> : failure && <div className="error">{failure}</div>}
    </section>
  );
}

export function ShortTurns({ turns, id, wechatConnected, task, stream, screen }: {
  turns: Turn[];
  id: string | null;
  wechatConnected: boolean;
  task?: Task | null;
  stream?: PendingTurn | null;
  screen?: ReactNode;
}) {
  const pending = task ?? stream;
  const liveKey = (startedMs: number) => `turn-${startedMs}`;
  const rows = turns.map((saved, i) => (
    <ShortTurn key={saved.startedMs != null ? liveKey(saved.startedMs) : `${id}-${i}`}
      saved={saved} msgId={`${id}-turn-${i}`} wechatConnected={wechatConnected} />
  ));
  if (pending && !turns.some((turn) => turn.startedMs === pending.startedMs)) {
    rows.push(
      <ShortTurn key={liveKey(pending.startedMs)} task={task} stream={stream} screen={screen}
        msgId={task?.id ?? `${id}-turn-${turns.length}`} wechatConnected={wechatConnected} />
    );
  }
  return rows;
}

export function useWechatConnection() {
  const [wechatConnected, setWechatConnected] = useState(false);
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
  return wechatConnected;
}

export function cleanMainStream(text: string) {
  const trimmed = text.trim();
  return trimmed && ("[静默]".startsWith(trimmed) || "【静默】".startsWith(trimmed)) ? "" : trimmed;
}
