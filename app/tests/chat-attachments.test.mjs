import { after, before, it } from "node:test";
import assert from "node:assert/strict";
import { fileURLToPath } from "node:url";
import { createServer } from "vite";

let server, AttachmentDraft;
before(async () => {
  server = await createServer({
    root: fileURLToPath(new URL("..", import.meta.url)),
    server: { middlewareMode: true, hmr: false, ws: false },
    appType: "custom", logLevel: "error",
  });
  ({ AttachmentDraft } = await server.ssrLoadModule("/src/chatFiles.ts"));
});
after(async () => { await server?.close(); });

it("Enter waits for a paste, keeping order and ignoring a duplicate submit", async () => {
  const draft = new AttachmentDraft(() => {});
  const first = Promise.withResolvers();
  draft.add([{}], () => first.promise);
  const send = draft.ready();
  draft.add([{}], async () => ({ image: "second" }));
  assert.equal(await draft.ready(), null);
  first.resolve({ image: "first" });
  assert.deepEqual((await send).images, ["first", "second"]);
});

it("a late decode cannot send a question or attach its image to another conversation", async () => {
  const draft = new AttachmentDraft(() => {});
  const late = Promise.withResolvers();
  draft.add([{}], () => late.promise);
  const send = draft.ready();
  draft.clear();
  draft.add([{}], async () => ({ image: "current" }));
  late.resolve({ image: "old" });
  assert.equal(await send, null);
  assert.deepEqual((await draft.ready()).images, ["current"]);
});

it("an unreadable picture never silently becomes a text-only send", async () => {
  let shown;
  const draft = new AttachmentDraft((value) => { shown = value; });
  draft.add([{}], async () => { throw new Error("图片全黑"); });
  assert.equal(await draft.ready(), null);
  assert.match(shown.error, /全黑/);
  draft.dismissError();
  assert.deepEqual((await draft.ready()).images, []);
});
