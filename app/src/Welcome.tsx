import { useCallback, useEffect, useRef, useState } from "react";
import { ChatgptCard } from "./ChatgptCard";
import { invoke } from "@tauri-apps/api/core";
import { FairyEye, type FairyGlitch, type FairyState } from "./FairyEye";
import "./App.css";

/** What `setup_api_key` (onboard.rs) answers. */
export type KeyCheck = { ok: boolean; hasSearch: boolean; error: string | null; warning: string | null; hotkey: string };
type SearchKeyCheck = { ok: boolean; error: string | null };

type WelcomeKeyProbe = {
  ok: boolean;
  error: string | null;
  warning: string | null;
  provider: string;
  baseUrl: string;
  useProxy: boolean;
  hasSearch: boolean;
  models: string[];
  defaultModel: string;
  efforts: string[];
  defaultEffort: string;
};

type SlotId = "deep" | "agent" | "fast";

type SlotState = {
  key: string;
  probedKey: string;
  status: "idle" | "checking" | "ok" | "bad";
  provider: string;
  baseUrl: string;
  useProxy: boolean;
  hasSearch: boolean;
  models: string[];
  model: string;
  efforts: string[];
  effort: string;
};

const INTRO_LINE = "Hi, I'm Fairy — your AI assistant.";
const SEARCH_HINT = "For searching the web, I'd love DeepSeek.";
const CODEX_HINT = "Codex will do the heavy lifting on your ChatGPT plan.";

const SLOTS: Array<{ id: SlotId; placeholder: string; hint: string }> = [
  {
    id: "deep",
    placeholder: "Main chat API key",
    hint: "For chatting with me, give me your smartest model — it costs little in daily use.",
  },
  {
    id: "agent",
    placeholder: "Agent work API key",
    hint: "For heavy lifting in the background, a cost-effective model serves me best.",
  },
  {
    id: "fast",
    placeholder: "Background & quick API key",
    hint: "For quick checks & routines, give me something fast and light.",
  },
];

const EFFORT_LABELS: Record<string, string> = {
  none: "Off",
  low: "Low",
  medium: "Medium",
  high: "High",
};

function emptySlot(): SlotState {
  return {
    key: "",
    probedKey: "",
    status: "idle",
    provider: "",
    baseUrl: "",
    useProxy: false,
    hasSearch: false,
    models: [],
    model: "",
    efforts: [],
    effort: "",
  };
}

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

function ChevronIcon() {
  return (
    <svg viewBox="0 0 16 16" width="11" height="11" fill="none" aria-hidden>
      <path d="M4.5 6.2 8 9.8l3.5-3.6" stroke="currentColor" strokeWidth="1.6" strokeLinecap="round" strokeLinejoin="round" />
    </svg>
  );
}

function WelcomeSelect({
  value,
  options,
  placeholder,
  disabled,
  open,
  onToggle,
  onSelect,
  formatLabel,
  className,
}: {
  value: string;
  options: string[];
  placeholder: string;
  disabled: boolean;
  open: boolean;
  onToggle: () => void;
  onSelect: (value: string) => void;
  formatLabel?: (v: string) => string;
  className?: string;
}) {
  const display = value ? (formatLabel ? formatLabel(value) : value) : placeholder;
  return (
    <div className={`welcome-select-wrap${className ? ` ${className}` : ""}${open ? " open" : ""}`}>
      <button
        type="button"
        className={`welcome-select${disabled ? " disabled" : ""}${value ? " has-val" : ""}`}
        disabled={disabled}
        aria-expanded={open}
        title={value || placeholder}
        onClick={(e) => {
          e.stopPropagation();
          if (!disabled) onToggle();
        }}
      >
        <span className="welcome-select-label">{display}</span>
        <ChevronIcon />
      </button>
      {open && !disabled && options.length > 0 && (
        <ul className="welcome-dropdown" role="listbox" onClick={(e) => e.stopPropagation()}>
          {options.map((opt) => {
            const active = opt === value;
            return (
              <li key={opt} role="option" aria-selected={active}>
                <button
                  type="button"
                  className={active ? "active" : ""}
                  onClick={() => onSelect(opt)}
                >
                  <span className="welcome-dropdown-text">{formatLabel ? formatLabel(opt) : opt}</span>
                  {active && <CheckIcon />}
                </button>
              </li>
            );
          })}
        </ul>
      )}
    </div>
  );
}

/**
 * First run: frameless floating Fairy eye with glitch entrance, staggered 3-slot API key
 * capsules (Main Chat, Agent Work, Background & Quick) with auto-detected Model & Effort
 * dropdowns, plus a conditional 4th DeepSeek search key capsule when no DeepSeek key is used.
 */
export default function Welcome() {
  const [typed, setTyped] = useState("");
  const [targetLine, setTargetLine] = useState(INTRO_LINE);
  const [showType, setShowType] = useState(false);
  const [visibleRows, setVisibleRows] = useState(0);
  const [slots, setSlots] = useState<Record<SlotId, SlotState>>({
    deep: emptySlot(),
    agent: emptySlot(),
    fast: emptySlot(),
  });
  const [searchKey, setSearchKey] = useState("");
  const [searchStatus, setSearchStatus] = useState<"idle" | "checking" | "ok" | "bad">("idle");
  // Agent work on the user's ChatGPT plan (Sign in with ChatGPT, chatgpt.rs).
  const [useCodex, setUseCodex] = useState(false);
  const [chatgptEmail, setChatgptEmail] = useState("");
  const [signingIn, setSigningIn] = useState(false);
  const [openMenu, setOpenMenu] = useState<string | null>(null);
  const [saving, setSaving] = useState(false);
  const [leaving, setLeaving] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const [glitch, setGlitch] = useState<FairyGlitch>("in");

  const typeTimerRef = useRef<number | null>(null);
  const activeLineRef = useRef<string>("");
  const errTimerRef = useRef<number | null>(null);
  const searchPromptedRef = useRef(false);
  const inputRefs = useRef<Partial<Record<SlotId, HTMLInputElement | null>>>({});
  const searchInputRef = useRef<HTMLInputElement | null>(null);

  const startTypewriter = useCallback((line: string, charMs: number, onDone?: () => void) => {
    if (typeTimerRef.current !== null) {
      window.clearInterval(typeTimerRef.current);
      typeTimerRef.current = null;
    }
    activeLineRef.current = line;
    setTargetLine(line);
    setTyped("");
    setShowType(true);
    let idx = 0;
    typeTimerRef.current = window.setInterval(() => {
      idx += 1;
      setTyped(line.slice(0, idx));
      if (idx >= line.length) {
        if (typeTimerRef.current !== null) {
          window.clearInterval(typeTimerRef.current);
          typeTimerRef.current = null;
        }
        onDone?.();
      }
    }, charMs);
  }, []);

  const switchHint = useCallback((line: string) => {
    if (!showType || activeLineRef.current === line) return;
    startTypewriter(line, 24);
  }, [showType, startTypewriter]);

  // 1. Fairy eye glitches in (~950ms) -> 2. Pause 0.5s -> 3. Typewriter intro -> 4. Staggered 3 capsules.
  useEffect(() => {
    const timers: number[] = [];
    const afterGlitch = window.setTimeout(() => {
      setGlitch(null);
      const afterPause = window.setTimeout(() => {
        startTypewriter(INTRO_LINE, 56, () => {
          timers.push(window.setTimeout(() => setVisibleRows(1), 240));
          timers.push(window.setTimeout(() => setVisibleRows(2), 480));
          timers.push(window.setTimeout(() => setVisibleRows(3), 720));
        });
      }, 500);
      timers.push(afterPause);
    }, 950);
    timers.push(afterGlitch);
    return () => {
      timers.forEach((t) => window.clearTimeout(t));
      if (typeTimerRef.current !== null) window.clearInterval(typeTimerRef.current);
      if (errTimerRef.current !== null) window.clearTimeout(errTimerRef.current);
    };
  }, [startTypewriter]);

  // Already signed in with ChatGPT (an earlier run): agent work uses the plan.
  useEffect(() => {
    invoke<{ signedIn: boolean; planUsage: boolean; email: string }>("chatgpt_status")
      .then((s) => {
        if (s.signedIn && s.planUsage) {
          setUseCodex(true);
          setChatgptEmail(s.email);
        }
      })
      .catch(() => {});
  }, []);

  const continueWithChatgpt = async () => {
    setOpenMenu(null);
    if (error) setError(null);
    setSigningIn(true);
    switchHint("Finish signing in with ChatGPT in your browser.");
    try {
      const s = await invoke<{ signedIn: boolean; planUsage: boolean; email: string }>("chatgpt_sign_in");
      if (!s.planUsage) throw new Error("ChatGPT plan usage was not allowed");
      setChatgptEmail(s.email);
      setUseCodex(true);
      switchHint(CODEX_HINT);
    } catch (e) {
      flashError(String(e));
    } finally {
      setSigningIn(false);
    }
  };

  // Close open dropdown on outside click or Escape.
  useEffect(() => {
    if (!openMenu) return;
    const onDown = () => setOpenMenu(null);
    const onKey = (e: KeyboardEvent) => {
      if (e.key === "Escape") setOpenMenu(null);
    };
    document.addEventListener("click", onDown);
    document.addEventListener("keydown", onKey);
    return () => {
      document.removeEventListener("click", onDown);
      document.removeEventListener("keydown", onKey);
    };
  }, [openMenu]);

  const agentReady = useCodex || slots.agent.status === "ok";
  const allThreeDone = slots.deep.status === "ok" && agentReady && slots.fast.status === "ok";
  const hasDeepSeek = slots.deep.hasSearch || (!useCodex && slots.agent.hasSearch) || slots.fast.hasSearch;
  const needSearch = allThreeDone && !hasDeepSeek;

  useEffect(() => {
    if (needSearch && !searchPromptedRef.current) {
      searchPromptedRef.current = true;
      startTypewriter(SEARCH_HINT, 24);
      window.setTimeout(() => searchInputRef.current?.focus(), 140);
    } else if (!needSearch) {
      searchPromptedRef.current = false;
    }
  }, [needSearch, startTypewriter]);

  const flashError = (msg: string) => {
    setError(msg);
    setGlitch("loop");
    if (errTimerRef.current !== null) window.clearTimeout(errTimerRef.current);
    errTimerRef.current = window.setTimeout(() => {
      setGlitch(null);
      errTimerRef.current = null;
    }, 2400);
  };

  const probeSlot = async (slotId: SlotId, rawKey?: string) => {
    const key = (rawKey ?? slots[slotId].key).trim();
    if (!key) return;
    if (slots[slotId].status === "checking") return;
    if (slots[slotId].status === "ok" && slots[slotId].probedKey === key) return;

    setError(null);
    setGlitch(null);
    setSlots((prev) => ({
      ...prev,
      [slotId]: { ...prev[slotId], status: "checking" },
    }));

    const r = await invoke<WelcomeKeyProbe>("probe_welcome_key", { key, slot: slotId }).catch((e) => ({
      ok: false,
      error: String(e),
      warning: null,
      provider: "",
      baseUrl: "",
      useProxy: false,
      hasSearch: false,
      models: [],
      defaultModel: "",
      efforts: [],
      defaultEffort: "",
    }));

    if (!r.ok) {
      setSlots((prev) => ({
        ...prev,
        [slotId]: { ...prev[slotId], status: "bad", probedKey: "", models: [], model: "", efforts: [], effort: "", hasSearch: false },
      }));
      flashError(r.error || "Invalid API key");
      return;
    }

    setSlots((prev) => ({
      ...prev,
      [slotId]: {
        ...prev[slotId],
        probedKey: key,
        status: "ok",
        provider: r.provider,
        baseUrl: r.baseUrl,
        useProxy: r.useProxy,
        hasSearch: r.hasSearch,
        models: r.models,
        model: r.defaultModel,
        efforts: r.efforts,
        effort: r.defaultEffort,
      },
    }));
  };

  const submitSearch = async () => {
    const key = searchKey.trim();
    if (!key || searchStatus === "checking") return;
    setError(null);
    setGlitch(null);
    setSearchStatus("checking");
    const r = await invoke<SearchKeyCheck>("setup_search_key", { key }).catch((e) => ({
      ok: false,
      error: String(e),
    }));
    if (!r.ok) {
      setSearchStatus("bad");
      flashError(r.error || "Invalid DeepSeek API key");
      return;
    }
    setSearchStatus("ok");
  };

  const finishSetup = async (skipSearch = false) => {
    if (saving || !allThreeDone) return;
    setSaving(true);
    setError(null);
    try {
      await invoke("save_welcome_config", {
        input: {
          deep: {
            apiKey: slots.deep.key,
            provider: slots.deep.provider,
            baseUrl: slots.deep.baseUrl,
            useProxy: slots.deep.useProxy,
            model: slots.deep.model,
            effort: slots.deep.effort,
          },
          agent: useCodex ? null : {
            apiKey: slots.agent.key,
            provider: slots.agent.provider,
            baseUrl: slots.agent.baseUrl,
            useProxy: slots.agent.useProxy,
            model: slots.agent.model,
            effort: slots.agent.effort,
          },
          agentBackend: useCodex ? "codex" : "dsh",
          fast: {
            apiKey: slots.fast.key,
            provider: slots.fast.provider,
            baseUrl: slots.fast.baseUrl,
            useProxy: slots.fast.useProxy,
            model: slots.fast.model,
            effort: slots.fast.effort,
          },
          searchKey: !skipSearch && searchStatus === "ok" ? searchKey.trim() : null,
        },
      });
      setLeaving(true);
      setGlitch("out");
      window.setTimeout(() => {
        invoke("setup_finish").catch(() => {});
      }, 300);
    } catch (e) {
      setSaving(false);
      flashError(String(e));
    }
  };

  const anyChecking =
    slots.deep.status === "checking" ||
    slots.agent.status === "checking" ||
    slots.fast.status === "checking" ||
    searchStatus === "checking" ||
    saving;
  const eyeState: FairyState = anyChecking ? "thinking" : error ? "alert" : "idle";

  return (
    <div className={`welcome${leaving ? " leaving" : ""}`} data-tauri-drag-region>
      <button className="welcome-close" title="退出" aria-label="退出" onClick={() => invoke("welcome_close")}>
        <svg viewBox="0 0 16 16" width="10" height="10">
          <path d="M4 4l8 8M12 4l-8 8" stroke="currentColor" strokeWidth="1.7" strokeLinecap="round" />
        </svg>
      </button>

      <div className="welcome-eye" data-tauri-drag-region>
        <FairyEye size={124} state={eyeState} glitch={glitch} />
      </div>

      <p className={`welcome-type${showType ? " shown" : ""}`} data-tauri-drag-region>
        {typed}
        {showType && typed.length < targetLine.length && <span className="welcome-caret" />}
      </p>

      {visibleRows > 0 && (
        <div className="welcome-rows">
          {SLOTS.map((meta, idx) => {
            if (idx >= visibleRows) return null;
            const s = slots[meta.id];
            const isAgentCodex = meta.id === "agent" && useCodex;
            const ok = isAgentCodex || s.status === "ok";
            const checking = !isAgentCodex && s.status === "checking";
            const bad = !isAgentCodex && s.status === "bad";
            const modelMenuKey = `${meta.id}:model`;
            const effortMenuKey = `${meta.id}:effort`;
            const rowOpen = openMenu === modelMenuKey || openMenu === effortMenuKey;
            return (
              <div className={`welcome-row${rowOpen ? " open-row" : ""}`} key={meta.id}>
                <form
                  className={`welcome-pill${bad ? " bad" : ""}${ok ? " ok" : ""}`}
                  onSubmit={(e) => {
                    e.preventDefault();
                    if (!isAgentCodex) void probeSlot(meta.id);
                  }}
                >
                  {isAgentCodex ? (
                    <div
                      className="welcome-codex-active"
                      onClick={() => switchHint(CODEX_HINT)}
                    >
                      <span className="welcome-codex-label">ChatGPT{chatgptEmail ? ` · ${chatgptEmail}` : ""}</span>
                      <button
                        type="button"
                        className="welcome-codex-toggle"
                        disabled={saving}
                        onClick={(e) => {
                          e.stopPropagation();
                          setUseCodex(false);
                          setChatgptEmail("");
                          invoke("chatgpt_sign_out").catch(() => {});
                          switchHint(meta.hint);
                          window.setTimeout(() => inputRefs.current.agent?.focus(), 40);
                        }}
                      >
                        API key
                      </button>
                      <span className="welcome-enter done"><CheckIcon /></span>
                    </div>
                  ) : (
                    <>
                      <input
                        ref={(el) => { inputRefs.current[meta.id] = el; }}
                        type="password"
                        placeholder={meta.placeholder}
                        value={s.key}
                        disabled={checking || saving}
                        onFocus={() => switchHint(meta.hint)}
                        onClick={() => switchHint(meta.hint)}
                        onChange={(e) => {
                          const nextKey = e.target.value;
                          if (error) setError(null);
                          setSlots((prev) => ({
                            ...prev,
                            [meta.id]: {
                              ...prev[meta.id],
                              key: nextKey,
                              status: nextKey.trim() === prev[meta.id].probedKey && prev[meta.id].probedKey ? "ok" : "idle",
                            },
                          }));
                        }}
                        onBlur={(e) => {
                          const trimmed = e.target.value.trim();
                          if (trimmed.length >= 12 && trimmed !== s.probedKey) {
                            void probeSlot(meta.id, trimmed);
                          }
                        }}
                        autoComplete="off"
                        spellCheck={false}
                      />
                      {meta.id === "agent" && !s.key.trim() && (
                        <button
                          type="button"
                          className="welcome-codex-toggle"
                          disabled={saving || signingIn}
                          onClick={() => void continueWithChatgpt()}
                        >
                          {signingIn ? "Waiting…" : "Continue with ChatGPT"}
                        </button>
                      )}
                      <button
                        type="submit"
                        className={`welcome-enter${ok ? " done" : s.key.trim() ? " ready" : ""}`}
                        disabled={checking || saving || !s.key.trim()}
                        aria-label={`Verify ${meta.placeholder}`}
                      >
                        {checking ? <span className="welcome-spinner" /> : ok ? <CheckIcon /> : <EnterIcon />}
                      </button>
                    </>
                  )}
                </form>

                <WelcomeSelect
                  className="welcome-select-model"
                  value={isAgentCodex ? "Codex CLI" : s.model}
                  options={isAgentCodex ? ["Codex CLI"] : s.models}
                  placeholder="Model"
                  disabled={isAgentCodex || !ok || saving}
                  open={openMenu === modelMenuKey}
                  onToggle={() => setOpenMenu((cur) => (cur === modelMenuKey ? null : modelMenuKey))}
                  onSelect={(model) => {
                    setSlots((prev) => ({ ...prev, [meta.id]: { ...prev[meta.id], model } }));
                    setOpenMenu(null);
                  }}
                />

                <WelcomeSelect
                  className="welcome-select-effort"
                  value={isAgentCodex ? "Auto" : s.effort}
                  options={isAgentCodex ? ["Auto"] : s.efforts}
                  placeholder="Effort"
                  disabled={isAgentCodex || !ok || saving}
                  open={openMenu === effortMenuKey}
                  onToggle={() => setOpenMenu((cur) => (cur === effortMenuKey ? null : effortMenuKey))}
                  formatLabel={(v) => EFFORT_LABELS[v] ?? v}
                  onSelect={(effort) => {
                    setSlots((prev) => ({ ...prev, [meta.id]: { ...prev[meta.id], effort } }));
                    setOpenMenu(null);
                  }}
                />
              </div>
            );
          })}

          {needSearch && (
            <div className="welcome-row welcome-row-search">
              <form
                className={`welcome-pill${searchStatus === "bad" ? " bad" : ""}${searchStatus === "ok" ? " ok" : ""}`}
                onSubmit={(e) => {
                  e.preventDefault();
                  void submitSearch();
                }}
              >
                <input
                  ref={searchInputRef}
                  type="password"
                  placeholder="Search API key (DeepSeek recommended)"
                  value={searchKey}
                  disabled={searchStatus === "checking" || saving}
                  onFocus={() => switchHint(SEARCH_HINT)}
                  onClick={() => switchHint(SEARCH_HINT)}
                  onChange={(e) => {
                    setSearchKey(e.target.value);
                    if (searchStatus !== "idle") setSearchStatus("idle");
                    if (error) setError(null);
                  }}
                  autoComplete="off"
                  spellCheck={false}
                />
                <button
                  type="submit"
                  className={`welcome-enter${searchStatus === "ok" ? " done" : searchKey.trim() ? " ready" : ""}`}
                  disabled={searchStatus === "checking" || saving || !searchKey.trim()}
                  aria-label="Verify search API key"
                >
                  {searchStatus === "checking" ? <span className="welcome-spinner" /> : searchStatus === "ok" ? <CheckIcon /> : <EnterIcon />}
                </button>
              </form>
            </div>
          )}

          {allThreeDone && (
            <div className="welcome-actions">
              <button
                type="button"
                className="welcome-start"
                disabled={saving || (needSearch && searchStatus === "checking")}
                onClick={() => void finishSetup(false)}
              >
                {saving ? "Starting…" : needSearch && searchStatus !== "ok" ? "Skip & Start" : "Start Fairy"}
              </button>
            </div>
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
  const keyForm = (
    <form className="mail-form" onSubmit={submit}>
      {slot === "agent" && <div className="mail-form-note">或者用 API Key（DeepSeek 等支持 Responses API 的模型）；用 ChatGPT 时，套餐额度用完也会改用它。</div>}
      <input
        type="password"
        placeholder={(slot && API_KEY_PLACEHOLDERS[slot]) || "粘贴主默认供应商 API Key"}
        value={key}
        onChange={(e) => setKey(e.target.value)}
        autoFocus={slot !== "agent"}
      />
      <button type="submit" disabled={busy || !key.trim()}>{busy ? "检查中…" : "确认"}</button>
      {error && <div className="mail-err">{error}</div>}
    </form>
  );
  // Agent work: the ChatGPT plan first, the API key as the alternative and fallback.
  if (slot === "agent") {
    return (
      <>
        <ChatgptCard />
        {keyForm}
      </>
    );
  }
  return keyForm;
}
