// Background agent tasks and the notices they raise (mirrors tasks.rs / presence.rs).

export type Step = {
  id: string;
  kind: "tool" | "note";
  text: string;
  stepType?: "think" | "command" | "read" | "edit" | "file" | "tool" | "summary";
  detail?: string;
  ok: boolean | null;
  atMs: number;
  durMs: number | null;
};

const shellPrograms = new Set([
  "bash", "zsh", "sh", "fish", "pwsh", "cmd", "cmd.exe", "git", "gh", "rg", "grep", "sed", "awk", "cat", "head", "tail",
  "ls", "pwd", "cd", "find", "stat", "file", "echo", "printf", "mkdir", "cp", "mv", "rm", "chmod", "touch", "curl", "wget",
  "docker", "make", "node", "deno", "bun", "npx", "npm", "pnpm", "yarn", "cargo", "rustc", "uv", "pip", "pip3", "python",
  "python2", "python3", "go", "ruby", "perl", "swift", "xcodebuild", "apply_patch",
]);

/** Older Codex turns stored the command in the label, sometimes after a localized prefix. */
export function legacyCommand(step: Step): string | undefined {
  if (step.stepType || step.kind !== "tool") return;
  const labeled = /^(?:运行|执行|(?:Running|Ran)(?: command)?\s*:)\s+([\s\S]+)$/iu.exec(step.text.trimStart());
  if (labeled) return labeled[1];
  const text = step.text.trimStart();
  const program = text.replace(/^(?:[A-Z_][A-Z0-9_]*=\S+\s+)*/i, "").split(/\s+/, 1)[0];
  if (/^\$\s/.test(text) || /^(?:\.{0,2}|~)\/[^/]/.test(program) || shellPrograms.has(program)) return step.text;
}
export type TimelineMessage = { id: string; role: "agent" | "user" | string; text: string; stepCount: number };
export type MemoryOp = { kind: "remember" | "recall"; text: string };
export type TaskState = "running" | "needsApproval" | "done" | "failed" | "stopped";
export type Task = {
  id: string;
  backend?: string;
  convId: string;
  question: string;
  workspace: string;
  state: TaskState;
  startedMs: number;
  endedMs: number | null;
  steps: Step[];
  messages?: TimelineMessage[];
  summary?: string | null;
  answer: string;
  error: string | null;
  approval: { action: string; reason: string } | null;
  memory: MemoryOp[];
  model: string;
  seen: boolean;
  settled: boolean;
};
export type Notice = {
  taskId: string;
  convId: string;
  kind: "approval" | "done" | "failed" | "running" | "fairy";
  title: string;
  text: string;
  atMs: number;
  /** Said by Fairy: opens the main conversation. */
  fairy: boolean;
};
export type Whisper = {
  id: string;
  kind: "wake" | "cross_signal";
  text: string;
  actionLabel?: string;
  captureScreen: boolean;
  atMs: number;
  ttlMs: number;
};
export type EyeMood = "idle" | "thinking" | "alert" | "hint" | "dnd" | "sleepy";
export type PresenceState = {
  notices: Notice[];
  active: number;
  stay: boolean;
  whisper?: Whisper | null;
  eyeMood?: EyeMood;
  deferredCount?: number;
};

export const isActive = (t: Task | null | undefined) => !!t && (t.state === "running" || t.state === "needsApproval");
