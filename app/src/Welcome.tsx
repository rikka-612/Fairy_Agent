import { useEffect, useRef, useState } from "react";
import { invoke } from "@tauri-apps/api/core";
import { FairyEye, type FairyGlitch, type FairyState } from "./FairyEye";
import "./App.css";

/** What `setup_api_key` (onboard.rs) answers. */
export type KeyCheck = { ok: boolean; error: string | null; warning: string | null; hotkey: string };

const KEY_PAGE = "https://platform.deepseek.com/api_keys";
const CHECK_STEPS = ["正在验证 API Key…", "正在检测网络…", "正在配置模型和助手…"];

/** Check a key; network failures come back as an error message too. */
export async function checkKey(key: string, msgId: string | null = null): Promise<KeyCheck> {
  return invoke<KeyCheck>("setup_api_key", { key, msgId }).catch((e) => ({ ok: false, error: String(e), warning: null, hotkey: "" }));
}

/** A pasted key looks complete enough to check right away (no extra click). */
const looksLikeKey = (s: string) => /^sk-[A-Za-z0-9_-]{16,}$/.test(s.trim());

/**
 * First run: the eye, one field for the DeepSeek API key, and nothing else. Everything
 * else is configured automatically (onboard.rs), then the app restarts and Fairy greets.
 */
export default function Welcome() {
  const [key, setKey] = useState("");
  const [phase, setPhase] = useState<"key" | "checking" | "done">("key");
  const [step, setStep] = useState(0);
  const [error, setError] = useState<string | null>(null);
  const [result, setResult] = useState<KeyCheck | null>(null);
  const [glitch, setGlitch] = useState<FairyGlitch>("in");
  const inputRef = useRef<HTMLInputElement>(null);

  useEffect(() => {
    const t = window.setTimeout(() => setGlitch(null), 360);
    inputRef.current?.focus();
    return () => clearTimeout(t);
  }, []);

  useEffect(() => {
    if (phase !== "checking") return;
    setStep(0);
    const t = window.setInterval(() => setStep((s) => Math.min(s + 1, CHECK_STEPS.length - 1)), 1100);
    return () => clearInterval(t);
  }, [phase]);

  const submit = async (value = key) => {
    if (phase === "checking" || !value.trim()) return;
    setError(null);
    setPhase("checking");
    const r = await checkKey(value);
    if (!r.ok) {
      setPhase("key");
      setError(r.error ?? "没有成功，请再试一次");
      window.setTimeout(() => inputRef.current?.select(), 0);
      return;
    }
    setResult(r);
    setPhase("done");
    // Give the user a moment to read the hotkey, then restart into the real app.
    window.setTimeout(() => invoke("setup_finish").catch(() => {}), r.warning ? 4200 : 2600);
  };

  const eye: FairyState = phase === "checking" ? "thinking" : error ? "alert" : "idle";
  const hotkey = result?.hotkey || "Alt+Space";

  return (
    <div className="welcome">
      <div className="welcome-card">
        <div className="welcome-drag" data-tauri-drag-region />
        <button className="welcome-close" title="退出" aria-label="退出" onClick={() => invoke("welcome_close")}>
          <svg viewBox="0 0 16 16" width="10" height="10">
            <path d="M4 4l8 8M12 4l-8 8" stroke="currentColor" strokeWidth="1.7" strokeLinecap="round" />
          </svg>
        </button>
        <div className="welcome-eye">
          <FairyEye size={132} state={eye} glitch={glitch} />
        </div>
        {phase !== "done" ? (
          <>
            <h1 className="welcome-title">你好，我是 Fairy</h1>
            <p className="welcome-sub">住在你桌面上的助手。只需要一个 DeepSeek API Key，其余的我来配好。</p>
            <form
              className="welcome-form"
              onSubmit={(e) => {
                e.preventDefault();
                submit();
              }}
            >
              <input
                ref={inputRef}
                className={`welcome-input ${error ? "bad" : ""}`}
                type="password"
                placeholder="粘贴 API Key（sk-…）"
                value={key}
                disabled={phase === "checking"}
                onChange={(e) => {
                  setKey(e.target.value);
                  setError(null);
                }}
                onPaste={(e) => {
                  const text = e.clipboardData.getData("text").trim();
                  if (looksLikeKey(text)) {
                    e.preventDefault();
                    setKey(text);
                    submit(text);
                  }
                }}
                autoComplete="off"
                spellCheck={false}
              />
              <button className="welcome-go" type="submit" disabled={phase === "checking" || !key.trim()}>
                {phase === "checking" ? <span className="welcome-spinner" /> : "开始"}
              </button>
            </form>
            <div className={`welcome-status ${error ? "err" : ""}`}>
              {phase === "checking" ? CHECK_STEPS[step] : error ?? ""}
            </div>
            <button className="welcome-link" onClick={() => invoke("open_link", { url: KEY_PAGE }).catch(() => {})}>
              还没有 Key？去 DeepSeek 开放平台创建一个 →
            </button>
            <p className="welcome-fine">Key 只保存在这台电脑上，只用来调用 DeepSeek。</p>
          </>
        ) : (
          <div className="welcome-done">
            <h1 className="welcome-title">准备好了</h1>
            <p className="welcome-sub">
              以后按 <kbd>{hotkey}</kbd> 随时叫我。
              <br />
              马上为你打开 Fairy…
            </p>
            {result?.warning && <div className="welcome-status warn">{result.warning}</div>}
          </div>
        )}
      </div>
    </div>
  );
}

/** In-chat form for a new key (Fairy's `api_key_setup`): the key never goes to the model. */
export function ApiKeyForm({ msgId, done }: { msgId: string; done: boolean }) {
  const [key, setKey] = useState("");
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const [ok, setOk] = useState<KeyCheck | null>(null);
  if (done) return <div className="mail-form done">API Key 已更换</div>;
  if (ok)
    return (
      <div className="mail-form done">
        新的 Key 可用，正在重启 Fairy…{ok.warning ? `（${ok.warning}）` : ""}
      </div>
    );
  const submit = async (e: React.FormEvent) => {
    e.preventDefault();
    if (busy || !key.trim()) return;
    setBusy(true);
    setError(null);
    const r = await checkKey(key, msgId);
    setBusy(false);
    if (!r.ok) {
      setError(r.error);
      return;
    }
    setKey("");
    setOk(r);
    window.setTimeout(() => invoke("setup_finish").catch(() => {}), r.warning ? 3500 : 1500);
  };
  return (
    <form className="mail-form" onSubmit={submit}>
      <input type="password" placeholder="新的 API Key（sk-…）" value={key} onChange={(e) => setKey(e.target.value)} autoComplete="off" spellCheck={false} />
      {error && <div className="mail-error">{error}</div>}
      <div className="main-approve">
        <button className="primary" type="submit" disabled={busy || !key.trim()}>
          {busy ? "正在验证…" : "更换"}
        </button>
      </div>
      <div className="mail-hint">Key 只保存在这台电脑上。验证通过后 Fairy 会自动重启一下。</div>
    </form>
  );
}
