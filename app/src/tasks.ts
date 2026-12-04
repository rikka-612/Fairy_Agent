// Background agent tasks and the notices they raise (mirrors tasks.rs / presence.rs).

export type Step = { id: string; kind: "tool" | "note"; text: string; ok: boolean | null; atMs: number; durMs: number | null };
export type MemoryOp = { kind: "remember" | "recall"; text: string };
export type TaskState = "running" | "needsApproval" | "done" | "failed" | "stopped";
export type Task = {
  id: string;
  convId: string;
  question: string;
  workspace: string;
  state: TaskState;
  startedMs: number;
  endedMs: number | null;
  steps: Step[];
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
  kind: "wake" | "cross_signal" | "stuck" | "cowork";
  text: string;
  actionLabel?: string;
  captureScreen: boolean;
  atMs: number;
  ttlMs: number;
};
export type CoWorkInfo = {
  goal: string;
  boundApp: string;
  startedMs: number;
  expiresMs: number;
};
export type EyeMood = "idle" | "thinking" | "alert" | "cowork" | "hint" | "dnd" | "sleepy";
export type PresenceState = {
  notices: Notice[];
  active: number;
  stay: boolean;
  whisper?: Whisper | null;
  eyeMood?: EyeMood;
  cowork?: CoWorkInfo | null;
  deferredCount?: number;
};

export const isActive = (t: Task | null | undefined) => !!t && (t.state === "running" || t.state === "needsApproval");
