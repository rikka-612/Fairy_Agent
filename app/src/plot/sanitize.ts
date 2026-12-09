/**
 * Strict SVG sanitizer for inline model-generated diagrams.
 * Parses as XML (image/svg+xml), enforces element & attribute whitelists,
 * blocks all scripts / event handlers / external URLs / style attributes,
 * prefixes all IDs to prevent cross-chart collisions, and makes sizing responsive.
 */

import { escapeXml } from "./render";

const MAX_SVG_LEN = 65_536;
const MAX_NODES = 600;

const ALLOWED_ELEMENTS = new Set([
  "svg",
  "g",
  "path",
  "rect",
  "circle",
  "ellipse",
  "line",
  "polyline",
  "polygon",
  "text",
  "tspan",
  "defs",
  "marker",
  "linearGradient",
  "radialGradient",
  "stop",
  "title",
  "desc",
  "clipPath",
]);

const ALLOWED_ATTRS = new Set([
  "d",
  "x",
  "y",
  "x1",
  "y1",
  "x2",
  "y2",
  "cx",
  "cy",
  "r",
  "rx",
  "ry",
  "dx",
  "dy",
  "width",
  "height",
  "points",
  "viewBox",
  "transform",
  "fill",
  "stroke",
  "stroke-width",
  "stroke-dasharray",
  "stroke-dashoffset",
  "stroke-linecap",
  "stroke-linejoin",
  "opacity",
  "fill-opacity",
  "stroke-opacity",
  "stop-opacity",
  "font-size",
  "font-family",
  "font-weight",
  "text-anchor",
  "dominant-baseline",
  "letter-spacing",
  "marker-start",
  "marker-end",
  "marker-mid",
  "clip-path",
  "id",
  "offset",
  "stop-color",
  "gradientUnits",
  "gradientTransform",
  "refX",
  "refY",
  "orient",
  "markerWidth",
  "markerHeight",
  "markerUnits",
  "preserveAspectRatio",
  "class",
  "role",
  "font-style",
  "baseline-shift",
  "alignment-baseline",
]);

/**
 * Classes of the diagram design system (App.css, `.md figure.chart svg`): the model
 * names one, the app decides colour, type and dark mode. Anything else is dropped.
 */
const RAMPS = ["gray", "blue", "teal", "green", "amber", "coral", "pink", "purple", "red"];
const ALLOWED_CLASSES = new Set(["t", "ts", "th", "box", "arr", "leader", ...RAMPS.map((r) => `c-${r}`)]);

/** Design width diagrams are drawn for: shown 1:1 when there is room, scaled down otherwise. */
const DESIGN_WIDTH = 480;

const LOCAL_URL_RE = /^\s*url\(\s*#([A-Za-z_][\w-]*)\s*\)\s*$/i;
const FORBIDDEN_SCHEME_RE = /\b(?:https?|data|javascript|vbscript|file)\s*:/i;

let svgSeq = 0;

function errorBox(message: string, raw: string): string {
  return `<div class="plot-error"><div class="plot-error-msg">SVG 渲染失败：${escapeXml(message)}</div><pre><code>${escapeXml(raw)}</code></pre></div>`;
}

function parseLength(v: string | null): number | null {
  if (!v) return null;
  const m = v.trim().match(/^(\d+(?:\.\d+)?)(?:px)?$/i);
  if (!m) return null;
  const n = Number(m[1]);
  return Number.isFinite(n) && n > 0 ? n : null;
}

/** Add default SVG namespace if the opening <svg ...> tag omits it. */
function ensureSvgXmlns(src: string): string {
  const trimmed = src.trim();
  const m = trimmed.match(/^<svg(\s[^>]*)?>/i);
  if (!m) return trimmed;
  const tag = m[0];
  if (/\bxmlns\s*=/.test(tag)) return trimmed;
  const injected = tag.replace(/^<svg/i, '<svg xmlns="http://www.w3.org/2000/svg"');
  return injected + trimmed.slice(tag.length);
}

/**
 * The built-in arrowhead: a diagram that points at `url(#arrow)` without defining it
 * gets one, drawn in the colour of the line it ends (`context-stroke`, see App.css).
 * Returns the markup to add, or "" (a plain walk, so it runs on any DOM).
 */
function arrowDefs(root: Element, prefix: string): string {
  const id = `${prefix}arrow`;
  const ref = `url(#${id})`;
  let used = false;
  let defined = false;
  const walk = (el: Element) => {
    if (el.getAttribute("id") === id) defined = true;
    if (["marker-end", "marker-start", "marker-mid"].some((a) => el.getAttribute(a) === ref)) used = true;
    for (const c of Array.from(el.childNodes)) if (c.nodeType === 1) walk(c as Element);
  };
  walk(root);
  if (!used || defined) return "";
  return (
    `<defs><marker id="${id}" viewBox="0 0 10 10" refX="8" refY="5" markerWidth="6" markerHeight="6" orient="auto-start-reverse">` +
    `<path class="arrowhead" d="M2 1L8 5L2 9" fill="none" stroke-width="1.5" stroke-linecap="round" stroke-linejoin="round"/>` +
    `</marker></defs>`
  );
}

export function sanitizeSvg(src: string): string {
  if (typeof src !== "string" || !src.trim()) {
    return errorBox("SVG 内容为空", src ?? "");
  }
  if (src.length > MAX_SVG_LEN) {
    return errorBox(`SVG 内容过大（超过 ${MAX_SVG_LEN} 字符）`, src.slice(0, 500) + "…");
  }

  let doc: Document;
  try {
    const parser = new DOMParser();
    doc = parser.parseFromString(ensureSvgXmlns(src), "image/svg+xml");
  } catch (err) {
    return errorBox(err instanceof Error ? err.message : "XML 解析异常", src);
  }

  // Check for XML parser errors (browsers & happy-dom/jsdom expose <parsererror>)
  if (doc.getElementsByTagName("parsererror").length > 0) {
    return errorBox("SVG XML 语法错误", src);
  }

  const root = doc.documentElement;
  if (!root || root.localName !== "svg") {
    return errorBox("根节点必须是 <svg>", src);
  }

  const prefix = `svg${++svgSeq}-`;
  let nodeCount = 0;

  function cleanNode(el: Element, isRoot: boolean): boolean {
    nodeCount++;
    if (nodeCount > MAX_NODES) {
      throw new Error(`SVG 节点数量超过上限（${MAX_NODES}）`);
    }

    if (!ALLOWED_ELEMENTS.has(el.localName)) {
      return false;
    }

    // Snapshot attributes because we mutate during iteration
    const attrs = Array.from(el.attributes);
    for (const attr of attrs) {
      const name = attr.name;
      const lower = name.toLowerCase();

      // Keep root xmlns="http://www.w3.org/2000/svg" only
      if (isRoot && name === "xmlns") {
        if (attr.value !== "http://www.w3.org/2000/svg") {
          el.setAttribute("xmlns", "http://www.w3.org/2000/svg");
        }
        continue;
      }

      // Drop all event handlers, href/xlink:href, style, class, XMLNS aliases, unknown attrs
      if (
        lower.startsWith("on") ||
        lower === "style" ||
        lower === "href" ||
        lower.endsWith(":href") ||
        lower.startsWith("xmlns:") ||
        !ALLOWED_ATTRS.has(name)
      ) {
        el.removeAttribute(name);
        continue;
      }

      const val = attr.value;
      if (name === "class") {
        const kept = val.split(/\s+/).filter((c) => ALLOWED_CLASSES.has(c));
        if (kept.length) el.setAttribute("class", kept.join(" "));
        else el.removeAttribute("class");
        continue;
      }
      if (name === "role" && val !== "img") {
        el.removeAttribute(name);
        continue;
      }
      if (FORBIDDEN_SCHEME_RE.test(val)) {
        el.removeAttribute(name);
        continue;
      }

      if (/url\s*\(/i.test(val)) {
        const m = val.match(LOCAL_URL_RE);
        if (!m) {
          el.removeAttribute(name);
          continue;
        }
        el.setAttribute(name, `url(#${prefix}${m[1]})`);
        continue;
      }

      if (name === "id") {
        const cleanId = val.trim();
        if (/^[A-Za-z_][\w-]*$/.test(cleanId)) {
          el.setAttribute("id", `${prefix}${cleanId}`);
        } else {
          el.removeAttribute("id");
        }
      }
    }

    // Recursively clean children
    const children = Array.from(el.childNodes);
    for (const child of children) {
      if (child.nodeType === 1 /* ELEMENT_NODE */) {
        if (!cleanNode(child as Element, false)) {
          el.removeChild(child);
        }
      } else if (child.nodeType === 3 /* TEXT_NODE */) {
        // Text nodes are safe (only meaningful inside <text>, <tspan>, <title>, <desc>)
      } else {
        // Remove comments, processing instructions, CDATA, etc.
        el.removeChild(child);
      }
    }

    return true;
  }

  // Capture root width/height before removing them for responsive scaling
  const origW = parseLength(root.getAttribute("width"));
  const origH = parseLength(root.getAttribute("height"));

  try {
    cleanNode(root, true);
  } catch (err) {
    return errorBox(err instanceof Error ? err.message : "SVG 清洗失败", src);
  }

  if (!root.getAttribute("viewBox")) {
    const w = origW ?? DESIGN_WIDTH;
    const h = origH ?? 300;
    root.setAttribute("viewBox", `0 0 ${w} ${h}`);
  }
  root.removeAttribute("width");
  root.removeAttribute("height");
  const arrow = arrowDefs(root, prefix);
  // Drawn in CSS pixels: 1:1 up to its own width (text stays at its design size),
  // scaled down when the message is narrower. Never stretched up.
  const vb = (root.getAttribute("viewBox") ?? "").trim().split(/[\s,]+/).map(Number);
  if (vb.length === 4 && vb.every(Number.isFinite) && vb[2] > 0 && vb[3] > 0) {
    root.setAttribute("width", String(vb[2]));
    root.setAttribute("height", String(vb[3]));
  }
  root.setAttribute("class", "fig");

  try {
    const out = new XMLSerializer().serializeToString(root);
    return arrow ? out.replace(/^(<svg\b[^>]*?)(\/?)>/, (_, open: string, selfClose: string) => (selfClose ? `${open}>${arrow}</svg>` : `${open}>${arrow}`)) : out;
  } catch (err) {
    return errorBox(err instanceof Error ? err.message : "SVG 序列化失败", src);
  }
}
