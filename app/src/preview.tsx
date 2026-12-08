// Dev-only UI preview (`/preview.html?view=card|compact|welcome`): renders the real
// components against Tauri's official IPC mocks with fixture data, so the look can be
// checked in any browser without a running backend. Not part of the app build.
import ReactDOM from "react-dom/client";
import { mockIPC, mockWindows } from "@tauri-apps/api/mocks";
import { emit } from "@tauri-apps/api/event";

const params = new URLSearchParams(location.search);
const view = params.get("view") ?? "card";
mockWindows(view === "welcome" ? "welcome" : "main");

const now = Date.now();
const md = `## 今天的安排

- **10:00** 组会，记得带上 ARPES 数据
- 下午整理 \`La3Ni2O7\` 的能带拟合
- 晚上：《星布谷地》新版本上线

| 方法 | 平均复杂度 | 稳定 |
| --- | --- | --- |
| 快速排序 | O(n log n) | 否 |
| 归并排序 | O(n log n) | 是 |

\`\`\`python
def qsort(a):
    return a if len(a) < 2 else qsort([x for x in a[1:] if x < a[0]]) + [a[0]] + qsort([x for x in a[1:] if x >= a[0]])
\`\`\`

> 有事随时叫我。`;

const messages = [
  { id: "m1", role: "user", text: "早上好，今天有什么安排？", atMs: now - 600000, approvalTask: null, reminder: null, acked: true },
  { id: "m2", role: "fairy", text: md, atMs: now - 590000, approvalTask: null, reminder: null, acked: true },
  { id: "m3", role: "user", text: "/schedule 每个工作日 9 点提醒我看邮件", atMs: now - 120000, approvalTask: null, reminder: null, acked: true },
  { id: "m4", role: "fairy", text: "安排好了：每个工作日早上 9 点提醒你看邮件，最近一次是明天早上。", atMs: now - 110000, approvalTask: null, reminder: null, acked: true },
  { id: "m5", role: "fairy", text: "下面是 ChatGPT 连接卡片：", atMs: now - 60000, approvalTask: null, reminder: null, acked: true, form: "chatgpt" },
];

const state = {
  mode: view === "compact" ? "compact" : "card",
  snapshot: { app: "Safari", windowTitle: "arXiv cond-mat.supr-con", selectedText: "", note: null, workspace: "" },
  continued: false,
  canResume: true,
  turns: [],
  pinned: false,
  dx: 0,
  card: [560, 540],
  model: "deepseek-flash",
  deepModel: "deepseek-v4-pro",
  hasApiKey: true,
  screenThumb: null,
  convId: null,
  task: null,
  notices: [],
  history: [],
  view: "main",
};

const handlers: Record<string, (args: any) => unknown> = {
  panel_state: () => state,
  main_state: () => ({ messages, tasks: [], pending: [] }),
  trackers_list: () => [
    { id: "t1", title: "陈奕迅 现场录音演唱会", kind: "web", state: "active", last_checked: now / 1000 - 3600, last_summary: "12-12 首场，抽签已结束。" },
  ],
  schedule_list: () => [
    { id: "s1", kind: "remind", title: "工作日看邮件", text: "看邮件", next_run: Math.floor(now / 1000) + 50000, rule: "工作日 09:00", repeats: true, by: "user", sender: null },
    { id: "s2", kind: "followup", title: "量子信息研讨会报名", text: "", next_run: Math.floor(now / 1000) + 200000, rule: "2026-12-11 09:00", repeats: false, by: "fairy", sender: null },
  ],
  chatgpt_status: () => ({ signedIn: true, email: "rikka@example.com", planUsage: true, signingIn: false, usageUrl: "https://chatgpt.com/settings/usage" }),
  chatgpt_models: () => ({
    models: [{ slug: "gpt-6.2-sol", displayName: "GPT-6.2 Sol" }, { slug: "gpt-6-luna", displayName: "GPT-6 Luna" }],
    defaultDeep: "gpt-6.2-sol", defaultFast: "gpt-6-luna", currentDeep: "gpt-6.2-sol", currentFast: "gpt-6-luna", currentCodex: "",
  }),
  set_panel_mode: () => 0,
  voice_status: () => ({ ready: true, recording: false }),
  suggest_next: () => "",
  checklists_state: () => ({}),
  presence_state: () => ({ notices: [] }),
  cu_overlay_state: () => ({ fullOverlay: false, foreground: false, visible: false, esc: false }),
};

mockIPC((cmd, args) => {
  const h = handlers[cmd];
  if (h) return h(args);
  if (cmd.endsWith("_list")) return [];
  return {};
}, { shouldMockEvents: true });

document.documentElement.style.background = params.get("bg") ?? "#5b6070";

async function main() {
  const root = ReactDOM.createRoot(document.getElementById("root") as HTMLElement);
  if (view === "welcome") {
    const { default: Welcome } = await import("./Welcome");
    await import("./theme-zzz.css");
    root.render(<Welcome />);
    return;
  }
  const { default: App } = await import("./App");
  await import("./theme-zzz.css");
  root.render(<App />);
  setTimeout(() => void emit("panel:open", {}), 300);
}
void main();
