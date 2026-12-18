export type Mode = "pen" | "oval" | "box" | "highlight" | "arrow" | "text";
export type Point = [number, number]; // Relative to the application window, [0,1000].
export type Color = "blue" | "coral" | "green" | "gold";
export type Shape = {
  kind: Mode | "line" | "list" | "formula";
  points: Point[];
  text?: string;
  color?: Color;
  pin?: boolean;
};
export type Mark = Shape & { id: string; user: boolean; until?: number };
export type Board = { version: number; marks: Mark[] };
export type Tool = { mode: Mode; color: Color; text: string };
export type Edit =
  | { op: "add"; shape: Shape }
  | { op: "clear" | "undo" }
  | { op: "pin" | "remove"; id: string };
export type Task = {
  id: string; app: string; objective: string; phase: string; question: string;
  result: string; steps: string[]; acceptance: string[]; target?: string;
};
export type View = {
  session: number; sequence: number; current: string | null;
  feedback?: string; tasks: Task[]; recent: string[]; question: string; pending: number;
  dispatch_held: boolean; activity: "waiting" | "working";
  board: Board;
};
export type Side = "left" | "center" | "right";
export type Command =
  | { op: "input"; message: string }
  | { op: "approval"; task: string; allow: boolean }
  | { op: "stop" | "exit" | "release" | "focus" }
  | { op: "edit"; edit: Edit }
  | { op: "tool"; tool: Tool | null }
  | { op: "move"; side: Side };
export const colors = { blue: "#4272ff", coral: "#ff5947", green: "#00a079", gold: "#ffb421" };
export const labels = {
  pen: "画笔", oval: "圈选", box: "矩形", highlight: "高亮", arrow: "箭头", text: "写字",
  line: "连线", list: "清单", formula: "公式",
};
export function sideFor(x: number): Side {
  return x < .3 ? "left" : x > .7 ? "right" : "center";
}
export function sample(points: Point[], budget = 64): Point[] {
  if (points.length <= budget) return points;
  return Array.from({length: budget}, (_, i) => points[Math.round(i * (points.length - 1) / (budget - 1))]);
}
