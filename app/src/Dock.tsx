import { useEffect, useRef, useState } from "react";
import { invoke } from "@tauri-apps/api/core";
import { listen } from "@tauri-apps/api/event";
import { FairyEye } from "./FairyEye";
import "./App.css";

/** What the agent is doing, sent by the panel while the card is docked. */
export type DockStatus = { phase: "running" | "done" | "error" | "stopped"; text: string };
type DockShowPayload = { agent?: boolean; from?: "card" | "compact"; ms?: number } | null;
type DockFlybackPayload = { to?: "card" | "compact"; ms?: number } | null;

// Geometry mirrors dock.rs: a 300×64 window, the eye centred 32px from its right edge.
const EYE = { cx: 300 - 32, cy: 32, size: 48 };
/** Launcher eye (64 px) relative to dock eye (48 px). */
const LAUNCHER_SCALE = 64 / EYE.size;
/** How long an idle (non-agent) docked eye lingers before fading away. */
const IDLE_TTL_MS = 5000;
const FADE_MS = 360;
const DRAG_THRESHOLD_PX = 5;
const FLUID_OUT = "cubic-bezier(0.22, 1, 0.36, 1)";

/**
 * The eye parked at the screen edge after dismissing the panel.
 * - With an active agent task: shows a flat status pill and stays until recalled.
 * - Without an agent task: clean eye only, fades out after 5 s (paused while dragging).
 * Clicking — or the hotkey — recalls the panel; dragging repositions the eye.
 */
export default function Dock() {
  const [agent, setAgent] = useState(false);
  const [landed, setLanded] = useState(false);
  const [leaving, setLeaving] = useState(false);
  const [fading, setFading] = useState(false);
  const [dragging, setDragging] = useState(false);
  const [status, setStatus] = useState<DockStatus>({ phase: "running", text: "agent 执行中" });
  const eyeRef = useRef<HTMLDivElement>(null);
  const eyeAnimRef = useRef<Animation | null>(null);
  const busy = useRef(false);
  const showPillRef = useRef(false);
  const dragRef = useRef<{ x: number; y: number; moved: boolean; raf: number; dx: number; dy: number } | null>(null);
  // Bumped on every show: a fresh eye re-locks its animation phase to the clock
  // (a hidden window's animations may have paused).
  const [shown, setShown] = useState(0);

  const showPill = agent && landed && !leaving && !fading;
  showPillRef.current = showPill;

  useEffect(() => {
    const subs = [
      listen<DockShowPayload>("dock:show", ({ payload }) => {
        busy.current = false;
        eyeAnimRef.current?.cancel();
        eyeAnimRef.current = null;
        setAgent(Boolean(payload?.agent));
        setShown((n) => n + 1);
        setLanded(false);
        setLeaving(false);
        setFading(false);
        setDragging(false);

        const from = payload?.from ?? "card";
        const flightMs = payload?.ms ?? 260;
        const el = eyeRef.current;
        if (el) {
          if (from === "compact") {
            // Start at exact 64 px launcher size and shrink to 48 px in flight.
            const a = el.animate(
              [{ transform: `scale(${LAUNCHER_SCALE})`, opacity: 1 }, { transform: "none", opacity: 1 }],
              { duration: Math.max(220, flightMs), easing: FLUID_OUT, fill: "both" },
            );
            a.pause();
            eyeAnimRef.current = a;
          } else {
            // Bloom smoothly out of the card's 10 px status dot as the card collapses behind it.
            // Starts about halfway through the card's 420 ms fold and completes as the
            // card arrives at the dot.
            const a = el.animate(
              [{ transform: "scale(0.22)", opacity: 0 }, { transform: "none", opacity: 1 }],
              { duration: 260, delay: 170, easing: FLUID_OUT, fill: "both" },
            );
            a.pause();
            eyeAnimRef.current = a;
          }
        }
        // Tell Rust once this window has painted its first frame, then play the eye morph
        // in lockstep with the window glide.
        requestAnimationFrame(() =>
          requestAnimationFrame(() => {
            eyeAnimRef.current?.play();
            invoke("dock_shown");
          }),
        );
      }),
      listen<DockFlybackPayload>("dock:flyback", ({ payload }) => {
        if (payload?.to === "compact" && eyeRef.current) {
          eyeAnimRef.current?.cancel();
          // Finish scaling to exact 64 px slightly before fly() snaps at arrival (t >= 0.72),
          // so there is zero size pop at handover.
          const dur = Math.max(120, Math.round((payload.ms ?? 200) * 0.78));
          eyeAnimRef.current = eyeRef.current.animate(
            [{ transform: "none" }, { transform: `scale(${LAUNCHER_SCALE})` }],
            { duration: dur, easing: FLUID_OUT, fill: "forwards" },
          );
        }
      }),
      listen("dock:landed", () => {
        eyeAnimRef.current?.cancel();
        eyeAnimRef.current = null;
        setLanded(true);
      }),
      listen<DockStatus>("dock:status", ({ payload }) => setStatus(payload)),
      listen("dock:recall", () => recall()),
    ];
    return () => subs.forEach((s) => s.then((f) => f()));
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, []);

  // Idle dock (no agent task): fade out 5 s after landing (paused only while actively dragging;
  // pointer hover is unreliable when a floating window flies past or hides under a stationary cursor).
  useEffect(() => {
    if (!landed || agent || leaving || dragging || fading) return;
    const t = window.setTimeout(() => setFading(true), IDLE_TTL_MS);
    return () => clearTimeout(t);
  }, [landed, agent, leaving, dragging, fading]);

  // Once the fade-out finishes, let Rust hide the dock window.
  useEffect(() => {
    if (!fading) return;
    const t = window.setTimeout(() => {
      if (!busy.current) invoke("dock_expired");
    }, FADE_MS);
    return () => clearTimeout(t);
  }, [fading]);

  // A little hop when the work is done, so the result gets noticed.
  useEffect(() => {
    if (agent && landed && status.phase === "done") {
      eyeRef.current?.animate(
        [{ transform: "none" }, { transform: "translateY(-7px) scale(1.06)" }, { transform: "none" }],
        { duration: 520, easing: "cubic-bezier(.34,1.56,.64,1)" },
      );
    }
  }, [agent, landed, status.phase]);

  const recall = () => {
    if (busy.current) return;
    busy.current = true;
    const hadPill = showPillRef.current;
    setFading(false);
    setLeaving(true);
    // Only wait for the pill to tuck away if a pill was actually visible.
    if (hadPill) setTimeout(() => invoke("dock_recall"), 110);
    else invoke("dock_recall");
  };

  const onEyePointerDown = (e: React.PointerEvent<HTMLDivElement>) => {
    if (e.button !== 0 || busy.current) return;
    e.preventDefault();
    setFading(false);
    e.currentTarget.setPointerCapture(e.pointerId);
    dragRef.current = { x: e.screenX, y: e.screenY, moved: false, raf: 0, dx: 0, dy: 0 };
    invoke("dock_drag_start");
  };

  const onEyePointerMove = (e: React.PointerEvent<HTMLDivElement>) => {
    const d = dragRef.current;
    if (!d) return;
    d.dx = e.screenX - d.x;
    d.dy = e.screenY - d.y;
    if (!d.moved) {
      if (Math.hypot(d.dx, d.dy) < DRAG_THRESHOLD_PX) return;
      d.moved = true;
      setDragging(true);
    }
    if (!d.raf) {
      d.raf = requestAnimationFrame(() => {
        d.raf = 0;
        if (dragRef.current) invoke("dock_drag_move", { dx: d.dx, dy: d.dy });
      });
    }
  };

  const onEyePointerUp = (e: React.PointerEvent<HTMLDivElement>) => {
    const d = dragRef.current;
    if (!d) return;
    if (d.raf) cancelAnimationFrame(d.raf);
    dragRef.current = null;
    if (e.currentTarget.hasPointerCapture(e.pointerId)) {
      e.currentTarget.releasePointerCapture(e.pointerId);
    }
    setDragging(false);
    invoke("dock_drag_end");
    if (!d.moved) recall();
  };

  return (
    <div className={`dock ${fading ? "fading" : ""}`}>
      {agent && (
        <button
          className={`dock-pill ${status.phase} ${showPill ? "shown" : ""}`}
          style={{ right: 300 - (EYE.cx - EYE.size / 2) + 6, top: EYE.cy - 16 }}
          onClick={recall}
          tabIndex={-1}
        >
          <span className="dock-mark" />
          <span className="dock-text">{status.text}</span>
        </button>
      )}
      <div
        className={`dock-eye ${dragging ? "dragging" : ""}`}
        ref={eyeRef}
        style={{ left: EYE.cx - EYE.size / 2, top: EYE.cy - EYE.size / 2 }}
        onPointerDown={onEyePointerDown}
        onPointerMove={onEyePointerMove}
        onPointerUp={onEyePointerUp}
        onPointerCancel={onEyePointerUp}
        title="点击回到对话 · 拖动以移动"
      >
        {/* Idle during flights, so it matches the panel's eye at both hand-overs. */}
        <FairyEye key={shown} size={EYE.size} state={showPill && status.phase === "running" ? "thinking" : "idle"} />
      </div>
    </div>
  );
}
