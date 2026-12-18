import { after, before, it } from "node:test";
import assert from "node:assert/strict";
import { fileURLToPath } from "node:url";
import { createElement } from "react";
import { renderToStaticMarkup } from "react-dom/server";
import { createServer } from "vite";

let server, ApiKeyForm;
before(async () => {
  server = await createServer({
    root: fileURLToPath(new URL("..", import.meta.url)),
    server: { middlewareMode: true, hmr: false, ws: false },
    logLevel: "error",
  });
  ({ ApiKeyForm } = await server.ssrLoadModule("/src/Welcome.tsx"));
});
after(async () => server?.close());

const render = form => renderToStaticMarkup(createElement(ApiKeyForm, { form, msgId: "test" }));

it("/key offers a separate speech form alongside the default model and ChatGPT", () => {
  const html = render("apikey");
  assert.match(html, /ChatGPT/);
  assert.match(html, /主默认供应商/);
  assert.match(html, /豆包语音设置/);
  assert.equal((html.match(/<form /g) || []).length, 2);
});

it("/key voice accepts only a masked speech key and explains the audio destination", () => {
  const html = render("apikey:voice");
  assert.match(html, /type="password"[^>]+aria-label="豆包语音 API Key"/);
  assert.match(html, /验证并保存/);
  assert.match(html, /录音会发往豆包转写/);
  assert.doesNotMatch(html, /ChatGPT|主默认供应商|自动重启/);
});

it("model-only slots and historical saved forms have no speech input", () => {
  for (const form of ["apikey:agent", "apikey:deep", "apikey:fast", "apikey_done"]) {
    assert.doesNotMatch(render(form), /豆包语音设置/);
  }
});
