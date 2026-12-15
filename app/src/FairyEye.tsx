import { useId, useState } from "react";
import type React from "react";
// Fairy — the big blue eye, ported from dsh-fairy-visual (mascot-eye-svg.js +
// mascot-style.js). Kept: disc, rotating lids, breathing sclera/eyeball layers,
// scanlines. Dropped: glitch clones, flicker, power modes. "thinking" (the agent or
// model is working) is shown as the iris glancing around — an awake, reading look.

/**
 * Eye visual states:
 * - "alert": something needs the user (an approval): the eye glances out and glows amber.
 * - "hint": L1 quiet presence (deferred notice or soft whisper available).
 * - "dnd": softly dimmed while the user is in fullscreen/meetings.
 * - "sleepy": calm low-contrast late-night presence.
 */
export type FairyState = "idle" | "thinking" | "alert" | "hint" | "dnd" | "sleepy";
export type FairyGlitch = "in" | "out" | "loop" | null;

// Geometry from mascot-geometry.js.
const G = {
  outerDisc: 68,
  outerStroke: 1.2,
  outerHalo: 79,
  sclera: 48,
  scleraContact: 0.8,
  scleraHalo: 56,
  pupil: 16,
  hl: { x: 98, y: 100.5 },
  hlR: 11,
  hlHalo: 18,
};
const ratio = (v: number) => v.toFixed(3).replace(/^0/, "");
const outerEdge = G.outerDisc + G.outerStroke / 2;
const outerPeak = ratio(outerEdge / G.outerHalo);
const scleraPeak = ratio((G.sclera + G.scleraContact / 2) / G.scleraHalo);
const hlPeak = ratio(G.hlR / G.hlHalo);

/** Animation cycle lengths (ms); see the .fairy rules in App.css. */
const LIDS_MS = 15000;
const PULSE_MS = 1440; // 0.72 s, alternating
const SCAN_MS = 2600;

/** `still`: no idle animation (blinking, pulsing). Many eyes animating at once (one
 *  per Fairy message in a long chat) kept the page's styles dirty every frame, so any
 *  change, like quoting a message, paid for a full re-layout. */
export function FairyEye({ state = "idle", size = 64, glitch = null, still = false }: { state?: FairyState; size?: number; glitch?: FairyGlitch; still?: boolean }) {
  // Phase-lock the idle animations to the wall clock: every eye (the panel's, the
  // dock window's) is then in exactly the same pose at the same moment, so handing
  // the eye from one window to another shows no jump.
  // Computed once at mount, when the animations start (a later change of the
  // delay would shift the running animation).
  const [phase] = useState(() => {
    const now = Date.now();
    return {
      "--fairy-lids-phase": `${-(now % LIDS_MS)}ms`,
      "--fairy-pulse-phase": `${-(now % PULSE_MS)}ms`,
      "--fairy-scan-phase": `${-(now % SCAN_MS)}ms`,
    } as React.CSSProperties;
  });
  const uid = useId().replace(/:/g, "");
  const renderSvg = (suffix: string) => {
    const p = `${uid}-${suffix}`;
    return (
    <svg className={still ? "fairy still" : "fairy"} data-state={state} viewBox="0 0 160 160" width={size} height={size} role="presentation" style={phase}>
      <defs>
        <linearGradient id={`${p}-outer`} x1=".2" y1="0" x2=".8" y2="1">
          <stop stopColor="#4053f0" />
          <stop offset=".54" stopColor="#3045dc" />
          <stop offset="1" stopColor="#3d50c8" />
        </linearGradient>
        <radialGradient id={`${p}-sclera-halo`} gradientUnits="userSpaceOnUse" cx="80" cy="80" r={G.scleraHalo}>
          <stop offset=".82" stopColor="#fff" stopOpacity="0" />
          <stop offset={scleraPeak} stopColor="#fff" stopOpacity=".22" />
          <stop offset=".875" stopColor="#fff" stopOpacity=".28" />
          <stop offset=".91" stopColor="#fff" stopOpacity=".11" />
          <stop offset=".96" stopColor="#fff" stopOpacity=".035" />
          <stop offset="1" stopColor="#fff" stopOpacity="0" />
        </radialGradient>
        <radialGradient id={`${p}-outer-halo`} gradientUnits="userSpaceOnUse" cx="80" cy="80" r={G.outerHalo}>
          <stop offset=".80" stopColor="#5b7bff" stopOpacity="0" />
          <stop offset=".84" stopColor="#5b7bff" stopOpacity=".10" />
          <stop offset={outerPeak} stopColor="#5b7bff" stopOpacity=".28" />
          <stop offset=".90" stopColor="#5b7bff" stopOpacity=".18" />
          <stop offset=".95" stopColor="#5b7bff" stopOpacity=".06" />
          <stop offset="1" stopColor="#5b7bff" stopOpacity="0" />
        </radialGradient>
        <radialGradient id={`${p}-hl-halo`} gradientUnits="userSpaceOnUse" cx={G.hl.x} cy={G.hl.y} r={G.hlHalo}>
          <stop offset=".53" stopColor="#f5f8fd" stopOpacity="0" />
          <stop offset=".56" stopColor="#f5f8fd" stopOpacity=".16" />
          <stop offset={hlPeak} stopColor="#f5f8fd" stopOpacity=".43" />
          <stop offset=".72" stopColor="#f5f8fd" stopOpacity=".19" />
          <stop offset=".83" stopColor="#f5f8fd" stopOpacity=".055" />
          <stop offset="1" stopColor="#f5f8fd" stopOpacity="0" />
        </radialGradient>
        <pattern id={`${p}-lines`} width="4" height="4" patternUnits="userSpaceOnUse">
          <rect width="4" height="1" fill="#c9f8ff" opacity=".055" />
        </pattern>
        <clipPath id={`${p}-disc-clip`}>
          <circle cx="80" cy="80" r={G.outerDisc - 1} />
        </clipPath>
      </defs>

      <circle cx="80" cy="80" r={G.outerHalo} fill={`url(#${p}-outer-halo)`} />
      <circle cx="80" cy="80" r={G.outerDisc} fill={`url(#${p}-outer)`} stroke="#f2fbff" strokeWidth={G.outerStroke} />
      <g className="fairy-lids" clipPath={`url(#${p}-disc-clip)`} fill="#2b3388">
        <circle cx="80" cy="80" r="51.75" />
        <rect x="37" y="37" width="86" height="86" rx="2" transform="rotate(3 80 80)" />
      </g>
      <g className="fairy-eye">
        <g className="fairy-sclera">
          <circle cx="80" cy="80" r={G.sclera} fill="#eef0f5" />
          <circle cx="80" cy="80" r={G.scleraHalo} fill={`url(#${p}-sclera-halo)`} />
          <circle cx="80" cy="80" r={G.sclera} fill="none" stroke="#fff" strokeWidth={G.scleraContact} strokeOpacity=".16" />
        </g>
        <g className="fairy-iris">
        <circle className="fairy-l3" cx="80" cy="80" r="33" fill="#9daee0" />
        <circle className="fairy-l2" cx="80" cy="80" r="24.15" fill="#eef0f5" />
        <circle className="fairy-l2" cx="80" cy="80" r="23.5" fill="#317bcf" />
        <circle className="fairy-l1" cx="80" cy="80" r={G.pupil} fill="#3b3d8a" />
        <g className="fairy-l2">
          <circle cx={G.hl.x} cy={G.hl.y} r={G.hlHalo} fill={`url(#${p}-hl-halo)`} />
          <circle cx={G.hl.x} cy={G.hl.y} r={G.hlR} fill="#f5f8fd" />
        </g>
        </g>
      </g>
      <g clipPath={`url(#${p}-disc-clip)`} opacity=".42">
        <rect x="12" y="10" width="136" height="146" fill={`url(#${p}-lines)`} />
      </g>
    </svg>
    );
  };
  return (
    <span className={`fairy-glitch${glitch ? ` g-${glitch}` : ""}`} style={{ width: size, height: size }}>
      {glitch && (
        <>
          <span className="fairy-clone c1" aria-hidden>{renderSvg("c1")}</span>
          <span className="fairy-clone c2" aria-hidden>{renderSvg("c2")}</span>
        </>
      )}
      <span className="fairy-main">{renderSvg("m")}</span>
    </span>
  );
}
