import { after, before, it } from "node:test";
import assert from "node:assert/strict";
import { fileURLToPath } from "node:url";
import { createElement } from "react";
import { renderToStaticMarkup } from "react-dom/server";
import { createServer } from "vite";

let server, SettingsView, VoiceKeyForm, MainChat;
before(async () => {
  server = await createServer({
    root: fileURLToPath(new URL("..", import.meta.url)),
    server: { middlewareMode: true, hmr: false, ws: false },
    logLevel: "error",
  });
  ({ SettingsView } = await server.ssrLoadModule("/src/SettingsView.tsx"));
  ({ VoiceKeyForm } = await server.ssrLoadModule("/src/VoiceKeyForm.tsx"));
  ({ MainChat } = await server.ssrLoadModule("/src/ChatTimeline.tsx"));
});
after(async () => server?.close());

it("settings separate conversation, Live models and transcription", () => {
  const html = renderToStaticMarkup(createElement(SettingsView));
  assert.match(html, /对话与账号/);
  assert.match(html, /视频流与决策/);
  assert.match(html, /语音转写/);
  assert.match(html, /ChatGPT/);
  assert.doesNotMatch(html, /豆包语音设置|\/key/);
  for (const id of ["primary", "deep", "fast", "agent"]) assert.ok(html.includes(`value="${id}"`));
  assert.match(html, /type="password"[^>]+aria-label="默认供应商 API Key"/);
  assert.match(html, /自动重启/);
  assert.match(html, /value="agent">任务助手 \/ 短对话/);
});

it("retired key cards in chat history no longer accept credentials", () => {
  const messages = ["apikey", "apikey:voice", "apikey:deep", "apikey_done"].map((form, i) =>
    ({ id: String(i), role: "fairy", text: "旧设置卡片", form, atMs: i }));
  const html = renderToStaticMarkup(createElement(MainChat, {
    view: { messages, tasks: [], pending: [] }, live: null, activity: null, shown: 4, wechatConnected: false,
  }));
  assert.doesNotMatch(html, /type="password"|<form /);
  assert.match(html, /密钥配置已移到左上角的设置/);
  assert.match(html, /API Key 已保存/);
});

it("speech settings accept only a masked key and explain the audio destination", () => {
  const html = renderToStaticMarkup(createElement(VoiceKeyForm));
  assert.match(html, /type="password"[^>]+aria-label="豆包语音 API Key"/);
  assert.match(html, /验证并保存/);
  assert.match(html, /录音会发往豆包转写/);
  assert.doesNotMatch(html, /ChatGPT|默认供应商|自动重启/);
});
