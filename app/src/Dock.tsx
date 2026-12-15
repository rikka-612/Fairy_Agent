import { useEffect, useLayoutEffect, useRef, useState } from "react";
import { invoke } from "@tauri-apps/api/core";
import { listen } from "@tauri-apps/api/event";
import { FairyEye, type FairyGlitch, type FairyState } from "./FairyEye";
import { useComputerUseStatus } from "./CuOverlay";
import type { PresenceState } from "./tasks";
import "./App.css";

type DockShowPayload = { agent?: boolean; from?: "card" | "compact" | "standalone" | "glitch"; ms?: number } | null;
type DockFlybackPayload = { to?: "card" | "compact"; ms?: number } | null;

// Geometry mirrors dock.rs: a 360×112 window, the eye centred 32px from its right edge.
const DOCK_W = 360;
const EYE = { cx: DOCK_W - 32, cy: 56, size: 48 };
/** How long an eye with nothing to say lingers before fading away. */
const IDLE_TTL_MS = 5000;
const FADE_MS = 360;
const DRAG_THRESHOLD_PX = 5;

/**
 * The eye at the screen edge: where the panel goes when dismissed, and the companion
 * that stays while a background task runs or has something for the user.
 * Clicking the eye — or the hotkey — brings the panel back; dragging the eye moves it.
 */
export default function Dock() {
  const [pres, setPres] = useState<PresenceState>({ notices: [], active: 0, stay: false });
  const [landed, setLanded] = useState(false);
  const [leaving, setLeaving] = useState(false);
  const [fading, setFading] = useState(false);
  const [visible, setVisible] = useState(false);
  const [dragging, setDragging] = useState(false);
  const eyeRef = useRef<HTMLDivElement>(null);
  const eyeAnimRef = useRef<Animation | null>(null);
  const busy = useRef(false);
  /** The eye came up on its own: no panel behind it to fly back into. */
  const standalone = useRef(false);
  const doneSeen = useRef<Set<string>>(new Set());
  const dragRef = useRef<{ x: number; y: number; moved: boolean; raf: number; dx: number; dy: number } | null>(null);
  // Bumped on every show: a fresh eye re-locks its animation phase to the clock
  // (a hidden window's animations may have paused).
  const [shown, setShown] = useState(0);
  const [eyeGlitch, setEyeGlitch] = useState<FairyGlitch>(null);
  const cu = useComputerUseStatus();
  const showComputerUse = !!cu.taskId && !leaving;

  const top = pres.notices[0];
  const whisper = !top ? (pres.whisper ?? null) : null;
  const eyeState: FairyState = !landed
    ? "idle" // during flights, so it matches the panel's eye at both hand-overs
    : pres.eyeMood ??
      (pres.notices.some((n) => n.kind === "approval")
        ? "alert"
        : pres.active > 0
          ? "thinking"
          : "idle");

  useEffect(() => {
    invoke<PresenceState>("presence_state").then(setPres).catch(() => {});
    const subs = [
      listen<PresenceState>("presence:state", ({ payload }) => setPres(payload)),
      listen<DockShowPayload>("dock:show", ({ payload }) => {
        busy.current = false;
        eyeAnimRef.current?.cancel();
        eyeAnimRef.current = null;
        invoke<PresenceState>("presence_state").then(setPres).catch(() => {});
        setVisible(true);
        setShown((n) => n + 1);
        setLanded(false);
        setLeaving(false);
        setFading(false);
        setDragging(false);
        setEyeGlitch("in");

        const from = payload?.from ?? "glitch";
        standalone.current = from === "standalone";
        // Tell Rust once this window has painted its first frame so it reveals the glitch-in.
        requestAnimationFrame(() =>
          requestAnimationFrame(() => {
            invoke("dock_shown");
            if (from === "standalone") {
              window.setTimeout(() => {
                setEyeGlitch(null);
                setLanded(true);
              }, 340);
            }
          }),
        );
      }),
      listen<DockFlybackPayload>("dock:flyback", () => {
        eyeAnimRef.current?.cancel();
        eyeAnimRef.current = null;
        setLeaving(true);
        setEyeGlitch("out");
      }),
      listen("dock:landed", () => {
        eyeAnimRef.current?.cancel();
        eyeAnimRef.current = null;
        setEyeGlitch(null);
        setLanded(true);
      }),
      listen("window:hidden", () => setVisible(false), { target: "dock" }),
      listen("dock:recall", () => recall()),
    ];
    return () => subs.forEach((s) => s.then((f) => f()));
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, []);

  // Nothing to say: fade out 5 s after landing (paused only while actively dragging;
  // pointer hover is unreliable when a floating window flies past or hides under a stationary cursor).
  useEffect(() => {
    if (!visible || !landed || pres.stay || showComputerUse || leaving || dragging || fading) return;
    const t = window.setTimeout(() => setFading(true), IDLE_TTL_MS);
    return () => clearTimeout(t);
  }, [visible, landed, pres.stay, showComputerUse, leaving, dragging, fading]);

  // Once the fade-out finishes, let Rust hide the dock window.
  useEffect(() => {
    if (!visible || !fading) return;
    const t = window.setTimeout(() => {
      if (!busy.current) invoke("dock_expired");
    }, FADE_MS);
    return () => clearTimeout(t);
  }, [visible, fading]);

  // A little hop when a task is done, so the result gets noticed.
  useEffect(() => {
    const done = pres.notices.filter((n) => n.kind === "done").map((n) => n.taskId);
    const fresh = done.some((id) => !doneSeen.current.has(id));
    doneSeen.current = new Set(done);
    if (fresh && landed) {
      eyeRef.current?.animate(
        [{ transform: "none" }, { transform: "translateY(-7px) scale(1.06)" }, { transform: "none" }],
        { duration: 520, easing: "cubic-bezier(.34,1.56,.64,1)" },
      );
    }
  }, [pres.notices, landed]);

  // Auto-fade ephemeral L2 whisper when its TTL elapses (counted as an implicit ignore for backoff).
  useEffect(() => {
    if (!whisper) return;
    const left = Math.max(250, whisper.atMs + whisper.ttlMs - Date.now());
    const t = window.setTimeout(() => {
      invoke("whisper_dismiss", { id: whisper.id, explicit: false }).catch(() => {});
    }, left);
    return () => clearTimeout(t);
  }, [whisper?.id, whisper?.atMs, whisper?.ttlMs]);

  // Only the eye takes clicks; the rest of the window lets them through.
  useLayoutEffect(() => {
    const regions = [];
    if (!fading && !leaving) regions.push({ x: EYE.cx - EYE.size / 2, y: EYE.cy - EYE.size / 2, w: EYE.size, h: EYE.size });
    invoke("dock_regions", { regions }).catch(() => {});
  }, [shown, fading, leaving]);

  const recall = () => {
    if (busy.current) return;
    busy.current = true;
    if (standalone.current) {
      // No panel to fly back into: the eye fades while a fresh panel opens.
      setFading(true);
      setTimeout(() => invoke("dock_recall"), 140);
      return;
    }
    setFading(false);
    setLeaving(true);
    invoke("dock_recall");
  };

  /** Open a task's conversation from its notice. */
  const open = (taskId: string) => {
    if (busy.current) return;
    busy.current = true;
    setLeaving(true);
    setFading(true);
    setTimeout(() => invoke("presence_open", { taskId }), 140);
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
    if (d.moved) return;
    // With something to show in the bubble (a result, a question, Fairy's message), the
    // eye is a shortcut to it: open that conversation, as clicking the bubble does.
    // Otherwise (nothing, or only running work) bring the panel back.
    if (pres.stay && top && top.kind !== "running") open(top.taskId);
    else recall();
  };

  return (
    <div className={`dock ${fading && !showComputerUse ? "fading" : ""}`}>
      <div
        className={`dock-eye ${dragging ? "dragging" : ""}`}
        ref={eyeRef}
        style={{ left: EYE.cx - EYE.size / 2, top: EYE.cy - EYE.size / 2 }}
        onPointerDown={onEyePointerDown}
        onPointerMove={onEyePointerMove}
        onPointerUp={onEyePointerUp}
        onPointerCancel={onEyePointerUp}
      >
        <FairyEye key={shown} size={EYE.size} state={eyeState} glitch={visible ? eyeGlitch : null} still={!visible} />
        {landed && pres.active > 1 && <span className="dock-badge">{pres.active}</span>}
        {landed && pres.active <= 1 && (pres.deferredCount ?? 0) > 0 && <span className="dock-badge quiet">{pres.deferredCount}</span>}
      </div>
    </div>
  );
}
