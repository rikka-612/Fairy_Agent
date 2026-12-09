/**
 * Layout fixes for model-drawn ```svg diagrams, run on the live DOM after a render
 * (they need real text measurements).
 *
 * - A label wider than its box (the model guessed widths, CJK runs wider than it
 *   thinks) is shrunk to fit, down to 10px, instead of spilling over the border.
 */

const MIN_FONT = 10;
const PAD = 6;

export function fitFigures(root: HTMLElement | null) {
  if (!root) return;
  for (const svg of Array.from(root.querySelectorAll<SVGSVGElement>("svg.fig:not([data-fit])"))) {
    svg.setAttribute("data-fit", "");
    try {
      fitLabels(svg);
    } catch {
      // Measuring can fail on a detached or hidden figure; it then stays as drawn.
    }
  }
}

/** Each group holding one box and its labels: shrink a label that doesn't fit the box. */
function fitLabels(svg: SVGSVGElement) {
  for (const group of Array.from(svg.querySelectorAll("g"))) {
    const shapes = Array.from(group.children).filter((c) => c.localName === "rect") as SVGRectElement[];
    if (shapes.length !== 1) continue;
    const box = shapes[0].getBBox();
    if (!(box.width > 0)) continue;
    for (const text of Array.from(group.children).filter((c) => c.localName === "text") as SVGTextElement[]) {
      const width = text.getBBox().width;
      const room = box.width - 2 * PAD;
      if (!(width > room) || room <= 0) continue;
      const size = parseFloat(getComputedStyle(text).fontSize) || 14;
      const fitted = Math.max(MIN_FONT, Math.floor(((size * room) / width) * 10) / 10);
      text.style.fontSize = `${fitted}px`;
    }
  }
}

/** Presentation properties a standalone copy of a figure needs written out. */
const BAKED = ["fill", "stroke", "stroke-width", "stroke-dasharray", "stroke-linecap", "stroke-linejoin", "font-size", "font-weight", "opacity"];

/**
 * For an exported copy (`clone`, a deep clone of `svg`): the design-system classes
 * live in Fairy's stylesheet, which a standalone image can't see, so write each
 * element's computed look onto the copy.
 */
export function bakeFigureStyles(svg: SVGSVGElement, clone: SVGSVGElement) {
  if (!svg.classList.contains("fig")) return;
  const from = Array.from(svg.querySelectorAll("*"));
  const to = Array.from(clone.querySelectorAll("*"));
  if (from.length !== to.length) return;
  const line = getComputedStyle(svg).getPropertyValue("--fig-line").trim();
  from.forEach((el, i) => {
    const target = to[i];
    if (!(el instanceof SVGElement) || ["defs", "marker", "title", "desc"].includes(el.localName)) return;
    // Inside a marker only the arrowhead itself.
    if (el.closest("marker") && el.localName !== "path") return;
    const style = getComputedStyle(el);
    for (const prop of BAKED) {
      let value = style.getPropertyValue(prop).trim();
      if (!value) continue;
      if (value.startsWith("context-") || value.startsWith("var(")) value = line || "currentColor";
      target.setAttribute(prop, value);
    }
    target.removeAttribute("class");
  });
}
