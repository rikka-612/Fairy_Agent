import MarkdownIt from "markdown-it";
import type { Token } from "markdown-it";
import texmath from "markdown-it-texmath";
import katex from "katex";
import { renderPlot } from "./plot/render";
import { sanitizeSvg } from "./plot/sanitize";

export const md = new MarkdownIt({ linkify: true, breaks: true }).use(texmath, {
  engine: katex,
  delimiters: "dollars",
  katexOptions: { throwOnError: false },
});
// Model output can be steered by what it read (web pages, files, later email), so it
// must not make the panel load anything by itself: an image `![](https://x/?d=…)`
// would send data out the moment it renders. Images stay as plain text.
md.disable("image");

/** The host of an http(s) URL, or null. */
export const hostOf = (href: string) => {
  try {
    const u = new URL(href);
    return u.protocol === "http:" || u.protocol === "https:" ? u.host : null;
  } catch {
    return null;
  }
};

// Links: only http(s) and mailto are kept; each shows its real host after the text
// when the text does not already say it ("[官方通知](https://evil.example)" →
// "官方通知 (evil.example)"). Clicks open in the system browser (see `Markdown`).
md.core.ruler.push("link_host", (state) => {
  for (const block of state.tokens) {
    const ch = block.children;
    if (block.type !== "inline" || !ch) continue;
    for (let i = 0; i < ch.length; i++) {
      if (ch[i].type !== "link_open") continue;
      const href = String(ch[i].attrGet("href") ?? "");
      const host = hostOf(href);
      if (!host && !href.startsWith("mailto:")) {
        ch[i].attrSet("href", "#");
        ch[i].attrSet("data-blocked", "");
      }
      ch[i].attrSet("title", href);
      let j = i + 1;
      let text = "";
      while (j < ch.length && ch[j].type !== "link_close") text += ch[j++].content;
      if (host && j < ch.length && !text.toLowerCase().includes(host.toLowerCase())) {
        const t = new state.Token("html_inline", "", 0);
        t.content = `<span class="link-host"> (${md.utils.escapeHtml(host)})</span>`;
        ch.splice(j, 0, t);
      }
    }
  }
});

const CHART_CACHE_LIMIT = 50;
const chartCache = new Map<string, string>();

function cachedChart(key: string, render: () => string): string {
  const hit = chartCache.get(key);
  if (hit !== undefined) {
    chartCache.delete(key);
    chartCache.set(key, hit);
    return hit;
  }
  const html = render();
  chartCache.set(key, html);
  if (chartCache.size > CHART_CACHE_LIMIT) {
    const oldest = chartCache.keys().next().value;
    if (oldest !== undefined) chartCache.delete(oldest);
  }
  return html;
}

function wrapFigure(rendered: string, raw: string): string {
  if (rendered.startsWith('<div class="plot-error"')) return rendered;
  return (
    `<figure class="chart">` +
    `<div class="chart-canvas">${rendered}</div>` +
    `<details class="chart-src"><summary>查看源码</summary><pre><code>${md.utils.escapeHtml(raw.trimEnd())}</code></pre></details>` +
    `</figure>`
  );
}

interface RenderEnv {
  streaming?: boolean;
  src?: string;
}

function isUnclosedTrailingFence(tokens: Token[], idx: number, env: RenderEnv | undefined): boolean {
  if (!env?.streaming) return false;
  // Allow only container close tokens (e.g. list_item_close, blockquote_close) after this fence
  for (let k = idx + 1; k < tokens.length; k++) {
    if (tokens[k].nesting !== -1) return false;
  }
  const src = env.src;
  const t = tokens[idx];
  if (typeof src !== "string" || !t.map) return false;

  const normalized = src.replace(/\r\n?/g, "\n");
  const lines = normalized.split("\n");
  // Ignore trailing whitespace-only lines (e.g. indentation of the next line mid-stream),
  // which markdown-it excludes from t.map[1].
  let endLine = lines.length;
  while (endLine > 0 && lines[endLine - 1].trim() === "") endLine--;
  if (t.map[1] < endLine) return false;
  // Only the opening fence line exists so far
  if (t.map[1] <= t.map[0] + 1) return true;

  const markerChar = t.markup[0] || "`";
  const markerLen = t.markup.length || 3;
  // Strip optional blockquote '>' prefixes and indentation before checking for a closing fence
  const lastLine = (lines[t.map[1] - 1] ?? "").replace(/^[\s>]+/, "").trim();
  const closingRe = new RegExp(`^\\${markerChar}{${markerLen},}$`);
  return !closingRe.test(lastLine);
}

const defaultFence = md.renderer.rules.fence;
md.renderer.rules.fence = (tokens, idx, opts, env, self) => {
  const t = tokens[idx];
  const lang = t.info.trim().split(/\s+/)[0]?.toLowerCase();
  if (lang === "plot" || lang === "svg") {
    if (isUnclosedTrailingFence(tokens, idx, env as RenderEnv | undefined)) {
      return `<div class="figure pending">正在画图…</div>`;
    }
    const key = `${lang}:${t.content}`;
    return cachedChart(key, () =>
      wrapFigure(lang === "plot" ? renderPlot(t.content) : sanitizeSvg(t.content), t.content),
    );
  }
  return defaultFence ? defaultFence(tokens, idx, opts, env, self) : self.renderToken(tokens, idx, opts);
};

export function renderMarkdown(text: string, streaming = false): string {
  return md.render(text, { streaming, src: text });
}
