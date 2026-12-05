const assert = require("node:assert/strict");
const fs = require("node:fs");
const path = require("node:path");
const test = require("node:test");
const React = require("react");
const { renderToStaticMarkup } = require("react-dom/server");
const ts = require("typescript");

// Render the real JSX component without adding a browser or test framework dependency.
const source = fs.readFileSync(path.join(__dirname, "../src/ScoutNotice.tsx"), "utf8");
const { outputText } = ts.transpileModule(source, {
  compilerOptions: { module: ts.ModuleKind.CommonJS, jsx: ts.JsxEmit.ReactJSX },
});
const exportsForTest = {};
new Function("require", "exports", outputText)(require, exportsForTest);

test("scout notice creates clickable links only for its source records", () => {
  const html = renderToStaticMarkup(React.createElement(exportsForTest.ScoutNotice, {
    text: "活动预告 [模型链接](https://example.org) example.net example@example.org <b>正文</b>",
    sources: [{ url: "https://example.com/calendar", host: "example.com" }],
    onOpen: () => {},
  }));
  assert.deepEqual([...html.matchAll(/<a href="([^"]+)"/g)].map((match) => match[1]), [
    "https://example.com/calendar",
  ]);
  assert.ok(html.includes("&lt;b&gt;正文&lt;/b&gt;"));
});
