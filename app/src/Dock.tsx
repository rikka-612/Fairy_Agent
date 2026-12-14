import { useEffect, useLayoutEffect, useRef, useState } from "react";
import { invoke } from "@tauri-apps/api/core";
import { listen } from "@tauri-apps/api/event";
import { FairyEye, type FairyGlitch, type FairyState } from "./FairyEye";
import { useComputerUseStatus } from "./CuOverlay";
import type { Notice, PresenceState } from "./tasks";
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
  const [visible, setVisible] = useState(false);
  const [dragging, setDragging] = useState(false);
  const eyeRef = useRef<HTMLDivElement>(null);
  const bubbleRef = useRef<HTMLElement | null>(null);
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
  const [stopRequested, setStopRequested] = useState<string>();
  const [hoverAct, setHoverAct] = useState<"view" | "stop" | null>(null);
  const showComputerUse = !!cu.taskId && !leaving;

  const top = pres.notices[0];
  const whisper = !top ? (pres.whisper ?? null) : null;
  const showBubble = !showComputerUse && pres.stay && (!!top || !!whisper) && landed && !leaving && !fading;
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

  // Only the eye and the bubble take clicks; the rest of the window lets them through.
  useLayoutEffect(() => {
    const send = () => {
      const regions = [];
      if (!fading && !leaving) regions.push({ x: EYE.cx - EYE.size / 2, y: EYE.cy - EYE.size / 2, w: EYE.size, h: EYE.size });
      const b = bubbleRef.current;
      if ((showBubble || showComputerUse) && b) {
        const r = b.getBoundingClientRect();
        regions.push({ x: r.left, y: r.top, w: r.width, h: r.height });
      }
      invoke("dock_regions", { regions }).catch(() => {});
    };
    send();
    // Again once the bubble has slid into place.
    const t = window.setTimeout(send, 460);
    return () => clearTimeout(t);
  }, [shown, showBubble, showComputerUse, cu.taskId, cu.foreground, cu.fullOverlay, cu.stopping, stopRequested, fading, leaving, top?.taskId, top?.kind, top?.text, whisper?.id, whisper?.text, pres.active]);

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

  /** Accept an ephemeral L2 whisper: opens Fairy with the whisper's context (and optional screen). */
  const acceptWhisper = (id: string) => {
    if (busy.current) return;
    busy.current = true;
    setLeaving(true);
    setFading(true);
    setTimeout(() => invoke("whisper_accept", { id }), 120);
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
    if (showBubble && top && top.kind !== "running") open(top.taskId);
    else recall();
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
    <div className={`dock ${fading && !showComputerUse ? "fading" : ""}`}>
      <div className="dock-bubble-row" style={{ right: DOCK_W - (EYE.cx - EYE.size / 2) + 8 }}>
        {showComputerUse && cu.taskId && (
          <div
            ref={(node) => { bubbleRef.current = node; }}
            className={`dock-bubble ${cu.asking && !cu.stopping ? "n-asking" : "n-running"} shown dock-cu-stop`}
            data-tip={cu.asking ? "打开对话回答" : cu.app}
            onClick={cu.asking ? () => open("") : undefined}
          >
            <span className="dock-bubble-line">
              <span className="dock-mark" />
              <span className="dock-text">
                {cu.stopping || stopRequested === cu.taskId
                  ? "正在停止…"
                  : cu.asking
                    ? `等你回答：${cu.asking}`
                    : cu.fullOverlay || cu.foreground ? "操作中" : "后台浏览器"}
              </span>
              {!cu.fullOverlay && !cu.stopping && !cu.asking && (
                <button
                  type="button"
                  className={`dock-cu-act ${hoverAct === "view" ? "hovered" : ""}`}
                  onPointerEnter={() => setHoverAct("view")}
                  onPointerLeave={() => setHoverAct((v) => (v === "view" ? null : v))}
                  onClick={(e) => {
                    e.currentTarget.blur();
                    setHoverAct(null);
                    invoke("cdp_browser_open").catch(() => {});
                  }}
                >
                  查看
                </button>
              )}
              <button
                type="button"
                className={`dock-cu-act stop ${hoverAct === "stop" ? "hovered" : ""}`}
                disabled={cu.stopping || stopRequested === cu.taskId}
                onPointerEnter={() => setHoverAct("stop")}
                onPointerLeave={() => setHoverAct((v) => (v === "stop" ? null : v))}
                onClick={(e) => {
                  e.stopPropagation();
                  e.currentTarget.blur();
                  setHoverAct(null);
                  const taskId = cu.taskId;
                  if (!taskId) return;
                  setStopRequested(taskId);
                  invoke("stop_task", { taskId }).catch(() => setStopRequested(undefined));
                }}
              >
                停止
              </button>
            </span>
          </div>
        )}
        {!showComputerUse && top && (
          <div
            ref={(node) => { bubbleRef.current = node; }}
            className={`dock-bubble n-${top.kind} ${showBubble ? "shown" : ""}`}
            onClick={() => open(top.taskId)}
            data-tip="打开对话"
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
                  data-tip="知道了"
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
                  data-tip="允许本次及后续常规操作，高风险操作仍需单独确认"
                  data-tip-side="below"
                  onClick={(e) => {
                    e.stopPropagation();
                    invoke("answer_approval", { taskId: top.taskId, allow: true, rest: true });
                  }}
                >
                  常规免问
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
        {!showComputerUse && !top && whisper && (
          <div
            ref={(node) => { bubbleRef.current = node; }}
            className={`dock-bubble n-whisper ${showBubble ? "shown" : ""}`}
            onClick={() => acceptWhisper(whisper.id)}
            data-tip="展开"
          >
            <div className="dock-bubble-line">
              <span className="dock-mark" />
              <span className="dock-text">{whisper.text}</span>
              {whisper.actionLabel && (
                <button
                  className="dock-whisper-act"
                  onClick={(e) => {
                    e.stopPropagation();
                    acceptWhisper(whisper.id);
                  }}
                >
                  {whisper.actionLabel}
                </button>
              )}
              <button
                className="dock-x"
                data-tip="不用"
                aria-label="不用"
                onClick={(e) => {
                  e.stopPropagation();
                  invoke("whisper_dismiss", { id: whisper.id, explicit: true }).catch(() => {});
                }}
              >
                <svg viewBox="0 0 16 16" width="9" height="9"><path d="M4.5 4.5l7 7M11.5 4.5l-7 7" stroke="currentColor" strokeWidth="1.8" strokeLinecap="round" /></svg>
              </button>
            </div>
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
      >
        <FairyEye key={shown} size={EYE.size} state={eyeState} glitch={visible ? eyeGlitch : null} still={!visible} />
        {landed && pres.active > 1 && <span className="dock-badge">{pres.active}</span>}
        {landed && pres.active <= 1 && (pres.deferredCount ?? 0) > 0 && <span className="dock-badge quiet">{pres.deferredCount}</span>}
      </div>
    </div>
  );
}
