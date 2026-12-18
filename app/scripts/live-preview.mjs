// pnpm live:preview [output.html] — self-contained file, no privileged runtime.
import { build } from "vite";
import react from "@vitejs/plugin-react";
import {writeFile} from "node:fs/promises";
import {resolve} from "node:path";
const [result] = await build({
  configFile:false, define:{"process.env.NODE_ENV":JSON.stringify("production")},plugins:[react()], publicDir:false,
  build:{write:false, lib:{entry:resolve("src/live/Preview.tsx"),name:"FairyLive",formats:["iife"]}},
});
const js=result.output.find(f=>f.type==="chunk").code;
const css=result.output.filter(f=>f.fileName.endsWith(".css")).map(f=>f.source).join("\n");
await writeFile(process.argv[2] || "fairy-live-preview.html",
  `<!doctype html><html lang="zh-CN"><meta charset="utf-8"><meta name="viewport" content="width=device-width, initial-scale=1">
<title>Fairy Live · 离线交互预览</title><style>${css}</style><body><div id="root"></div>
<script>${js.replace(/<\/script/gi,"<\\/script")}</script></body></html>`);
