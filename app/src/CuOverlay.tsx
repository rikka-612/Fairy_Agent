import { useEffect, useRef, useState } from "react";
import { invoke } from "@tauri-apps/api/core";
import { listen } from "@tauri-apps/api/event";
import { FairyEye, type FairyGlitch } from "./FairyEye";
import "./App.css";

type OverlayEvent = { phase: "show" | "step" | "hide" | "idle"; app?: string; step?: string; stopping?: boolean };

/** Delay before the eye materializes: the edge eye glitches out first (Dock.tsx). */
const EYE_IN_DELAY = 200;

/**
 * Computer Use overlay (cu_overlay.rs): a blue glow around the screen edges, the Fairy eye
 * at the top centre and one line, "Fairy is using your computer" (Esc stops it).
 * Click-through; never takes focus.
 */
export default function CuOverlay() {
  const [phase, setPhase] = useState<"off" | "in" | "on" | "out">("off");
  const [stopping, setStopping] = useState(false);
  const [glitch, setGlitch] = useState<FairyGlitch>(null);
  const [eyeShown, setEyeShown] = useState(false);
  const timers = useRef<number[]>([]);

  const later = (ms: number, f: () => void) => timers.current.push(window.setTimeout(f, ms));
  const clearTimers = () => {
    timers.current.forEach(clearTimeout);
    timers.current = [];
  };

  const apply = (e: OverlayEvent) => {
    if (e.stopping !== undefined) setStopping(e.stopping);
    if (e.phase === "show") {
      clearTimers();
      setPhase("in");
      setEyeShown(false);
      setGlitch(null);
      later(EYE_IN_DELAY, () => {
        setEyeShown(true);
        setGlitch("in");
      });
      later(EYE_IN_DELAY + 380, () => {
        setGlitch(null);
        setPhase("on");
      });
    } else if (e.phase === "hide") {
      clearTimers();
      setPhase("out");
      setGlitch("out");
      later(560, () => {
        setPhase("off");
        setEyeShown(false);
        setGlitch(null);
        setStopping(false);
      });
    }
  };

  useEffect(() => {
    invoke<OverlayEvent>("cu_overlay_state").then(apply).catch(() => {});
    const un = listen<OverlayEvent>("cu:overlay", ({ payload }) => apply(payload));
    return () => {
      un.then((f) => f());
      clearTimers();
    };
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, []);

  if (phase === "off") return null;
  return (
    <div className={`cuo cuo-${phase}`}>
      <div className="cuo-glow" />
      <div className="cuo-head">
        <div className="cuo-eye" style={{ visibility: eyeShown ? "visible" : "hidden" }}>
          <FairyEye size={68} state={stopping ? "alert" : "thinking"} glitch={glitch} />
        </div>
        <div className="cuo-banner">
          <span className="cuo-dot" />
          <span className="cuo-title">{stopping ? "Fairy is stopping…" : "Fairy is using your computer"}</span>
          {!stopping && <kbd className="cuo-esc" title="按 Esc 停止">Esc</kbd>}
        </div>
      </div>
    </div>
  );
}
