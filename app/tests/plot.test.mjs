import { after, before, describe, it } from "node:test";
import assert from "node:assert/strict";
import { createServer } from "vite";

let server;
let compileExpr;
let ExprError;
let renderPlot;
let renderMarkdown;
let parseChatMessage;

before(async () => {
  server = await createServer({
    root: new URL("..", import.meta.url).pathname,
    server: { middlewareMode: true, hmr: false, ws: false },
    appType: "custom",
    logLevel: "error",
  });
  ({ compileExpr, ExprError } = await server.ssrLoadModule("/src/plot/expr.ts"));
  ({ renderPlot } = await server.ssrLoadModule("/src/plot/render.ts"));
  ({ renderMarkdown, parseChatMessage } = await server.ssrLoadModule("/src/markdown.ts"));
});

after(async () => {
  await server?.close();
});

describe("compileExpr", () => {
  it("evaluates operator precedence and parentheses", () => {
    assert.equal(compileExpr("1 + 2 * 3")(0), 7);
    assert.equal(compileExpr("(1 + 2) * 3")(0), 9);
    assert.equal(compileExpr("10 - 3 - 2")(0), 5);
    assert.equal(compileExpr("24 / 6 / 2")(0), 2);
  });

  it("handles unary minus and right-associative exponentiation", () => {
    assert.equal(compileExpr("-x^2")(3), -9);
    assert.equal(compileExpr("(-x)^2")(3), 9);
    assert.equal(compileExpr("2^3^2")(0), 512);
    assert.ok(Math.abs(compileExpr("2^-x")(3) - 0.125) < 1e-12);
    assert.equal(compileExpr("--x")(5), 5);
    assert.equal(compileExpr("+x")(5), 5);
  });

  it("supports implicit multiplication", () => {
    assert.equal(compileExpr("2x")(4), 8);
    assert.equal(compileExpr("2x^2")(3), 18);
    assert.equal(compileExpr("2(x + 1)")(3), 8);
    assert.equal(compileExpr("(x + 1)(x - 1)")(4), 15);
    assert.ok(Math.abs(compileExpr("2sin(x)")(Math.PI / 2) - 2) < 1e-12);
    assert.ok(Math.abs(compileExpr("2pi")(0) - 2 * Math.PI) < 1e-12);
    assert.ok(Math.abs(compileExpr("2e")(0) - 2 * Math.E) < 1e-12);
    assert.ok(Math.abs(compileExpr("1e-2")(0) - 0.01) < 1e-12);
  });

  it("supports whitelisted math functions and t variable", () => {
    assert.ok(Math.abs(compileExpr("sin(x)/x")(Math.PI / 2) - 2 / Math.PI) < 1e-12);
    assert.ok(Math.abs(compileExpr("ln(e^2)")(0) - 2) < 1e-12);
    assert.ok(Math.abs(compileExpr("log(100)")(0) - 2) < 1e-12);
    assert.ok(Math.abs(compileExpr("log(8, 2)")(0) - 3) < 1e-12);
    assert.equal(compileExpr("min(x, 2)")(5), 2);
    assert.equal(compileExpr("max(x, 2)")(5), 5);
    assert.ok(Math.abs(compileExpr("cos(t)", "t")(Math.PI) - -1) < 1e-12);
  });

  it("rejects non-whitelisted identifiers and prototype keys", () => {
    for (const bad of [
      "constructor",
      "__proto__",
      "toString",
      "valueOf",
      "hasOwnProperty",
      "window",
      "alert(1)",
      "eval(x)",
      "y + 1",
    ]) {
      assert.throws(() => compileExpr(bad), ExprError, `should reject ${bad}`);
    }
  });

  it("rejects malformed syntax and overly deep expressions", () => {
    assert.throws(() => compileExpr(""), ExprError);
    assert.throws(() => compileExpr("1 +"), ExprError);
    assert.throws(() => compileExpr("(1 + 2"), ExprError);
    assert.throws(() => compileExpr("sin(1, 2)"), ExprError);
    assert.throws(() => compileExpr("(".repeat(40) + "x" + ")".repeat(40)), ExprError);
  });
});

describe("renderPlot", () => {
  it("renders cartesian functions, auto-y range, and points", () => {
    const html = renderPlot(
      JSON.stringify({
        title: "sinc",
        x: [-10, 10],
        functions: [{ expr: "sin(x)/x", label: "sinc" }],
        points: [{ x: 0, y: 1, label: "极大值" }],
      }),
    );
    assert.match(html, /<svg /);
    assert.match(html, /viewBox="0 0 480 300"/);
    assert.match(html, /<path d="M/);
    assert.match(html, /极大值/);
  });

  it("splits discontinuous paths like tan(x)", () => {
    const html = renderPlot(
      JSON.stringify({
        x: [-4, 4],
        y: [-5, 5],
        functions: [{ expr: "tan(x)" }],
      }),
    );
    const match = html.match(/<path d="([^"]+)"/);
    assert.ok(match, "expected path element");
    const subpaths = match[1].split("M").length - 1;
    assert.ok(subpaths >= 3, `expected >= 3 subpaths for tan(x), got ${subpaths}`);
  });

  it("renders parametric curves", () => {
    const html = renderPlot(
      JSON.stringify({
        functions: [{ param: ["cos(t)", "sin(t)"], t: [0, 6.283], label: "圆" }],
      }),
    );
    assert.match(html, /<svg /);
    assert.match(html, /<path d="M/);
    assert.match(html, /圆/);
  });

  it("escapes HTML in titles and returns error box on bad input", () => {
    const safe = renderPlot(
      JSON.stringify({
        title: "<script>alert(1)</script>",
        functions: [{ expr: "x" }],
      }),
    );
    assert.ok(!safe.includes("<script>"));
    assert.ok(safe.includes("&lt;script&gt;"));

    assert.ok(renderPlot("{not json").includes("plot-error"));
    assert.ok(renderPlot(JSON.stringify({ functions: [{ expr: "window.x" }] })).includes("plot-error"));
  });
});

describe("renderMarkdown integration", () => {
  it("shows pending placeholder while streaming an unclosed plot/svg fence", () => {
    const partial = '看下图像：\n\n```plot\n{"functions":[{"expr":"sin(x)';
    const streamingHtml = renderMarkdown(partial, true);
    assert.ok(streamingHtml.includes("figure pending"));
    assert.ok(!streamingHtml.includes("plot-error"));

    const partialSvg = "示意图：\n\n```svg\n<svg viewBox=\"0 0 100 100\"><circle";
    const streamingSvg = renderMarkdown(partialSvg, true);
    assert.ok(streamingSvg.includes("figure pending"));

    const partialInList = "- 第一步：\n\n  ```plot\n  {\"functions\":[{\"expr\":\"tan(x)";
    const streamingInList = renderMarkdown(partialInList, true);
    assert.ok(streamingInList.includes("figure pending"));
    assert.ok(!streamingInList.includes("plot-error"));

    const partialIndented = "示意图：\n\n```svg\n<svg viewBox=\"0 0 100 100\">\n  ";
    const streamingIndented = renderMarkdown(partialIndented, true);
    assert.ok(streamingIndented.includes("figure pending"));
    assert.ok(!streamingIndented.includes("plot-error"));

    const closed = '看下图像：\n\n```plot\n{"functions":[{"expr":"sin(x)"}]}\n```';
    const closedHtml = renderMarkdown(closed, true);
    assert.ok(closedHtml.includes('<figure class="chart">'));
    assert.ok(closedHtml.includes("<svg"));
  });

  it("preserves normal code blocks, KaTeX, and link host annotations", () => {
    const doc = [
      "公式 $x^2 + 1$",
      "",
      "[官方文档](https://example.com/docs)",
      "",
      "```ts",
      "const a = 1;",
      "```",
    ].join("\n");
    const html = renderMarkdown(doc, false);
    assert.ok(html.includes("katex"));
    assert.ok(html.includes("(example.com)"));
    assert.ok(html.includes("<pre><code"));
    assert.ok(html.includes("const a = 1;"));
    assert.ok(html.includes('</code><button type="button" class="code-copy-btn">'));
  });
});

describe("chat file capsules", () => {
  it("keeps attachment preview contents out of the display even when a preview contains its own closing tag", () => {
    const source = [
      "请看这两份文件",
      "",
      "[附件：报告（初稿）.txt（38 B），路径：/tmp/报告 [初稿].txt]",
      '<file name="报告（初稿）.txt">',
      "private preview",
      "</file>",
      "still part of the preview",
      "</file>",
      "",
      "[附件：总结.pdf（2.0 KB），路径：C:\\我的文档\\总结.pdf]",
    ].join("\n");
    assert.deepEqual(parseChatMessage(source), {
      text: "请看这两份文件",
      files: [
        { name: "报告（初稿）.txt", size: "38 B", path: "/tmp/报告 [初稿].txt" },
        { name: "总结.pdf", size: "2.0 KB", path: "C:\\我的文档\\总结.pdf" },
      ],
    });
  });

  it("extracts output links and paths while preserving fenced examples and web links", () => {
    const source = [
      "生成了 [报告.pdf](</tmp/我的报告 (2).pdf>)，并保存了 `C:\\Export\\结果.csv`。",
      "[文档](https://example.com/report.pdf)",
      "",
      "```md",
      "[示例](/tmp/example.pdf)",
      "```",
    ].join("\n");
    const { text, files } = parseChatMessage(source, true);
    assert.deepEqual(files, [
      { name: "报告.pdf", path: "/tmp/我的报告 (2).pdf" },
      { name: "结果.csv", path: "C:\\Export\\结果.csv" },
    ]);
    assert.ok(text.includes("生成了 报告.pdf，并保存了 结果.csv。"));
    assert.ok(text.includes("[文档](https://example.com/report.pdf)"));
    assert.ok(text.includes("```md\n[示例](/tmp/example.pdf)\n```"));
  });
});
