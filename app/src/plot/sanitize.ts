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
]);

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
    const w = origW ?? 480;
    const h = origH ?? 300;
    root.setAttribute("viewBox", `0 0 ${w} ${h}`);
  }
  root.removeAttribute("width");
  root.removeAttribute("height");

  try {
    return new XMLSerializer().serializeToString(root);
  } catch (err) {
    return errorBox(err instanceof Error ? err.message : "SVG 序列化失败", src);
  }
}
