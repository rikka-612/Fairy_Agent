import { useEffect, useRef, useState } from "react";
import { invoke } from "@tauri-apps/api/core";
import { FairyEye, type FairyGlitch, type FairyState } from "./FairyEye";
import "./App.css";

/** What `setup_api_key` (onboard.rs) answers. */
export type KeyCheck = { ok: boolean; hasSearch: boolean; error: string | null; warning: string | null; hotkey: string };
type SearchKeyCheck = { ok: boolean; error: string | null };

const INTRO_LINE = "Hi, I'm Fairy — your AI assistant.";

/** Check a key; network failures come back as an error message too. */
export async function checkKey(key: string, msgId: string | null = null, slot: string | null = null): Promise<KeyCheck> {
  return invoke<KeyCheck>("setup_api_key", { key, msgId, slot }).catch((e) => ({
    ok: false,
    hasSearch: false,
    error: String(e),
    warning: null,
    hotkey: "",
  }));
}

function EnterIcon() {
  return (
    <svg viewBox="0 0 18 18" width="16" height="16" fill="none" aria-hidden>
      <path
        d="M14 4.5v4a2 2 0 0 1-2 2H4.8M7.6 7.7 4.6 10.5l3 2.8"
        stroke="currentColor"
        strokeWidth="1.6"
        strokeLinecap="round"
        strokeLinejoin="round"
      />
    </svg>
  );
}

function CheckIcon() {
  return (
    <svg viewBox="0 0 16 16" width="14" height="14" fill="none" aria-hidden>
      <path d="M3.5 8.5 6.5 11.5 12.5 5" stroke="currentColor" strokeWidth="1.8" strokeLinecap="round" strokeLinejoin="round" />
    </svg>
  );
}

/**
 * First run: frameless floating Fairy eye with glitch entrance, typewriter intro,
 * and minimal pill input(s) for API key (and optional search API key when needed).
 */
export default function Welcome() {
  const [typed, setTyped] = useState("");
  const [showType, setShowType] = useState(false);
  const [showPill, setShowPill] = useState(false);
  const [key, setKey] = useState("");
  const [searchKey, setSearchKey] = useState("");
  const [phase, setPhase] = useState<"intro" | "key" | "checking" | "search" | "checkingSearch" | "leaving">("intro");
  const [error, setError] = useState<string | null>(null);
  const [glitch, setGlitch] = useState<FairyGlitch>("in");
  const keyInputRef = useRef<HTMLInputElement>(null);
  const searchInputRef = useRef<HTMLInputElement>(null);
  const errTimer = useRef<number | null>(null);

  // 1. Slow glitch-in the big eye -> 2. Slow typewriter intro -> 3. Reveal API key pill.
  useEffect(() => {
    let typeTimer: number | null = null;
    const afterGlitch = window.setTimeout(() => {
      setGlitch(null);
      setShowType(true);
      let idx = 0;
      typeTimer = window.setInterval(() => {
        idx += 1;
        setTyped(INTRO_LINE.slice(0, idx));
        if (idx >= INTRO_LINE.length) {
          if (typeTimer !== null) window.clearInterval(typeTimer);
          window.setTimeout(() => {
            setShowPill(true);
            setPhase("key");
            window.setTimeout(() => keyInputRef.current?.focus(), 60);
          }, 380);
        }
      }, 72);
    }, 1050);
    return () => {
      window.clearTimeout(afterGlitch);
      if (typeTimer !== null) window.clearInterval(typeTimer);
      if (errTimer.current !== null) window.clearTimeout(errTimer.current);
    };
  }, []);

  const flashInvalid = (targetRef: React.RefObject<HTMLInputElement | null>) => {
    setError("Invalid API key");
    setGlitch("loop");
    if (errTimer.current !== null) window.clearTimeout(errTimer.current);
    errTimer.current = window.setTimeout(() => {
      setGlitch(null);
      errTimer.current = null;
      targetRef.current?.focus();
      targetRef.current?.select();
    }, 3000);
  };

  const finishWithGlitchOut = () => {
    setError(null);
    setPhase("leaving");
    setGlitch("out");
    window.setTimeout(() => {
      invoke("setup_finish").catch(() => {});
    }, 300);
  };

  const submitPrimary = async () => {
    if (phase !== "key" || !key.trim()) return;
    if (errTimer.current !== null) {
      window.clearTimeout(errTimer.current);
      errTimer.current = null;
    }
    setError(null);
    setGlitch(null);
    setPhase("checking");
    const r = await checkKey(key);
    if (!r.ok) {
      setPhase("key");
      flashInvalid(keyInputRef);
      return;
    }
    if (r.hasSearch) {
      finishWithGlitchOut();
      return;
    }
    setPhase("search");
    window.setTimeout(() => searchInputRef.current?.focus(), 60);
  };

  const submitSearch = async () => {
    if (phase !== "search") return;
    if (!searchKey.trim()) {
      finishWithGlitchOut();
      return;
    }
    if (errTimer.current !== null) {
      window.clearTimeout(errTimer.current);
      errTimer.current = null;
    }
    setError(null);
    setGlitch(null);
    setPhase("checkingSearch");
    const r = await invoke<SearchKeyCheck>("setup_search_key", { key: searchKey }).catch((e) => ({
      ok: false,
      error: String(e),
    }));
    if (!r.ok) {
      setPhase("search");
      flashInvalid(searchInputRef);
      return;
    }
    finishWithGlitchOut();
  };

  const eyeState: FairyState =
    phase === "checking" || phase === "checkingSearch" ? "thinking" : error ? "alert" : "idle";
  const primaryDone = phase === "search" || phase === "checkingSearch" || phase === "leaving";

  return (
    <div className={`welcome${phase === "leaving" ? " leaving" : ""}`} data-tauri-drag-region>
      <button className="welcome-close" title="退出" aria-label="退出" onClick={() => invoke("welcome_close")}>
        <svg viewBox="0 0 16 16" width="10" height="10">
          <path d="M4 4l8 8M12 4l-8 8" stroke="currentColor" strokeWidth="1.7" strokeLinecap="round" />
        </svg>
      </button>

      <div className="welcome-eye" data-tauri-drag-region>
        <FairyEye size={136} state={eyeState} glitch={glitch} />
      </div>

      <p className={`welcome-type${showType ? " shown" : ""}`} data-tauri-drag-region>
        {typed}
        {showType && typed.length < INTRO_LINE.length && <span className="welcome-caret" />}
      </p>

      {showPill && (
        <div className="welcome-pills">
          <form
            className={`welcome-pill${error && !primaryDone ? " bad" : ""}${primaryDone ? " ok" : ""}`}
            onSubmit={(e) => {
              e.preventDefault();
              void submitPrimary();
            }}
          >
            <input
              ref={keyInputRef}
              type="password"
              placeholder="Enter an API key"
              value={key}
              disabled={phase !== "key"}
              onChange={(e) => {
                setKey(e.target.value);
                if (error) setError(null);
              }}
              autoComplete="off"
              spellCheck={false}
            />
            <button
              type="submit"
              className={`welcome-enter${primaryDone ? " done" : key.trim() ? " ready" : ""}`}
              disabled={phase !== "key" || !key.trim()}
              aria-label="Submit API key"
            >
              {phase === "checking" ? <span className="welcome-spinner" /> : primaryDone ? <CheckIcon /> : <EnterIcon />}
            </button>
          </form>

          {(phase === "search" || phase === "checkingSearch") && (
            <>
              <form
                className={`welcome-pill${error ? " bad" : ""}`}
                onSubmit={(e) => {
                  e.preventDefault();
                  void submitSearch();
                }}
              >
                <input
                  ref={searchInputRef}
                  type="password"
                  placeholder="Enter a search API key (e.g. DeepSeek)"
                  value={searchKey}
                  disabled={phase === "checkingSearch"}
                  onChange={(e) => {
                    setSearchKey(e.target.value);
                    if (error) setError(null);
                  }}
                  autoComplete="off"
                  spellCheck={false}
                />
                <button
                  type="submit"
                  className={`welcome-enter${searchKey.trim() ? " ready" : ""}`}
                  disabled={phase === "checkingSearch"}
                  aria-label="Submit search API key"
                >
                  {phase === "checkingSearch" ? <span className="welcome-spinner" /> : <EnterIcon />}
                </button>
              </form>
              <button
                type="button"
                className="welcome-skip"
                disabled={phase === "checkingSearch"}
                onClick={finishWithGlitchOut}
              >
                Skip for now
              </button>
            </>
          )}
        </div>
      )}

      {error && <div className="welcome-err">{error}</div>}
    </div>
  );
}

const API_KEY_PLACEHOLDERS: Partial<Record<string, string>> = {
  deep: "粘贴主对话 / 深度模型 API Key",
  fast: "粘贴轻量后台 / 短对话 API Key",
  agent: "粘贴后台干活助手 API Key",
};

/** In-chat form for a new key (Fairy's `api_key_setup`): the key never goes to the model. */
export function ApiKeyForm({ msgId, form }: { msgId: string; form: string }) {
  const [key, setKey] = useState("");
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const [ok, setOk] = useState<KeyCheck | null>(null);
  const slot = form.startsWith("apikey:") ? form.slice("apikey:".length) : null;
  if (form === "apikey_done") return <div className="mail-form done">API Key 已保存</div>;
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
    const r = await checkKey(key, msgId, slot);
    setBusy(false);
    if (!r.ok) {
      setError(r.error);
      return;
    }
    setKey("");
    setOk(r);
    window.setTimeout(() => invoke("setup_finish").catch(() => {}), 1400);
  };
  return (
    <form className="mail-form" onSubmit={submit}>
      <input
        type="password"
        placeholder={(slot && API_KEY_PLACEHOLDERS[slot]) || "粘贴主默认供应商 API Key"}
        value={key}
        onChange={(e) => setKey(e.target.value)}
        autoComplete="off"
        spellCheck={false}
      />
      <button type="submit" disabled={busy || !key.trim()}>
        {busy ? "验证中…" : "保存"}
      </button>
      {error && <div className="mail-form-err">{error}</div>}
    </form>
  );
}
