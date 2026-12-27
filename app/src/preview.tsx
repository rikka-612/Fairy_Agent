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
  { id: "m6", role: "fairy", text: "已保存工作流「提交租房补贴」：", atMs: now - 30000, approvalTask: null, reminder: null, acked: true, form: "workflow:rent" },
];

// `?many=N`: a long main chat, for checking how it scrolls and types.
const many = Number(params.get("many") ?? 0);
for (let i = 0; i < many; i++) {
  messages.unshift(
    { id: `u${i}`, role: "user", text: `第 ${i} 个问题：这个怎么弄？`, atMs: now - 9e6 + i * 1000, approvalTask: null, reminder: null, acked: true },
    { id: `f${i}`, role: "fairy", text: i % 3 ? `好的，第 ${i} 条回复。**要点**：先这样，再那样。\n\n- 一\n- 二\n- 三` : md, atMs: now - 9e6 + i * 1000 + 500, approvalTask: null, reminder: null, acked: true },
  );
}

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

const chat = { signedIn: params.get("signedin") !== "0", email: "rikka@example.com", planUsage: true,
  signingIn: false, usageUrl: "https://chatgpt.com/settings/usage", hasApiKey: true, preferApiKey: false };
const live: Record<string, string> = { active: "qwen", qwen: "environment", gemini: "unset", systemOne: "file" };
const speech = { configured: true, source: "stored", error: null };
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
  // `?signedin=0`: not signed in yet (the welcome window then starts with the choice).
  chatgpt_status: () => ({ ...chat }),
  chatgpt_sign_in: () => { chat.signedIn = true; return { ...chat }; },
  chatgpt_sign_out: () => { chat.signedIn = false; return { ...chat }; },
  chatgpt_set_priority: ({ preferApiKey }) => { chat.preferApiKey = preferApiKey; return { ...chat }; },
  model_state: () => ({ model: state.deepModel, models: [], effort: "medium", efforts: [] }),
  setup_api_key: () => ({ ok: true }),
  live_settings: ({ change }) => {
    if (change) {
      const { model, action } = change;
      if (action === "select" || action === "saveVideo") live.active = model;
      if (action === "saveVideo") live[model] = "stored";
      if (action === "removeVideo") live[model] = model === "qwen" ? "environment" : "unset";
      if (action === "saveDecision") live.systemOne = "stored";
      if (action === "removeDecision") live.systemOne = "file";
    }
    return { ...live };
  },
  voice_key_status: () => ({ ...speech }),
  voice_key_update: ({ change }) => {
    if (change.action !== "test") speech.configured = change.action === "save";
    speech.source = speech.configured ? "stored" : "unset";
    return { ...speech };
  },
  chatgpt_models: () => ({
    models: [{ slug: "gpt-6.2-sol", displayName: "GPT-6.2-Sol" }, { slug: "gpt-6.1-terra", displayName: "GPT-6.1 Terra" }, { slug: "gpt-6-luna", displayName: "GPT-6-Luna" }],
    defaultDeep: "gpt-6.2-sol", defaultFast: "gpt-6.1-terra", currentDeep: "gpt-6.2-sol", currentFast: "gpt-6.1-terra", currentCodex: "",
    currentCodexEffort: "", currentDeepEffort: "high", currentFastEffort: "low",
  }),
  workflow_list_cmd: () => [{
    id: "rent", fieldsConfirmed: false,
    params: [
      { name: "rental_contract", description: "租赁合同", kind: "file" },
      { name: "lessor_name", description: "出租方姓名或名称（每次从 rental_contract 文件里读取）", from: "rental_contract" },
    ],
    fields: [
      { step: 1, label: "主要工作城市", kind: "user" },
      { step: 2, label: "联系电话", kind: "fixed", value: "13912345678" },
      { step: 3, label: "租赁合同", kind: "upload" },
    ],
  }],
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
