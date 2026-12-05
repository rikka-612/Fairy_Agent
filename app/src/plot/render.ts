/**
 * Function plot renderer: parses a JSON plot spec, samples expressions safely,
 * and outputs a self-contained responsive SVG string (zero network requests).
 */

import { compileExpr, ExprError } from "./expr";

const VIEW_W = 480;
const VIEW_H = 300;
const MAX_FUNCTIONS = 6;
const MAX_POINTS = 24;
const SAMPLES = 400;

const PALETTE = [
  "var(--chart-1, #3a56f0)",
  "var(--chart-2, #e5534b)",
  "var(--chart-3, #2da44e)",
  "var(--chart-4, #d97706)",
  "var(--chart-5, #8b5cf6)",
  "var(--chart-6, #0891b2)",
];

let clipSeq = 0;

interface FunctionEntry {
  expr?: string;
  param?: [string, string];
  t?: [number, number];
  label?: string;
}

interface PointEntry {
  x: number;
  y: number;
  label?: string;
}

interface PlotSpec {
  title?: string;
  x?: [number, number];
  y?: [number, number];
  functions?: FunctionEntry[];
  param?: [string, string];
  t?: [number, number];
  points?: PointEntry[];
}

export function escapeXml(s: string): string {
  return s
    .replace(/&/g, "&amp;")
    .replace(/</g, "&lt;")
    .replace(/>/g, "&gt;")
    .replace(/"/g, "&quot;")
    .replace(/'/g, "&#39;");
}

function errorBox(message: string, raw: string): string {
  return `<div class="plot-error"><div class="plot-error-msg">画图失败：${escapeXml(message)}</div><pre><code>${escapeXml(raw)}</code></pre></div>`;
}

function isRange(v: unknown): v is [number, number] {
  return (
    Array.isArray(v) &&
    v.length === 2 &&
    typeof v[0] === "number" &&
    typeof v[1] === "number" &&
    Number.isFinite(v[0]) &&
    Number.isFinite(v[1]) &&
    v[1] > v[0]
  );
}

/** Generate 5–8 human-friendly tick values using 1 / 2 / 5 × 10^n steps. */
function niceTicks(min: number, max: number, targetCount = 6): number[] {
  const span = max - min;
  if (!Number.isFinite(span) || span <= 0) return [min];
  const rawStep = span / targetCount;
  const pow10 = Math.pow(10, Math.floor(Math.log10(rawStep)));
  const norm = rawStep / pow10;
  let niceNorm: number;
  if (norm <= 1.5) niceNorm = 1;
  else if (norm <= 3) niceNorm = 2;
  else if (norm <= 7) niceNorm = 5;
  else niceNorm = 10;
  const step = niceNorm * pow10;

  const first = Math.ceil(min / step - 1e-9) * step;
  const ticks: number[] = [];
  for (let v = first; v <= max + step * 1e-9 && ticks.length < 16; v += step) {
    // Eliminate -0 and floating point dust like 0.30000000000000004
    const clean = Math.abs(v) < step * 1e-9 ? 0 : Number(v.toPrecision(10));
    ticks.push(clean);
  }
  return ticks;
}

function formatTick(v: number): string {
  if (v === 0) return "0";
  const abs = Math.abs(v);
  if (abs >= 1e5 || (abs > 0 && abs < 1e-3)) {
    return v.toExponential(1).replace(/\.0e/, "e");
  }
  return String(Number(v.toPrecision(5)));
}

/** Compute robust [min, max] from sampled finite values using 2%–98% quantiles + margin. */
function autoRange(values: number[], extra: number[] = []): [number, number] {
  const finite = values.filter(Number.isFinite).sort((a, b) => a - b);
  let lo: number;
  let hi: number;
  if (finite.length === 0) {
    lo = -1;
    hi = 1;
  } else if (finite.length < 10) {
    lo = finite[0];
    hi = finite[finite.length - 1];
  } else {
    const iLo = Math.floor((finite.length - 1) * 0.02);
    const iHi = Math.ceil((finite.length - 1) * 0.98);
    lo = finite[iLo];
    hi = finite[iHi];
  }

  for (const v of extra) {
    if (Number.isFinite(v)) {
      if (v < lo) lo = v;
      if (v > hi) hi = v;
    }
  }

  if (hi - lo < 1e-9) {
    const pad = Math.abs(lo) > 1 ? Math.abs(lo) * 0.2 : 1;
    return [lo - pad, hi + pad];
  }
  const margin = (hi - lo) * 0.1;
  return [lo - margin, hi + margin];
}

interface SampledSeries {
  points: Array<[number, number]>;
  label?: string;
  color: string;
  parametric: boolean;
}

function fmtCoord(n: number): string {
  return n.toFixed(2);
}

export function renderPlot(json: string): string {
  let spec: PlotSpec;
  try {
    const parsed = JSON.parse(json);
    if (!parsed || typeof parsed !== "object" || Array.isArray(parsed)) {
      return errorBox("JSON 根节点必须是对象", json);
    }
    spec = parsed as PlotSpec;
  } catch (err) {
    return errorBox(err instanceof Error ? err.message : "JSON 解析失败", json);
  }

  try {
    const rawFuncs: FunctionEntry[] = [];
    if (Array.isArray(spec.functions)) {
      for (const f of spec.functions) {
        if (f && typeof f === "object") rawFuncs.push(f);
      }
    }
    if (spec.param && Array.isArray(spec.param)) {
      rawFuncs.push({ param: spec.param, t: spec.t });
    }

    const rawPoints: PointEntry[] = [];
    if (Array.isArray(spec.points)) {
      for (const p of spec.points.slice(0, MAX_POINTS)) {
        if (p && typeof p === "object" && typeof p.x === "number" && typeof p.y === "number" && Number.isFinite(p.x) && Number.isFinite(p.y)) {
          rawPoints.push(p);
        }
      }
    }

    if (rawFuncs.length === 0 && rawPoints.length === 0) {
      return errorBox("缺少 functions 或 points 字段", json);
    }
    if (rawFuncs.length > MAX_FUNCTIONS) {
      return errorBox(`最多支持 ${MAX_FUNCTIONS} 条曲线（当前 ${rawFuncs.length} 条）`, json);
    }

    const explicitX = spec.x !== undefined;
    if (explicitX && !isRange(spec.x)) {
      return errorBox("x 范围必须是 [min, max] 且 min < max", json);
    }
    const explicitY = spec.y !== undefined;
    if (explicitY && !isRange(spec.y)) {
      return errorBox("y 范围必须是 [min, max] 且 min < max", json);
    }

    const hasCartesian = rawFuncs.some((f) => typeof f.expr === "string");
    let xRange: [number, number] = explicitX ? spec.x! : [-10, 10];

    const series: SampledSeries[] = [];
    const allX: number[] = [];
    const allY: number[] = [];

    for (let fi = 0; fi < rawFuncs.length; fi++) {
      const f = rawFuncs[fi];
      const color = PALETTE[fi % PALETTE.length];
      const label = typeof f.label === "string" && f.label.trim() ? f.label.trim().slice(0, 40) : undefined;

      if (f.param) {
        if (!Array.isArray(f.param) || f.param.length !== 2 || typeof f.param[0] !== "string" || typeof f.param[1] !== "string") {
          return errorBox(`第 ${fi + 1} 条参数曲线的 param 必须是 [xExpr, yExpr]`, json);
        }
        const tRange: [number, number] = isRange(f.t) ? f.t : [0, Math.PI * 2];
        const fx = compileExpr(f.param[0], "t");
        const fy = compileExpr(f.param[1], "t");
        const pts: Array<[number, number]> = [];
        const [t0, t1] = tRange;
        for (let i = 0; i <= SAMPLES; i++) {
          const t = t0 + ((t1 - t0) * i) / SAMPLES;
          const vx = fx(t);
          const vy = fy(t);
          pts.push([vx, vy]);
          if (Number.isFinite(vx) && Number.isFinite(vy)) {
            allX.push(vx);
            allY.push(vy);
          }
        }
        series.push({ points: pts, label, color, parametric: true });
      } else if (typeof f.expr === "string") {
        const fn = compileExpr(f.expr, "x");
        const pts: Array<[number, number]> = [];
        const [x0, x1] = xRange;
        for (let i = 0; i <= SAMPLES; i++) {
          const x = x0 + ((x1 - x0) * i) / SAMPLES;
          const y = fn(x);
          pts.push([x, y]);
          if (Number.isFinite(y)) allY.push(y);
        }
        series.push({ points: pts, label, color, parametric: false });
      } else {
        return errorBox(`第 ${fi + 1} 条函数缺少 expr 或 param`, json);
      }
    }

    if (!explicitX && !hasCartesian) {
      xRange = autoRange(allX, rawPoints.map((p) => p.x));
    }
    const yRange: [number, number] = explicitY ? spec.y! : autoRange(allY, rawPoints.map((p) => p.y));

    const [xMin, xMax] = xRange;
    const [yMin, yMax] = yRange;
    const xSpan = xMax - xMin;
    const ySpan = yMax - yMin;

    const title = typeof spec.title === "string" && spec.title.trim() ? spec.title.trim().slice(0, 80) : "";
    const hasLegend = series.some((s) => s.label);

    const padTop = title ? 32 : 16;
    const padBottom = hasLegend ? 46 : 30;
    const padLeft = 48;
    const padRight = 18;
    const plotW = VIEW_W - padLeft - padRight;
    const plotH = VIEW_H - padTop - padBottom;

    const sx = (x: number) => padLeft + ((x - xMin) / xSpan) * plotW;
    const sy = (y: number) => padTop + (1 - (y - yMin) / ySpan) * plotH;

    const xTicks = niceTicks(xMin, xMax, 6);
    const yTicks = niceTicks(yMin, yMax, 5);
    const clipId = `plot-clip-${++clipSeq}`;

    const parts: string[] = [];
    parts.push(`<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 ${VIEW_W} ${VIEW_H}" role="img"${title ? ` aria-label="${escapeXml(title)}"` : ""}>`);
    parts.push(`<defs><clipPath id="${clipId}"><rect x="${padLeft}" y="${padTop}" width="${plotW}" height="${plotH}"/></clipPath></defs>`);

    // Title
    if (title) {
      parts.push(
        `<text x="${VIEW_W / 2}" y="20" text-anchor="middle" font-size="13" font-weight="600" fill="currentColor">${escapeXml(title)}</text>`,
      );
    }

    // Subtle gridlines
    parts.push(`<g stroke="var(--hairline, rgba(128,128,128,0.2))" stroke-width="1">`);
    for (const xt of xTicks) {
      const px = fmtCoord(sx(xt));
      parts.push(`<line x1="${px}" y1="${padTop}" x2="${px}" y2="${padTop + plotH}"/>`);
    }
    for (const yt of yTicks) {
      const py = fmtCoord(sy(yt));
      parts.push(`<line x1="${padLeft}" y1="${py}" x2="${padLeft + plotW}" y2="${py}"/>`);
    }
    parts.push(`</g>`);

    // Plot frame border
    parts.push(
      `<rect x="${padLeft}" y="${padTop}" width="${plotW}" height="${plotH}" fill="none" stroke="var(--hairline, rgba(128,128,128,0.25))" stroke-width="1"/>`,
    );

    // Zero axes (x=0, y=0) when inside range
    parts.push(`<g stroke="var(--fg-3, #888)" stroke-width="1.2">`);
    if (xMin <= 0 && xMax >= 0) {
      const x0 = fmtCoord(sx(0));
      parts.push(`<line x1="${x0}" y1="${padTop}" x2="${x0}" y2="${padTop + plotH}"/>`);
    }
    if (yMin <= 0 && yMax >= 0) {
      const y0 = fmtCoord(sy(0));
      parts.push(`<line x1="${padLeft}" y1="${y0}" x2="${padLeft + plotW}" y2="${y0}"/>`);
    }
    parts.push(`</g>`);

    // Tick labels
    parts.push(`<g font-size="10.5" fill="var(--fg-2, #6e6e73)">`);
    for (const xt of xTicks) {
      const px = fmtCoord(sx(xt));
      parts.push(`<text x="${px}" y="${padTop + plotH + 15}" text-anchor="middle">${escapeXml(formatTick(xt))}</text>`);
    }
    for (const yt of yTicks) {
      const py = fmtCoord(sy(yt) + 3.5);
      parts.push(`<text x="${padLeft - 6}" y="${py}" text-anchor="end">${escapeXml(formatTick(yt))}</text>`);
    }
    parts.push(`</g>`);

    // Curves (clipped to plot box)
    parts.push(`<g clip-path="url(#${clipId})" fill="none" stroke-width="2" stroke-linecap="round" stroke-linejoin="round">`);
    const yJumpLimit = ySpan * 0.5;
    const xJumpLimit = xSpan * 0.5;
    const yClipLo = yMin - ySpan * 4;
    const yClipHi = yMax + ySpan * 4;
    const xClipLo = xMin - xSpan * 4;
    const xClipHi = xMax + xSpan * 4;

    for (const s of series) {
      const segments: string[] = [];
      let seg: string[] = [];
      let prevX = NaN;
      let prevY = NaN;

      const flush = () => {
        if (seg.length >= 2) {
          segments.push(`M${seg.join("L")}`);
        }
        seg = [];
      };

      for (const [vx, vy] of s.points) {
        const ok =
          Number.isFinite(vx) &&
          Number.isFinite(vy) &&
          vy >= yClipLo &&
          vy <= yClipHi &&
          vx >= xClipLo &&
          vx <= xClipHi;

        if (!ok) {
          flush();
          prevX = NaN;
          prevY = NaN;
          continue;
        }

        if (seg.length > 0) {
          const dy = Math.abs(vy - prevY);
          const dx = Math.abs(vx - prevX);
          if (dy > yJumpLimit || (s.parametric && dx > xJumpLimit)) {
            flush();
          }
        }

        seg.push(`${fmtCoord(sx(vx))},${fmtCoord(sy(vy))}`);
        prevX = vx;
        prevY = vy;
      }
      flush();

      if (segments.length > 0) {
        parts.push(`<path d="${segments.join(" ")}" stroke="${s.color}"/>`);
      }
    }
    parts.push(`</g>`);

    // Highlighted points
    if (rawPoints.length > 0) {
      parts.push(`<g>`);
      for (const p of rawPoints) {
        if (p.x < xMin || p.x > xMax || p.y < yMin || p.y > yMax) continue;
        const px = sx(p.x);
        const py = sy(p.y);
        parts.push(`<circle cx="${fmtCoord(px)}" cy="${fmtCoord(py)}" r="3.5" fill="var(--accent, #3a56f0)" stroke="var(--material, #fff)" stroke-width="1.5"/>`);
        if (typeof p.label === "string" && p.label.trim()) {
          const anchor = px > padLeft + plotW * 0.72 ? "end" : "start";
          const dx = anchor === "end" ? -7 : 7;
          const dy = py < padTop + 18 ? 14 : -7;
          parts.push(
            `<text x="${fmtCoord(px + dx)}" y="${fmtCoord(py + dy)}" text-anchor="${anchor}" font-size="11" fill="currentColor">${escapeXml(p.label.trim().slice(0, 32))}</text>`,
          );
        }
      }
      parts.push(`</g>`);
    }

    // Legend
    if (hasLegend) {
      const labeled = series.filter((s) => s.label);
      const legendY = VIEW_H - 11;
      const itemW = Math.min(130, plotW / Math.max(1, labeled.length));
      const startX = padLeft + Math.max(0, (plotW - itemW * labeled.length) / 2);
      parts.push(`<g font-size="11" fill="var(--fg-2, #6e6e73)">`);
      labeled.forEach((s, i) => {
        const lx = startX + i * itemW;
        parts.push(`<line x1="${fmtCoord(lx)}" y1="${legendY - 3.5}" x2="${fmtCoord(lx + 14)}" y2="${legendY - 3.5}" stroke="${s.color}" stroke-width="2.2" stroke-linecap="round"/>`);
        parts.push(`<text x="${fmtCoord(lx + 19)}" y="${legendY}">${escapeXml(s.label!)}</text>`);
      });
      parts.push(`</g>`);
    }

    parts.push(`</svg>`);
    return parts.join("");
  } catch (err) {
    if (err instanceof ExprError) {
      return errorBox(`表达式错误：${err.message}`, json);
    }
    return errorBox(err instanceof Error ? err.message : "渲染失败", json);
  }
}
