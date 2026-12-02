import { useEffect, useLayoutEffect, useRef, useState } from "react";
import { invoke } from "@tauri-apps/api/core";
import { listen } from "@tauri-apps/api/event";
import { FairyEye, type FairyState } from "./FairyEye";
import type { Notice, PresenceState } from "./tasks";
import "./App.css";

type DockShowPayload = { agent?: boolean; from?: "card" | "compact" | "standalone"; ms?: number } | null;
type DockFlybackPayload = { to?: "card" | "compact"; ms?: number } | null;

// Geometry mirrors dock.rs: a 360×112 window, the eye centred 32px from its right edge.
const DOCK_W = 360;
const EYE = { cx: DOCK_W - 32, cy: 56, size: 48 };
/** Launcher eye (64 px) relative to dock eye (48 px). */
const LAUNCHER_SCALE = 64 / EYE.size;
/** How long an eye with nothing to say lingers before fading away. */
const IDLE_TTL_MS = 5000;
const FADE_MS = 360;
const DRAG_THRESHOLD_PX = 5;
const FLUID_OUT = "cubic-bezier(0.22, 1, 0.36, 1)";

const KIND_LABEL: Record<Notice["kind"], string> = { approval: "要你确认", done: "做完了", failed: "没做成", running: "在做", fairy: "Fairy" };

/**
 * The eye at the screen edge: where the panel goes when dismissed, and the companion
 * that stays while a background task runs or has something for the user.
 * - Something to say (`presence.stay`): a speech bubble beside the eye (what runs,
 *   what is done, what needs an approval), and the eye stays.
 * - Nothing to say: the eye alone, fading out after 5 s (paused while dragging).
 * Clicking the eye — or the hotkey — brings the panel back; clicking the bubble opens
 * that task's conversation; dragging the eye moves it.
 */
export default function Dock() {
  const [pres, setPres] = useState<PresenceState>({ notices: [], active: 0, stay: false });
  const [landed, setLanded] = useState(false);
  const [leaving, setLeaving] = useState(false);
  const [fading, setFading] = useState(false);
  const [dragging, setDragging] = useState(false);
  const eyeRef = useRef<HTMLDivElement>(null);
  const bubbleRef = useRef<HTMLDivElement>(null);
  const eyeAnimRef = useRef<Animation | null>(null);
  const busy = useRef(false);
  /** The eye came up on its own: no panel behind it to fly back into. */
  const standalone = useRef(false);
  const doneSeen = useRef<Set<string>>(new Set());
  const dragRef = useRef<{ x: number; y: number; moved: boolean; raf: number; dx: number; dy: number } | null>(null);
  // Bumped on every show: a fresh eye re-locks its animation phase to the clock
  // (a hidden window's animations may have paused).
  const [shown, setShown] = useState(0);

  const top = pres.notices[0];
  const showBubble = pres.stay && !!top && landed && !leaving && !fading;
  const eyeState: FairyState = !landed
    ? "idle" // during flights, so it matches the panel's eye at both hand-overs
    : pres.notices.some((n) => n.kind === "approval")
      ? "alert"
      : pres.active > 0
        ? "thinking"
        : "idle";

  useEffect(() => {
    invoke<PresenceState>("presence_state").then(setPres).catch(() => {});
    const subs = [
      listen<PresenceState>("presence:state", ({ payload }) => setPres(payload)),
      listen<DockShowPayload>("dock:show", ({ payload }) => {
        busy.current = false;
        eyeAnimRef.current?.cancel();
        eyeAnimRef.current = null;
        invoke<PresenceState>("presence_state").then(setPres).catch(() => {});
        setShown((n) => n + 1);
        setLanded(false);
        setLeaving(false);
        setFading(false);
        setDragging(false);

        const from = payload?.from ?? "card";
        standalone.current = from === "standalone";
        const flightMs = payload?.ms ?? 260;
        const el = eyeRef.current;
        if (el) {
          if (from === "standalone") {
            // Nothing to fly from: the eye wakes up where it is.
            const a = el.animate(
              [{ transform: "scale(0.5)", opacity: 0 }, { transform: "none", opacity: 1 }],
              { duration: 420, easing: "cubic-bezier(.34,1.4,.64,1)", fill: "both" },
            );
            a.pause();
            eyeAnimRef.current = a;
          } else if (from === "compact") {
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
            if (from === "standalone") {
              eyeAnimRef.current?.finished
                .then(() => {
                  // Let go of the (filled) wake-up animation, or it would hold the eye
                  // visible over the CSS fade later.
                  eyeAnimRef.current?.cancel();
                  eyeAnimRef.current = null;
                  setLanded(true);
                })
                .catch(() => {});
            }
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
      listen("dock:recall", () => recall()),
    ];
    return () => subs.forEach((s) => s.then((f) => f()));
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, []);

  // Nothing to say: fade out 5 s after landing (paused only while actively dragging;
  // pointer hover is unreliable when a floating window flies past or hides under a stationary cursor).
  useEffect(() => {
    if (!landed || pres.stay || leaving || dragging || fading) return;
    const t = window.setTimeout(() => setFading(true), IDLE_TTL_MS);
    return () => clearTimeout(t);
  }, [landed, pres.stay, leaving, dragging, fading]);

  // Once the fade-out finishes, let Rust hide the dock window.
  useEffect(() => {
    if (!fading) return;
    const t = window.setTimeout(() => {
      if (!busy.current) invoke("dock_expired");
    }, FADE_MS);
    return () => clearTimeout(t);
  }, [fading]);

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

  // Only the eye and the bubble take clicks; the rest of the window lets them through.
  useLayoutEffect(() => {
    const send = () => {
      const regions = [];
      if (!fading && !leaving) regions.push({ x: EYE.cx - EYE.size / 2, y: EYE.cy - EYE.size / 2, w: EYE.size, h: EYE.size });
      const b = bubbleRef.current;
      if (showBubble && b) {
        const r = b.getBoundingClientRect();
        regions.push({ x: r.left, y: r.top, w: r.width, h: r.height });
      }
      invoke("dock_regions", { regions }).catch(() => {});
    };
    send();
    // Again once the bubble has slid into place.
    const t = window.setTimeout(send, 460);
    return () => clearTimeout(t);
  }, [showBubble, fading, leaving, top?.taskId, top?.kind, top?.text, pres.active]);

  const recall = () => {
    if (busy.current) return;
    busy.current = true;
    if (standalone.current) {
      // No panel to fly back into: the eye fades while a fresh panel opens.
      setFading(true);
      setTimeout(() => invoke("dock_recall"), 140);
      return;
    }
    const hadBubble = showBubble;
    setFading(false);
    setLeaving(true);
    // Only wait for the bubble to tuck away if one was actually visible.
    if (hadBubble) setTimeout(() => invoke("dock_recall"), 110);
    else invoke("dock_recall");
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
    if (!d.moved) recall();
  };

  const more = pres.notices.length - 1;
  const bubbleText = top
    ? top.kind === "running" && pres.active > 1
      ? `${pres.active} 个任务在做 · ${top.text}`
      : top.kind === "running" || top.kind === "approval" || top.kind === "failed" || top.kind === "fairy"
        ? top.text
        : `${top.title}：${top.text}`
    : "";

  return (
    <div className={`dock ${fading ? "fading" : ""}`}>
      <div className="dock-bubble-row" style={{ right: DOCK_W - (EYE.cx - EYE.size / 2) + 8 }}>
        {top && (
          <div
            ref={bubbleRef}
            className={`dock-bubble n-${top.kind} ${showBubble ? "shown" : ""}`}
            onClick={() => open(top.taskId)}
            title="打开这个任务的对话"
          >
            <div className="dock-bubble-line">
              <span className="dock-mark" />
              {top.fairy ? <span className="dock-kind">Fairy</span> : top.kind === "approval" && <span className="dock-kind">{KIND_LABEL.approval}</span>}
              {top.kind === "done" && <span className="dock-kind">{KIND_LABEL.done}</span>}
              <span className="dock-text">{bubbleText}</span>
              {more > 0 && <span className="dock-more">+{more}</span>}
              {(top.kind === "done" || top.kind === "failed") && (
                <button
                  className="dock-x"
                  title="知道了"
                  aria-label="知道了"
                  onClick={(e) => {
                    e.stopPropagation();
                    invoke("dismiss_notice", { taskId: top.taskId });
                  }}
                >
                  <svg viewBox="0 0 16 16" width="9" height="9"><path d="M4.5 4.5l7 7M11.5 4.5l-7 7" stroke="currentColor" strokeWidth="1.8" strokeLinecap="round" /></svg>
                </button>
              )}
            </div>
            {top.kind === "approval" && (
              <div className="dock-actions">
                <span className="dock-sub">{top.title}</span>
                <button
                  onClick={(e) => {
                    e.stopPropagation();
                    invoke("answer_approval", { taskId: top.taskId, allow: false });
                  }}
                >
                  拒绝
                </button>
                <button
                  className="primary"
                  onClick={(e) => {
                    e.stopPropagation();
                    invoke("answer_approval", { taskId: top.taskId, allow: true });
                  }}
                >
                  允许
                </button>
              </div>
            )}
          </div>
        )}
      </div>
      <div
        className={`dock-eye ${dragging ? "dragging" : ""}`}
        ref={eyeRef}
        style={{ left: EYE.cx - EYE.size / 2, top: EYE.cy - EYE.size / 2 }}
        onPointerDown={onEyePointerDown}
        onPointerMove={onEyePointerMove}
        onPointerUp={onEyePointerUp}
        onPointerCancel={onEyePointerUp}
        title="点击打开 · 拖动以移动"
      >
        <FairyEye key={shown} size={EYE.size} state={eyeState} />
        {landed && pres.active > 1 && <span className="dock-badge">{pres.active}</span>}
      </div>
    </div>
  );
}
