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

// Markdown-it splits GFM table cells on `|` before texmath parses `$...$`, so
// absolute values like `$|E|^{-1/4}$` or `$\ln(1/|E|)$` inside a table cell get
// chopped in half. Escape unescaped `|` inside `$...$` on table rows so the table
// parser keeps the cell intact and unescapes `\|` back to `|` for KaTeX.
const TABLE_DELIM_RE = /^\s*\|?\s*:?-{1,}:?\s*(?:\|\s*:?-{1,}:?\s*)+\|?\s*$/;

function escapePipesInTableRow(line: string): string {
  if (!line.includes("$") || !line.includes("|")) return line;
  let out = "";
  let i = 0;
  const n = line.length;
  while (i < n) {
    // Skip inline code spans untouched.
    if (line[i] === "`") {
      let ticks = 0;
      while (i + ticks < n && line[i + ticks] === "`") ticks++;
      const close = line.indexOf("`".repeat(ticks), i + ticks);
      if (close !== -1) {
        out += line.slice(i, close + ticks);
        i = close + ticks;
        continue;
      }
    }
    // Check for unescaped `$` or `$$` math delimiter.
    if (line[i] === "$" && (i === 0 || line[i - 1] !== "\\")) {
      const dbl = i + 1 < n && line[i + 1] === "$";
      const delimLen = dbl ? 2 : 1;
      let j = i + delimLen;
      let found = -1;
      while (j < n) {
        if (line[j] === "\\") {
          j += 2;
          continue;
        }
        if (line[j] === "$") {
          if (dbl) {
            if (j + 1 < n && line[j + 1] === "$") {
              found = j;
              break;
            }
          } else {
            found = j;
            break;
          }
        }
        j++;
      }
      if (found !== -1) {
        const inner = line.slice(i + delimLen, found);
        // Replace `|` with `\|` (and `\|` for LaTeX norm with `\Vert ` so
        // markdown-it's `\\|` -> `|` unescaping doesn't collapse `\|` into `|`).
        let fixed = "";
        for (let k = 0; k < inner.length; k++) {
          if (inner[k] === "\\" && k + 1 < inner.length && inner[k + 1] === "|") {
            fixed += "\\Vert ";
            k++;
          } else if (inner[k] === "|") {
            fixed += "\\|";
          } else {
            fixed += inner[k];
          }
        }
        const delim = dbl ? "$$" : "$";
        out += delim + fixed + delim;
        i = found + delimLen;
        continue;
      }
    }
    out += line[i++];
  }
  return out;
}

export function escapeTableMathPipes(src: string): string {
  if (!src.includes("$") || !src.includes("|")) return src;
  const lines = src.split("\n");
  let inFence: { ch: string; len: number } | null = null;
  let inTable = false;
  for (let i = 0; i < lines.length; i++) {
    const raw = lines[i];
    const trimmed = raw.trimStart();
    const fenceMatch = trimmed.match(/^(`{3,}|~{3,})/);
    if (fenceMatch) {
      const m = fenceMatch[1];
      if (!inFence) inFence = { ch: m[0], len: m.length };
      else if (m[0] === inFence.ch && m.length >= inFence.len && trimmed.slice(m.length).trim() === "") inFence = null;
      inTable = false;
      continue;
    }
    if (inFence) continue;
    if (!inTable) {
      if (raw.includes("|") && i + 1 < lines.length && TABLE_DELIM_RE.test(lines[i + 1])) {
        lines[i] = escapePipesInTableRow(raw);
        inTable = true;
        i++; // skip delimiter line
      }
    } else if (raw.trim() === "" || !raw.includes("|")) {
      inTable = false;
    } else {
      lines[i] = escapePipesInTableRow(raw);
    }
  }
  return lines.join("\n");
}

md.core.ruler.before("block", "escape_table_math_pipes", (state) => {
  state.src = escapeTableMathPipes(state.src);
});
// Model output can be steered by what it read (web pages, files, later email), so it
// must not make the panel load anything by itself: an image `![](https://x/?d=…)`
// would send data out the moment it renders. Images stay as plain text.
md.disable("image");

export type ChatFile = { name: string; path: string; size?: string };

export type ChecklistItem = { id: string; text: string; done: boolean; note?: string };
export type Checklist = { title: string; items: ChecklistItem[] };
export type Draft = { kind: "email" | "message" | "note"; title: string; to?: string; subject?: string; body: string };
type Deliverable = { kind: "checklist"; data: Checklist; index: number } | { kind: "draft"; data: Draft } | { kind: "figure" };

const isRecord = (value: unknown): value is Record<string, unknown> =>
  typeof value === "object" && value !== null && !Array.isArray(value);

const hasText = (value: unknown): value is string => typeof value === "string" && value.trim() !== "";
const optionalText = (value: unknown): value is string | undefined => value === undefined || typeof value === "string";

function parseCard(lang: "checklist" | "draft", source: string, index: number): Deliverable | null {
  let value: unknown;
  try {
    value = JSON.parse(source);
  } catch {
    return null;
  }
  if (!isRecord(value) || !hasText(value.title)) return null;

  if (lang === "draft") {
    const { kind, title, to, subject, body } = value;
    if (kind !== "email" && kind !== "message" && kind !== "note") return null;
    if (!optionalText(to) || !optionalText(subject) || typeof body !== "string") return null;
    return { kind: "draft", data: { kind, title, to, subject, body } };
  }

  if (!Array.isArray(value.items)) return null;
  const items: ChecklistItem[] = [];
  const ids = new Set<string>();
  for (const item of value.items as unknown[]) {
    if (!isRecord(item)) return null;
    const { id, text, done, note } = item;
    if (!hasText(id) || ids.has(id) || !hasText(text) || typeof done !== "boolean" || !optionalText(note)) return null;
    items.push({ id, text, done, note });
    ids.add(id);
  }
  return { kind: "checklist", data: { title: value.title, items }, index };
}

// Chat uploads append each optional preview immediately after its attachment header.
const attachment = /\[附件：([^\r\n]+?)（([^（）\r\n]+)），路径：((?:\[[^\]\r\n]*\]|[^\]\r\n])+?)\](?:[ \t]*(?:\r?\n)?<file name="[^\r\n]*?">(?:[\s\S]*?<\/file>(?=\s*(?:\[附件：|$))|[\s\S]*?<\/file>))?/g;
const localMention = /\[([^\[\]\r\n]+)\]\((?:<([^>\r\n]+)>|((?:\([^\r\n()]*\)|[^\s()])+))\)|(\x60+)([^\x60\r\n]+)\4/g;

function localPath(target: string): string | null {
  if (target.startsWith("file://")) {
    try {
      const url = new URL(target);
      if (url.host || url.search || url.hash) return null;
      target = decodeURIComponent(url.pathname).replace(/^\/(?=[A-Za-z]:\/)/, "");
    } catch {
      return null;
    }
  }
  return /^(?:\/(?!\/)|[A-Za-z]:[\\/]|\\\\)/.test(target) && !/[\\/]$/.test(target) ? target : null;
}

/** Pull file references out of chat text while leaving literal Markdown blocks intact. */
export function parseChatMessage(source: string, output = false): { text: string; files: ChatFile[] } {
  const files = new Map<string, ChatFile>();
  const extract = (text: string) => {
    const clean = text.replace(attachment, (_, name: string, size: string, path: string) => {
      files.set(path, { name, size, path });
      return "";
    });
    if (!output) return clean;
    return clean.replace(localMention, (match, label: string | undefined, angle: string | undefined, link: string | undefined, _ticks: string | undefined, code: string | undefined) => {
      const path = localPath(angle ?? link ?? code ?? "");
      if (!path) return match;
      const filename = path.split(/[\\/]/).pop() || path;
      if (code && !/\.[\p{L}\p{N}_-]+$/u.test(filename)) return match;
      if (!files.has(path)) files.set(path, { name: label ?? filename, path });
      return label ?? filename;
    });
  };

  if (!output) return { text: extract(source).trim(), files: [...files.values()] };
  const hasPathMarkup = (source.includes("/") || source.includes("\\")) && (source.includes("](") || source.includes("`"));
  if (!source.includes("[附件：") && !hasPathMarkup) return { text: source, files: [] };
  const lines = source.replace(/\r\n?/g, "\n").split("\n");
  const sections: string[] = [];
  let from = 0;
  for (const token of md.parse(source, {})) {
    if ((token.type !== "fence" && token.type !== "code_block") || !token.map) continue;
    const [start, end] = token.map;
    if (from < start) sections.push(extract(lines.slice(from, start).join("\n")));
    sections.push(lines.slice(start, end).join("\n"));
    from = end;
  }
  sections.push(extract(lines.slice(from).join("\n")));
  return { text: files.size ? sections.join("\n").trim() : source, files: [...files.values()] };
}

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

const codeCopy = '<button type="button" class="code-copy-btn"><span>复制</span><span>已复制</span></button>';

function withCodeCopy(html: string): string {
  return html.replace("</code></pre>", "</code>" + codeCopy + "</pre>");
}

function wrapFigure(rendered: string, raw: string, actions: string): string {
  return (
    '<figure class="chart md-figure">' +
    `<div class="chart-canvas">${rendered}</div>` +
    actions +
    '<details class="chart-src"><summary>查看源码</summary>' +
    withCodeCopy(`<pre><code>${md.utils.escapeHtml(raw.trimEnd())}</code></pre>`) +
    "</details>" +
    `</figure>`
  );
}

interface RenderEnv extends Record<PropertyKey, unknown> {
  streaming?: boolean;
  src?: string;
  deliverables?: Deliverable[];
  checklistCount?: number;
}

function deliverableSlot(env: RenderEnv, deliverable: Deliverable): string {
  if (!env.deliverables) return "";
  const index = env.deliverables.push(deliverable) - 1;
  return `<div data-deliverable="${index}"></div>\n`;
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
const defaultCodeBlock = md.renderer.rules.code_block;
md.renderer.rules.code_block = (tokens, idx, opts, env, self) =>
  withCodeCopy(defaultCodeBlock!(tokens, idx, opts, env, self));

md.renderer.rules.fence = (tokens, idx, opts, rendererEnv, self) => {
  const env = rendererEnv as RenderEnv | undefined;
  const t = tokens[idx];
  const lang = t.info.trim().split(/\s+/)[0]?.toLowerCase();
  if (lang === "plot" || lang === "svg") {
    if (isUnclosedTrailingFence(tokens, idx, env)) {
      return '<div class="figure pending" role="status">正在画图…</div>\n';
    }
    const key = `${lang}:${t.content}`;
    const rendered = cachedChart(key, () => lang === "plot" ? renderPlot(t.content) : sanitizeSvg(t.content));
    if (rendered.startsWith('<div class="plot-error"')) return rendered;
    return wrapFigure(rendered, t.content, env ? deliverableSlot(env, { kind: "figure" }) : "");
  }
  if (lang === "checklist" || lang === "draft") {
    if (isUnclosedTrailingFence(tokens, idx, env)) {
      const label = lang === "checklist" ? "正在整理清单…" : "正在起草…";
      return `<div class="figure pending" role="status">${label}</div>\n`;
    }
    if (env?.deliverables) {
      const card = parseCard(lang, t.content, env.checklistCount ?? 0);
      if (card) {
        if (card.kind === "checklist") env.checklistCount = card.index + 1;
        return deliverableSlot(env, card);
      }
    }
  }
  return withCodeCopy(defaultFence!(tokens, idx, opts, rendererEnv, self));
};

export function renderMarkdown(text: string, streaming = false): string {
  return md.render(text, { streaming, src: text });
}

export function renderChatMarkdown(text: string, streaming = false) {
  const deliverables: Deliverable[] = [];
  const env: RenderEnv = { streaming, src: text, deliverables };
  return { html: md.render(text, env), deliverables };
}

export type ExtractedChecklist = { data: Checklist; index: number };

/** Extract checklist cards from a message using the exact same parser & index rules as renderChatMarkdown. */
export function extractChecklists(source: string): ExtractedChecklist[] {
  if (!source.includes("checklist")) return [];
  const results: ExtractedChecklist[] = [];
  for (const token of md.parse(source, {})) {
    if (token.type !== "fence") continue;
    const lang = token.info.trim().split(/\s+/)[0]?.toLowerCase();
    if (lang !== "checklist") continue;
    const card = parseCard("checklist", token.content, results.length);
    if (card && card.kind === "checklist") {
      results.push({ data: card.data, index: card.index });
    }
  }
  return results;
}
