import { after, before, it } from "node:test";
import assert from "node:assert/strict";
import { readFile } from "node:fs/promises";
import { fileURLToPath } from "node:url";
import { createElement } from "react";
import { renderToStaticMarkup } from "react-dom/server";
import { createServer } from "vite";

let server;
let Steps;
let ShortTurns;
let MainChat;
let ThinkingLine;

before(async () => {
  server = await createServer({
    root: fileURLToPath(new URL("..", import.meta.url)),
    server: { middlewareMode: true, hmr: false, ws: false },
    appType: "custom",
    logLevel: "error",
  });
  ({ Steps, ShortTurns, MainChat, ThinkingLine } = await server.ssrLoadModule("/src/ChatTimeline.tsx"));
});

after(async () => {
  await server?.close();
});

const activeTurn = (task) => createElement(ShortTurns, { turns: [], id: "chat", task, wechatConnected: false });

const step = (id, text, fields = {}) => ({ id, kind: "tool", text, ok: true, atMs: 0, durMs: null, ...fields });

it("shows elapsed time in the Thinking row with its original gradient and spacing", async () => {
  const render = (elapsed) => renderToStaticMarkup(createElement(ThinkingLine, { startedMs: Date.now() - elapsed }));
  assert.match(render(0), /role="timer" aria-label="Thinking"><span class="thinking-indicator" aria-hidden="true"><\/span><span class="shimmer">Thinking<\/span>/);
  assert.match(render(121100), /class="shimmer">Thinking for 2m 1s<\/span>/);
  assert.doesNotMatch(render(0), /token/);
  const css = await readFile(new URL("../src/App.css", import.meta.url), "utf8");
  assert.match(css, /\.steps-done,\s*\.thinking-line\s*\{\s*margin: 2px 0 6px;/);
});

it("groups consecutive structured and legacy commands in a closed disclosure", () => {
  const steps = [
    step("a", "Running a command", { stepType: "command", detail: "printf 'a b'\nls", ok: null }),
    step("b", "运行 git status --short", { ok: false, durMs: 600 }),
    step("c", "/bin/zsh -lc 'pwd'", { ok: false, durMs: 299 }),
  ];
  const html = renderToStaticMarkup(createElement(Steps, { steps, running: true }));
  assert.equal((html.match(/<details class="step-details"/g) ?? []).length, 1);
  assert.match(html, /<details class="step-details"><summary class="step-row"><span class="step-label">Running 3 commands<\/span>/);
  assert.match(html, /Running 3 commands<\/span><svg class="step-chevron"[^>]*>[^<]*<path[^>]*stroke-width="1.5"/);
  assert.equal((html.match(/class="step-failure">Failed/g) ?? []).length, 1);
  assert.match(html, /<ul class="step-detail">/);
  assert.match(html, /<li><code>git status --short<\/code><\/li>/);
  assert.match(html, /<code>printf &#x27;a b&#x27;\nls<\/code>/);
  assert.match(html, /<code>\/bin\/zsh -lc &#x27;pwd&#x27;<\/code>/);
  assert.doesNotMatch(html, /▸|▾/);

  const finished = renderToStaticMarkup(createElement(Steps, { steps, running: false }));
  assert.match(finished, />Ran 3 commands<\/span>/);
});

it("keeps every live group in order and keeps summary notes separate", () => {
  const files = ["a", "b", "c", "d", "e"].map((id) =>
    step(id, "Reading files", { stepType: id === "a" ? "read" : "file", detail: id }),
  );
  const steps = [
    step("command", "Running a command", { stepType: "command", detail: "git status" }),
    ...files,
    step("edit1", "Editing files", { stepType: "file", detail: "a\nb" }),
    step("edit2", "Editing a file", { stepType: "edit", detail: "c" }),
    step("tool1", "Using a tool", { stepType: "tool", detail: "search" }),
    step("tool2", "Using a tool", { stepType: "tool", detail: "lookup" }),
    step("note", "Tool progress.", { kind: "note" }),
    step("tool3", "Using a tool", { stepType: "tool", detail: "inspect" }),
    step("read", "Reading a file", { stepType: "read", detail: "f", ok: null }),
    step("command2", "Running a command", { stepType: "command", detail: "pwd", ok: null }),
  ];
  const html = renderToStaticMarkup(createElement(Steps, { steps, running: true }));
  const rows = [...html.matchAll(/class="(?:step-label|step-note)">([^<]+)/g)].map((match) => match[1]);
  assert.deepEqual(rows, [
    "Ran a command", "Read 5 files", "Edited 3 files", "Used 2 tools",
    "Tool progress.", "Used a tool", "Reading a file", "Running a command",
  ]);
});

it("shows progress as prose and a single Thinking status with elapsed time while ignoring legacy think rows", () => {
  const active = { question: "检查一下", state: "running", steps: [], answer: "", startedMs: Date.now() - 12_100 };
  const steps = [
    step("note", "正在检查文件。\n稍后验证结果。", { stepType: "summary", ok: null }),
    step("think", "Think", { stepType: "think", detail: "Review the changes", ok: null, durMs: 1900 }),
  ];
  const live = renderToStaticMarkup(activeTurn({ ...active, steps }));
  assert.match(live, /<li class="step-note">正在检查文件。\n稍后验证结果。<\/li>/);
  assert.equal((live.match(/Thinking for /g) ?? []).length, 1);
  assert.match(live, /class="shimmer">Thinking for 12s<\/span>/);
  assert.match(live, /Thinking for 12s<\/span><\/div><ol class="steps">/);
  assert.doesNotMatch(live, />Think<|1\.9s|Review the changes/);
});

it("keeps the same Thinking status while a tool runs and when it finishes", () => {
  const command = step("cmd", "Running a command", { stepType: "command", ok: null });
  const task = { id: "task", question: "Inspect", state: "running", answer: "", startedMs: Date.now() - 12_100 };
  const render = (steps) => renderToStaticMarkup(activeTurn({ ...task, steps }));
  assert.match(render([command]), /<div class="thinking-line".*?>Running a command</);
  assert.match(render([{ ...command, ok: true }]), /<div class="thinking-line".*?>Ran a command</);
});

it("keeps the agent summary behind progress until completion and renders a saved live turn once", () => {
  const startedMs = Date.now();
  const task = {
    question: "Inspect", state: "running", startedMs, answer: "Final summary",
    steps: [step("cmd", "Running a command", { stepType: "command" })],
  };
  const running = renderToStaticMarkup(activeTurn(task));
  assert.match(running, /class="turn-progress"/);
  assert.doesNotMatch(running, /Final summary/);
  const saved = renderToStaticMarkup(createElement(ShortTurns, {
    turns: [{ ...task, durMs: 3000 }], task, id: "chat", wechatConnected: false,
  }));
  assert.equal((saved.match(/Final summary/g) ?? []).length, 1);
  assert.match(saved, /<details class="steps-done">/);
  assert.doesNotMatch(saved, /class="turn-progress"|turn-answer-reveal/);
});

it("collapses finished steps under the saved duration or a legacy estimate", () => {
  const a = step("a", "Running a command", { stepType: "command", detail: "pwd", atMs: 5000, durMs: 1000 });
  const b = step("b", "Running a command", { stepType: "command", detail: "ls", atMs: 21000, durMs: 2000 });
  const think = step("think", "Think", { stepType: "think", detail: "Review the changes" });
  const render = (steps, durMs) => renderToStaticMarkup(createElement(ShortTurns, {
    id: "chat", turns: [{ question: "Check the files", answer: "", steps, durMs }], wechatConnected: false,
  }));
  const saved = render([a, b, think], 135000);
  assert.match(saved, /<details class="steps-done"><summary class="steps-toggle"><span class="step-label">Thought for 2m 15s<\/span><svg class="step-chevron"/);
  assert.match(saved, />Ran 2 commands<\/span>/);
  assert.doesNotMatch(saved, /▸|▾|>Think<|Review the changes/);
  assert.match(render([a, b]), />Thought for 18s<\/span>/);
  assert.match(render([a, b], 300), />Thought<\/span>/);
  assert.match(render([{ ...a, atMs: 0 }, { ...b, atMs: 0 }]), />Thought for 3s<\/span>/);
  assert.match(render([{ ...a, durMs: null }]), />Thought<\/span>/);
});

it("hides the native disclosure markers and rotates only the open row's chevron", async () => {
  const css = await readFile(new URL("../src/App.css", import.meta.url), "utf8");
  assert.match(css, /:is\(\.step-details, \.steps-done\) > summary \{[^}]*list-style: none;/);
  assert.match(css, /summary::-webkit-details-marker\s*\{\s*display: none;/);
  assert.match(css, /\[open\] > summary > \.step-chevron\s*\{\s*transform: rotate\(90deg\);/);
});

it("puts a single copy action below the user bubble in each chat view", () => {
  const short = createElement(ShortTurns, {
    id: "chat", turns: [{ question: "Check the files", answer: "", steps: [] }], wechatConnected: false,
  });
  const running = activeTurn({ question: "Check the files", state: "running", startedMs: Date.now(), steps: [], answer: "" });
  const main = createElement(MainChat, {
    view: { messages: [{ id: "user", role: "user", text: "Check the files" }], tasks: [], pending: [] },
    live: null, activity: null, shown: 1, wechatConnected: false,
  });
  for (const view of [short, running, main]) {
    const html = renderToStaticMarkup(view);
    assert.match(html, /<div class="bubble">Check the files<\/div>(?:<\/div>)?<div class="msg-actions user-copy"><button[^>]*class="msg-copy-btn"/);
    assert.equal((html.match(/class="msg-copy-btn"/g) ?? []).length, 1);
  }
});

it("keeps user interjections in order outside collapsed steps", () => {
  const steps = [
    { ...step("steer-1", "中途追加指令：科比"), kind: "note" },
    step("cmd", "Run", {stepType:"command", detail:"ls"}),
    { ...step("steer-2", "中途追加指令：算了，改成库里吧"), kind: "note" },
  ];
  const turn = { question: "画图", answer: "完成", steps, memory: [] };
  for (const node of [activeTurn({...turn,state:"stopped"}),createElement(ShortTurns,{turns:[turn],id:"chat",wechatConnected:false})]) {
    const html = renderToStaticMarkup(node);
    assert.match(html, /class="bubble">科比<.*class="bubble">算了，改成库里吧</s);
    assert.doesNotMatch(html, /中途追加指令|<details[^>]*>[^]*?class="bubble">[^]*?<\/details>/);
  }
});

it("restores an in-flight follow-up alongside old turns and replaces it exactly once", () => {
  const first = { question: "First question", answer: "Prior result", startedMs: 1, steps: [], memory: [] };
  const task = {
    id: "next", backend: "quick", convId: "old", question: "Follow-up", answer: "",
    state: "running", startedMs: Date.now(), steps: [], memory: [],
  };
  const show = (turns) => renderToStaticMarkup(createElement(ShortTurns, {
    id: "old", turns, task, wechatConnected: false,
  }));
  const restored = show([first]);
  assert.match(restored, /Prior result[^]*Follow-up[^]*role="timer"/);
  const saved = show([first, { ...task, answer: "Next result" }]);
  assert.equal((saved.match(/Follow-up/g) ?? []).length, 1);
  assert.equal((saved.match(/Next result/g) ?? []).length, 1);
});
