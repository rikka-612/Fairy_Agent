import { useCallback, useEffect, useLayoutEffect, useRef, useState } from "react";
import { Channel, invoke } from "@tauri-apps/api/core";
import { listen } from "@tauri-apps/api/event";
import MarkdownIt from "markdown-it";
import texmath from "markdown-it-texmath";
import katex from "katex";
import "katex/dist/katex.min.css";
import "./App.css";

const md = new MarkdownIt({ linkify: true, breaks: true }).use(texmath, {
  engine: katex,
  delimiters: "dollars",
  katexOptions: { throwOnError: false },
});

type Snapshot = { app: string; windowTitle: string; selectedText: string; note: string | null };
type Turn = { question: string; answer: string; model: string; context: Snapshot | null };
type PanelState = {
  snapshot: Snapshot;
  continued: boolean;
  canResume: boolean;
  turns: Turn[];
  pinned: boolean;
  model: string;
  deepModel: string;
  hasApiKey: boolean;
};
type StreamEvent =
  | { kind: "reasoning"; text: string }
  | { kind: "delta"; text: string }
  | { kind: "done"; content: string; ttftMs: number | null; totalMs: number }
  | { kind: "error"; message: string };

type Live = { question: string; answer: string; reasoning: string; deep: boolean; error?: string };

function Markdown({ text }: { text: string }) {
  return <div className="md" dangerouslySetInnerHTML={{ __html: md.render(text) }} />;
}

export default function App() {
  const [state, setState] = useState<PanelState | null>(null);
  const [input, setInput] = useState("");
  const [includeContext, setIncludeContext] = useState(true);
  const [live, setLive] = useState<Live | null>(null);
  const [streaming, setStreaming] = useState(false);
  const [metrics, setMetrics] = useState<string>("");
  const inputRef = useRef<HTMLTextAreaElement>(null);
  const scrollRef = useRef<HTMLDivElement>(null);

  const refresh = useCallback(async (s?: PanelState) => {
    setState(s ?? (await invoke<PanelState>("panel_state")));
  }, []);

  useEffect(() => {
    const un = listen("panel:open", () => {
      setInput("");
      setIncludeContext(true);
      setLive(null);
      setMetrics("");
      refresh();
      setTimeout(() => inputRef.current?.focus(), 0);
    });
    refresh();
    return () => {
      un.then((f) => f());
    };
  }, [refresh]);

  useLayoutEffect(() => {
    scrollRef.current?.scrollTo({ top: scrollRef.current.scrollHeight });
  }, [state?.turns.length, live?.answer, live?.reasoning]);

  const send = async (deep: boolean) => {
    const question = input.trim();
    if (!question || streaming) return;
    setInput("");
    setStreaming(true);
    setMetrics("");
    let answer = "";
    let reasoning = "";
    let frame = 0;
    const flush = () => {
      frame = 0;
      setLive((l) => (l ? { ...l, answer, reasoning } : l));
    };
    setLive({ question, answer: "", reasoning: "", deep });
    const channel = new Channel<StreamEvent>();
    channel.onmessage = (ev) => {
      if (ev.kind === "delta") answer += ev.text;
      else if (ev.kind === "reasoning") reasoning += ev.text;
      else if (ev.kind === "error") setLive((l) => (l ? { ...l, error: ev.message } : l));
      else if (ev.kind === "done")
        setMetrics(`首字 ${ev.ttftMs ?? "–"} ms · 完成 ${ev.totalMs} ms`);
      if (!frame) frame = requestAnimationFrame(flush);
    };
    try {
      await invoke("ask", { question, deep, includeContext, onEvent: channel });
    } catch (e) {
      setLive((l) => (l ? { ...l, error: String(e) } : l));
    }
    cancelAnimationFrame(frame);
    flush();
    setStreaming(false);
    const next = await invoke<PanelState>("panel_state");
    setState(next);
    // Keep the live turn only if it failed (it was not added to history).
    setLive((l) => (l?.error ? l : null));
  };

  const onKeyDown = async (e: React.KeyboardEvent<HTMLTextAreaElement>) => {
    if (e.nativeEvent.isComposing) return;
    if (e.key === "Enter" && !e.shiftKey) {
      e.preventDefault();
      send(e.metaKey || e.ctrlKey);
    } else if (e.key === "Escape") {
      e.preventDefault();
      if (streaming) invoke("stop");
      else invoke("hide_panel");
    } else if (e.key === "ArrowUp" && !input && state?.canResume && !state.continued) {
      e.preventDefault();
      refresh(await invoke<PanelState>("resume_previous"));
    }
  };

  const snap = state?.snapshot;
  const hasContext = !!snap && !!(snap.app || snap.windowTitle || snap.selectedText);
  const turns = state?.turns ?? [];

  return (
    <div className="card">
      <header className="bar">
        <div className="chips">
          {snap?.note && <span className="chip warn">{snap.note}</span>}
          {hasContext && (
            <button
              className={`chip ctx ${includeContext ? "on" : "off"}`}
              title="点击切换是否把屏幕上下文发给模型"
              onClick={() => setIncludeContext((v) => !v)}
            >
              {snap!.app || "未知应用"}
              {snap!.windowTitle && <span className="dim"> · {snap!.windowTitle}</span>}
              {snap!.selectedText && <span className="sel">选区 {snap!.selectedText.length} 字</span>}
            </button>
          )}
          {state?.continued && turns.length > 0 && <span className="chip dim">接着上次对话</span>}
          {state?.canResume && !state.continued && <span className="chip dim">↑ 继续上次</span>}
        </div>
        <div className="actions">
          <button
            title="新对话"
            onClick={async () => {
              setLive(null);
              refresh(await invoke<PanelState>("new_conversation"));
            }}
          >
            ＋
          </button>
          <button
            className={state?.pinned ? "active" : ""}
            title="钉住：失去焦点时不收起"
            onClick={async () => {
              await invoke("set_pinned", { pinned: !state?.pinned });
              refresh();
            }}
          >
            📌
          </button>
        </div>
      </header>

      <div className="scroll" ref={scrollRef}>
        {state && !state.hasApiKey && (
          <div className="notice">还没有 API Key：在 config.json 里填 api_key，或设置环境变量 DEEPSEEK_API_KEY 后重启。</div>
        )}
        {turns.map((t, i) => (
          <section className="turn" key={i}>
            <div className="q">{t.question}</div>
            <Markdown text={t.answer} />
            <footer className="turn-foot">
              <span>{t.model}</span>
              <button onClick={() => navigator.clipboard.writeText(t.answer)}>复制</button>
            </footer>
          </section>
        ))}
        {live && (
          <section className="turn">
            <div className="q">{live.question}</div>
            {live.reasoning && !live.answer && (
              <div className="thinking">思考中… {live.reasoning.length} 字</div>
            )}
            {live.answer ? <Markdown text={live.answer} /> : !live.error && !live.reasoning && <div className="thinking">…</div>}
            {live.error && <div className="error">{live.error}</div>}
          </section>
        )}
      </div>

      <footer className="input">
        <textarea
          ref={inputRef}
          rows={2}
          value={input}
          placeholder={turns.length ? "继续追问…" : "问点什么…"}
          onChange={(e) => setInput(e.target.value)}
          onKeyDown={onKeyDown}
        />
        <div className="hint">
          <span>Enter 发送 · ⌘/Ctrl+Enter 深度（{state?.deepModel}） · Esc {streaming ? "停止" : "收起"}</span>
          <span>{metrics}</span>
        </div>
      </footer>
    </div>
  );
}
