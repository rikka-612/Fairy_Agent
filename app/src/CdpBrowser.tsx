import { useCallback, useEffect, useRef, useState } from "react";
import { invoke } from "@tauri-apps/api/core";
import "./App.css";

type BrowserState = {
  active: boolean;
  handoff?: string | null;
  url?: string;
  title?: string;
  image?: string;
  width?: number;
  height?: number;
};

const SPECIAL_KEYS = ["Enter", "Backspace", "Tab", "Escape", "Delete", "ArrowUp", "ArrowDown", "ArrowLeft", "ArrowRight", "Home", "End", "PageUp", "PageDown"];

export default function CdpBrowser() {
  const [state, setState] = useState<BrowserState>({ active: false });
  const [urlInput, setUrlInput] = useState("");
  const [editingUrl, setEditingUrl] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const imgRef = useRef<HTMLImageElement>(null);
  // Keyboard input lands in a hidden textarea, so the system input method (Chinese,
  // Japanese...) and paste work as in any text field; what it receives is forwarded.
  const sinkRef = useRef<HTMLTextAreaElement>(null);
  const composing = useRef(false);
  // Input goes to the page strictly in the order it was typed.
  const queue = useRef<Promise<unknown>>(Promise.resolve());

  const poll = useCallback(async () => {
    try {
      const next = await invoke<BrowserState>("cdp_browser_state");
      setState(next);
      if (!editingUrl && next.url) setUrlInput(next.url);
      setError(null);
    } catch (e) {
      setError(String(e));
    }
  }, [editingUrl]);

  useEffect(() => {
    let alive = true;
    let timer: number | undefined;
    const tick = async () => {
      await poll();
      if (alive) timer = window.setTimeout(tick, 380);
    };
    tick();
    return () => {
      alive = false;
      if (timer) clearTimeout(timer);
    };
  }, [poll]);

  const enqueue = (command: string, args: Record<string, unknown>) => {
    queue.current = queue.current
      .then(() => invoke(command, args))
      .catch(() => {})
      .then(() => { setTimeout(poll, 100); });
  };

  const focusSink = () => sinkRef.current?.focus({ preventScroll: true });

  const toNorm = (e: React.MouseEvent | React.WheelEvent) => {
    const img = imgRef.current;
    if (!img) return null;
    const r = img.getBoundingClientRect();
    if (r.width <= 1 || r.height <= 1) return null;
    const x = Math.max(0, Math.min(1000, ((e.clientX - r.left) / r.width) * 1000));
    const y = Math.max(0, Math.min(1000, ((e.clientY - r.top) / r.height) * 1000));
    return { x, y };
  };

  const onCanvasMouseDown = (e: React.MouseEvent) => {
    e.preventDefault();
    focusSink();
    const pt = toNorm(e);
    if (!pt || !state.active) return;
    const button = e.button === 2 ? "right" : e.button === 1 ? "middle" : "left";
    enqueue("cdp_browser_click", { x: pt.x, y: pt.y, button });
  };

  const onCanvasWheel = (e: React.WheelEvent) => {
    const pt = toNorm(e);
    if (!pt || !state.active) return;
    enqueue("cdp_browser_scroll", { x: pt.x, y: pt.y, dx: Math.round(e.deltaX), dy: Math.round(e.deltaY) });
  };

  const sendText = (text: string) => {
    if (text && state.active) enqueue("cdp_browser_type", { text });
  };

  const onSinkKeyDown = (e: React.KeyboardEvent<HTMLTextAreaElement>) => {
    if (!state.active || composing.current || e.nativeEvent.isComposing || e.keyCode === 229) return;
    const mods: string[] = [];
    if (e.ctrlKey) mods.push("ctrl");
    if (e.metaKey) mods.push("cmd");
    if (e.altKey) mods.push("alt");
    if (e.shiftKey) mods.push("shift");
    const shortcut = e.ctrlKey || e.metaKey;
    // Paste goes through the textarea and arrives as text, from the real clipboard.
    if (shortcut && e.key.toLowerCase() === "v") return;
    if (SPECIAL_KEYS.includes(e.key) || (shortcut && e.key.length === 1)) {
      e.preventDefault();
      enqueue("cdp_browser_key", { key: e.key, modifiers: mods });
    }
    // Printable keys fall through to the input event.
  };

  const onSinkInput = (e: React.FormEvent<HTMLTextAreaElement>) => {
    if (composing.current) return;
    const sink = e.currentTarget;
    sendText(sink.value);
    sink.value = "";
  };

  const onCompositionEnd = (e: React.CompositionEvent<HTMLTextAreaElement>) => {
    composing.current = false;
    const sink = e.currentTarget;
    sendText(e.data || sink.value);
    sink.value = "";
  };

  const navigate = async (target: string) => {
    let url = target.trim();
    if (!url) return;
    if (url !== "back" && url !== "reload" && !/^https?:\/\//i.test(url)) {
      url = `https://${url}`;
    }
    setEditingUrl(false);
    await invoke("cdp_browser_navigate", { url }).catch((e) => setError(String(e)));
    setTimeout(poll, 200);
  };

  const resumeFairy = async () => {
    await invoke("cdp_browser_resume").catch(() => {});
    setTimeout(poll, 150);
  };

  return (
    <div className="cdpb">
      <div className="cdpb-bar">
        <button type="button" className="cdpb-btn" disabled={!state.active} onClick={() => navigate("back")} title="后退">←</button>
        <button type="button" className="cdpb-btn" disabled={!state.active} onClick={() => navigate("reload")} title="刷新">↻</button>
        <form
          className="cdpb-url-form"
          onSubmit={(e) => {
            e.preventDefault();
            navigate(urlInput);
          }}
        >
          <input
            className="cdpb-url"
            value={urlInput}
            placeholder="输入网址…"
            disabled={!state.active}
            onFocus={() => setEditingUrl(true)}
            onBlur={() => setEditingUrl(false)}
            onChange={(e) => setUrlInput(e.target.value)}
          />
        </form>
        <span className="cdpb-badge">{state.active ? "后台 CDP 运行中" : "空闲"}</span>
      </div>

      {state.handoff && (
        <div className="cdpb-handoff">
          <span className="cdpb-handoff-text">Fairy 请求协助：{state.handoff}</span>
          <button type="button" className="cdpb-resume" onClick={resumeFairy}>
            我已完成，让 Fairy 继续
          </button>
        </div>
      )}

      {error && <div className="cdpb-err">{error}</div>}

      <div className="cdpb-stage" onClick={focusSink} onContextMenu={(e) => e.preventDefault()} style={{ position: "relative" }}>
        <textarea
          ref={sinkRef}
          aria-label="向网页输入文字"
          autoCapitalize="off"
          autoCorrect="off"
          spellCheck={false}
          onKeyDown={onSinkKeyDown}
          onInput={onSinkInput}
          onCompositionStart={() => { composing.current = true; }}
          onCompositionEnd={onCompositionEnd}
          style={{ position: "absolute", left: 12, bottom: 12, width: 1, height: 1, opacity: 0, padding: 0, border: 0, resize: "none" }}
        />
        {state.active && state.image ? (
          <img
            ref={imgRef}
            className="cdpb-img"
            src={state.image}
            alt={state.title || "Fairy 内置浏览器"}
            draggable={false}
            onMouseDown={onCanvasMouseDown}
            onWheel={onCanvasWheel}
          />
        ) : (
          <div className="cdpb-empty">
            {state.active ? "正在加载页面画面…" : "当前没有运行中的 Fairy 后台浏览器任务。"}
          </div>
        )}
      </div>
    </div>
  );
}
