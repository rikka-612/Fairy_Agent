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

const INTRO_LINE = "Hi, I'm Fairy. Let's get you set up.";
const CHOOSE_LINE = "How should I think? Sign in with ChatGPT, or bring your own keys.";
const KEYS_LINE = "One key per job. They can come from different providers.";
const SIGNING_IN_LINE = "Finish signing in with ChatGPT in your browser.";
const SEARCH_HINT = "One more thing: a DeepSeek key lets me search the web.";
const BACKUP_HINT = "Want a backup API key, in case your ChatGPT plan runs out?";
const CODEX_HINT = "Your ChatGPT plan now powers everything: chat, agent work, and the quiet stuff.";

const CODEX_DEFAULT = "Codex default";

const SLOTS: Array<{ id: SlotId; placeholder: string; hint: string }> = [
  {
    id: "deep",
    placeholder: "Main chat API key",
    hint: "For our chats, give me your smartest model. Everyday use costs little.",
  },
  {
    id: "agent",
    placeholder: "Agents & browsing API key",
    hint: "For agent work, browsing and short chats, a capable, affordable model is ideal.",
  },
  {
    id: "fast",
    placeholder: "Background API key",
    hint: "For background checks and routines, something fast and light is perfect.",
  },
];

const EFFORT_LABELS: Record<string, string> = {
  none: "Off",
  Auto: "Default",
  low: "Light",
  medium: "Balanced",
  high: "Deep",
};

/** What a ChatGPT sign-in starts with (chatgpt.rs keeps the same defaults). */
const PLAN_DEFAULTS = { deep: "gpt-6.2-sol", deepEffort: "high", codex: "gpt-6.2-sol", codexEffort: "medium", fast: "gpt-6.1-terra", fastEffort: "medium" };

/** On the ChatGPT plan, the rows name the work, not the provider. */
const PLAN_ROW_LABELS: Record<SlotId, string> = { deep: "Our chats", agent: "Agents, browsing & short chats", fast: "Background work" };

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
  // First a choice (ChatGPT or API keys), then the key rows.
  const [stage, setStage] = useState<"choose" | "keys">("choose");
  const [choiceShown, setChoiceShown] = useState(false);
  const [slots, setSlots] = useState<Record<SlotId, SlotState>>({
    deep: emptySlot(),
    agent: emptySlot(),
    fast: emptySlot(),
  });
  const [searchKey, setSearchKey] = useState("");
  const [searchStatus, setSearchStatus] = useState<"idle" | "checking" | "ok" | "bad">("idle");
  // ChatGPT plan (Sign in with ChatGPT, chatgpt.rs): powers all 3 slots when signed in.
  const [useCodex, setUseCodex] = useState(false);
  const [chatgptEmail, setChatgptEmail] = useState("");
  const [chatgptModels, setChatgptModels] = useState<string[]>([]);
  const [chatgptDeepModel, setChatgptDeepModel] = useState(PLAN_DEFAULTS.deep);
  const [chatgptFastModel, setChatgptFastModel] = useState(PLAN_DEFAULTS.fast);
  const [chatgptModelNames, setChatgptModelNames] = useState<Record<string, string>>({});
  // Signed in: the model rows stay folded unless the user wants to pick.
  const [customize, setCustomize] = useState(false);
  // Codex tasks and short chats on the plan ("Codex default": Codex's own pick).
  const [chatgptCodexModel, setChatgptCodexModel] = useState(CODEX_DEFAULT);
  const [chatgptCodexEffort, setChatgptCodexEffort] = useState(PLAN_DEFAULTS.codexEffort);
  const [chatgptDeepEffort, setChatgptDeepEffort] = useState(PLAN_DEFAULTS.deepEffort);
  const [chatgptFastEffort, setChatgptFastEffort] = useState(PLAN_DEFAULTS.fastEffort);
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

  const rowTimers = useRef<number[]>([]);
  const keysShown = useRef(false);
  /** Show the key rows one after another, with `line` typed above them. */
  const showKeys = useCallback((line: string) => {
    keysShown.current = true;
    setStage("keys");
    setVisibleRows(0);
    rowTimers.current.forEach((t) => window.clearTimeout(t));
    rowTimers.current = [1, 2, 3].map((n) => window.setTimeout(() => setVisibleRows(n), 120 + n * 200));
    startTypewriter(line, 26);
  }, [startTypewriter]);

  // 1. Fairy eye glitches in (~950ms) -> 2. Pause 0.5s -> 3. Typewriter intro and the
  // choice -> 4. Staggered key rows once one is picked.
  useEffect(() => {
    const timers: number[] = [];
    const afterGlitch = window.setTimeout(() => {
      setGlitch(null);
      const afterPause = window.setTimeout(() => {
        if (keysShown.current) return; // already signed in from an earlier run
        startTypewriter(INTRO_LINE, 52, () => {
          timers.push(window.setTimeout(() => {
            if (keysShown.current || activeLineRef.current !== INTRO_LINE) return; // already moved on
            startTypewriter(CHOOSE_LINE, 30, () => setChoiceShown(true));
          }, 1600));
        });
      }, 500);
      timers.push(afterPause);
    }, 950);
    timers.push(afterGlitch);
    return () => {
      timers.forEach((t) => window.clearTimeout(t));
      rowTimers.current.forEach((t) => window.clearTimeout(t));
      if (typeTimerRef.current !== null) window.clearInterval(typeTimerRef.current);
      if (errTimerRef.current !== null) window.clearTimeout(errTimerRef.current);
    };
  }, [startTypewriter]);

  const fetchChatgptModels = useCallback(() => {
    invoke<{
      models: Array<{ slug: string; displayName: string }>;
      defaultDeep: string;
      defaultFast: string;
      currentDeep: string;
      currentFast: string;
      currentCodex: string;
    }>("chatgpt_models")
      .then((res) => {
        const slugs = res.models.map((m) => m.slug);
        if (slugs.length > 0) setChatgptModels(slugs);
        setChatgptModelNames(Object.fromEntries(res.models.map((m) => [m.slug, m.displayName || m.slug])));
        setChatgptDeepModel(res.defaultDeep || res.currentDeep || PLAN_DEFAULTS.deep);
        setChatgptFastModel(res.defaultFast || res.currentFast || PLAN_DEFAULTS.fast);
        setChatgptCodexModel(res.currentCodex || (slugs.includes(PLAN_DEFAULTS.codex) ? PLAN_DEFAULTS.codex : CODEX_DEFAULT));
      })
      .catch(() => {});
  }, []);

  // Already signed in with ChatGPT (an earlier run): all slots can use the plan.
  useEffect(() => {
    invoke<{ signedIn: boolean; planUsage: boolean; email: string }>("chatgpt_status")
      .then((s) => {
        if (s.signedIn && s.planUsage) {
          setUseCodex(true);
          setChatgptEmail(s.email);
          fetchChatgptModels();
          showKeys(BACKUP_HINT);
        }
      })
      .catch(() => {});
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [fetchChatgptModels]);

  const continueWithChatgpt = async () => {
    setOpenMenu(null);
    if (error) setError(null);
    setSigningIn(true);
    startTypewriter(SIGNING_IN_LINE, 24);
    try {
      const s = await invoke<{ signedIn: boolean; planUsage: boolean; email: string }>("chatgpt_sign_in");
      if (!s.planUsage) throw new Error("You signed in, but didn't allow using your ChatGPT plan. Try again and allow it.");
      setChatgptEmail(s.email);
      setUseCodex(true);
      fetchChatgptModels();
      // Signed in: the key rows, asking only for an optional backup key.
      showKeys(BACKUP_HINT);
    } catch (e) {
      startTypewriter(CHOOSE_LINE, 18);
      flashError(String(e).replace(/^Error:\s*/, ""));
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

  const deepReady = useCodex || slots.deep.status === "ok";
  const agentReady = useCodex || slots.agent.status === "ok";
  const fastReady = useCodex || slots.fast.status === "ok";
  const allThreeDone = deepReady && agentReady && fastReady;
  // With ChatGPT, the main-chat row's key is the optional backup key (it also searches).
  const backupOk = useCodex && slots.deep.status === "ok";
  const hasDeepSeek = ((!useCodex || backupOk) && slots.deep.hasSearch) || (!useCodex && slots.agent.hasSearch) || (!useCodex && slots.fast.hasSearch);
  // On the ChatGPT plan, search runs on the plan too: no search key needed.
  const needSearch = allThreeDone && !useCodex && !hasDeepSeek;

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
          deep: useCodex
            ? {
                apiKey: slots.deep.status === "ok" ? slots.deep.key : "",
                provider: slots.deep.provider,
                baseUrl: slots.deep.baseUrl,
                useProxy: slots.deep.useProxy,
                model: slots.deep.model,
                effort: chatgptDeepEffort,
              }
            : {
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
          fast: useCodex
            ? {
                apiKey: slots.fast.status === "ok" ? slots.fast.key : "",
                provider: slots.fast.provider,
                baseUrl: slots.fast.baseUrl,
                useProxy: slots.fast.useProxy,
                model: slots.fast.model,
                effort: chatgptFastEffort,
              }
            : {
                apiKey: slots.fast.key,
                provider: slots.fast.provider,
                baseUrl: slots.fast.baseUrl,
                useProxy: slots.fast.useProxy,
                model: slots.fast.model,
                effort: slots.fast.effort,
              },
          chatgptModel: useCodex ? chatgptDeepModel : null,
          chatgptFastModel: useCodex ? chatgptFastModel : null,
          chatgptCodexModel: useCodex ? (chatgptCodexModel === CODEX_DEFAULT ? "" : chatgptCodexModel) : null,
          chatgptCodexEffort: useCodex ? (chatgptCodexEffort === "Auto" ? "" : chatgptCodexEffort) : null,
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

  const modelName = (slug: string) => (slug === CODEX_DEFAULT ? "Codex's choice" : chatgptModelNames[slug] ?? slug);

  const anyChecking =
    slots.deep.status === "checking" ||
    slots.agent.status === "checking" ||
    slots.fast.status === "checking" ||
    searchStatus === "checking" ||
    saving;
  const eyeState: FairyState = anyChecking ? "thinking" : error ? "alert" : "idle";

  return (
    <div className={`welcome${leaving ? " leaving" : ""}`} data-tauri-drag-region>
      <button className="welcome-close" title="Quit" aria-label="Quit" onClick={() => invoke("welcome_close")}>
        <svg viewBox="0 0 16 16" width="10" height="10">
          <path d="M4 4l8 8M12 4l-8 8" stroke="currentColor" strokeWidth="1.7" strokeLinecap="round" />
        </svg>
      </button>

      <div className="welcome-eye" data-tauri-drag-region>
        <FairyEye size={124} state={eyeState} glitch={glitch} />
      </div>

      <p className={`welcome-type${showType ? " shown" : ""}`} data-tauri-drag-region>
        {typed}
        {showType && typed.length < targetLine.length && (
          <span className="welcome-caret-anchor"><span className="welcome-caret" /></span>
        )}
        {/* The untyped rest, invisible but laid out: line breaks are final from the
            first character, so a word never starts on one line and jumps to the next. */}
        <span className="welcome-type-rest" aria-hidden>{targetLine.slice(typed.length)}</span>
      </p>

      {stage === "choose" && choiceShown && (
        <div className="welcome-choice">
          <button type="button" className="welcome-start" disabled={signingIn} onClick={() => void continueWithChatgpt()}>
            {signingIn ? "Waiting for your browser…" : "Sign in with ChatGPT"}
          </button>
          <button type="button" className="welcome-alt" disabled={signingIn} onClick={() => showKeys(KEYS_LINE)}>
            Use an API key
          </button>
        </div>
      )}

      {stage === "keys" && visibleRows > 0 && (
        <div className="welcome-rows">
          {useCodex && !customize && visibleRows > 0 && (
            <p className="welcome-plan-summary">
              Signed in{chatgptEmail ? ` as ${chatgptEmail}` : ""}. I'll chat with {modelName(chatgptDeepModel)}
              {chatgptDeepEffort === "high" ? ", thinking deeply," : chatgptDeepEffort === "low" ? ", thinking lightly," : ","} and
              keep background work on {modelName(chatgptFastModel)}.
            </p>
          )}
          {SLOTS.map((meta, idx) => {
            if (idx >= visibleRows) return null;
            if (useCodex && !customize) return null;
            const s = slots[meta.id];
            const isChatgptRow = useCodex;
            const isAgentCodex = meta.id === "agent" && useCodex;
            const ok = isChatgptRow || s.status === "ok";
            const checking = !isChatgptRow && s.status === "checking";
            const bad = !isChatgptRow && s.status === "bad";
            const modelMenuKey = `${meta.id}:model`;
            const effortMenuKey = `${meta.id}:effort`;
            const rowOpen = openMenu === modelMenuKey || openMenu === effortMenuKey;
            const modelOptions = isChatgptRow
              ? (isAgentCodex
                ? [CODEX_DEFAULT, ...chatgptModels]
                : (chatgptModels.length > 0 ? chatgptModels : [chatgptDeepModel, chatgptFastModel]))
              : s.models;
            const modelValue = isChatgptRow
              ? (isAgentCodex ? chatgptCodexModel : meta.id === "deep" ? chatgptDeepModel : chatgptFastModel)
              : s.model;
            const effortOptions = isChatgptRow
              ? (isAgentCodex ? ["Auto", "low", "medium", "high"] : meta.id === "deep" ? ["low", "medium", "high"] : ["none", "low", "medium"])
              : s.efforts;
            const effortValue = isChatgptRow
              ? (isAgentCodex ? chatgptCodexEffort : meta.id === "deep" ? chatgptDeepEffort : chatgptFastEffort)
              : s.effort;
            return (
              <div className={`welcome-row${rowOpen ? " open-row" : ""}`} key={meta.id}>
                <form
                  className={`welcome-pill${bad ? " bad" : ""}${ok ? " ok" : ""}`}
                  onSubmit={(e) => {
                    e.preventDefault();
                    if (!isChatgptRow) void probeSlot(meta.id);
                  }}
                >
                  {isChatgptRow ? (
                    <div
                      className="welcome-codex-active"
                      onClick={() => switchHint(CODEX_HINT)}
                    >
                      <span className="welcome-codex-label">{PLAN_ROW_LABELS[meta.id]}</span>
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
                  value={modelValue}
                  options={modelOptions}
                  placeholder="Model"
                  disabled={!ok || saving}
                  formatLabel={isChatgptRow ? modelName : undefined}
                  open={openMenu === modelMenuKey}
                  onToggle={() => setOpenMenu((cur) => (cur === modelMenuKey ? null : modelMenuKey))}
                  onSelect={(model) => {
                    if (isChatgptRow) {
                      if (meta.id === "deep") setChatgptDeepModel(model);
                      if (meta.id === "fast") setChatgptFastModel(model);
                      if (meta.id === "agent") setChatgptCodexModel(model);
                    } else {
                      setSlots((prev) => ({ ...prev, [meta.id]: { ...prev[meta.id], model } }));
                    }
                    setOpenMenu(null);
                  }}
                />

                <WelcomeSelect
                  className="welcome-select-effort"
                  value={effortValue}
                  options={effortOptions}
                  placeholder="Effort"
                  disabled={!ok || saving}
                  open={openMenu === effortMenuKey}
                  onToggle={() => setOpenMenu((cur) => (cur === effortMenuKey ? null : effortMenuKey))}
                  formatLabel={(v) => EFFORT_LABELS[v] ?? v}
                  onSelect={(effort) => {
                    if (isChatgptRow) {
                      if (meta.id === "deep") setChatgptDeepEffort(effort);
                      if (meta.id === "fast") setChatgptFastEffort(effort);
                      if (meta.id === "agent") setChatgptCodexEffort(effort);
                    } else {
                      setSlots((prev) => ({ ...prev, [meta.id]: { ...prev[meta.id], effort } }));
                    }
                    setOpenMenu(null);
                  }}
                />
              </div>
            );
          })}

          {useCodex && allThreeDone && (
            <div className="welcome-row welcome-row-search">
              <form
                className={`welcome-pill${slots.deep.status === "bad" ? " bad" : ""}${backupOk ? " ok" : ""}`}
                onSubmit={(e) => {
                  e.preventDefault();
                  void probeSlot("deep");
                }}
              >
                <input
                  type="password"
                  placeholder="Backup API key (optional)"
                  value={slots.deep.key}
                  disabled={slots.deep.status === "checking" || saving}
                  onFocus={() => switchHint(BACKUP_HINT)}
                  onClick={() => switchHint(BACKUP_HINT)}
                  onChange={(e) => {
                    const nextKey = e.target.value;
                    if (error) setError(null);
                    setSlots((prev) => ({
                      ...prev,
                      deep: {
                        ...prev.deep,
                        key: nextKey,
                        status: nextKey.trim() === prev.deep.probedKey && prev.deep.probedKey ? "ok" : "idle",
                      },
                    }));
                  }}
                  onBlur={(e) => {
                    const trimmed = e.target.value.trim();
                    if (trimmed.length >= 12 && trimmed !== slots.deep.probedKey) void probeSlot("deep", trimmed);
                  }}
                  autoComplete="off"
                  spellCheck={false}
                />
                <button
                  type="submit"
                  className={`welcome-enter${backupOk ? " done" : slots.deep.key.trim() ? " ready" : ""}`}
                  disabled={slots.deep.status === "checking" || saving || !slots.deep.key.trim()}
                  aria-label="Verify backup API key"
                >
                  {slots.deep.status === "checking" ? <span className="welcome-spinner" /> : backupOk ? <CheckIcon /> : <EnterIcon />}
                </button>
              </form>
            </div>
          )}
          {useCodex && allThreeDone && (
            <p className="welcome-caption">If your ChatGPT plan runs out, I'll switch to this key.</p>
          )}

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
                  placeholder="DeepSeek API key for web search"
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
                {saving
                  ? "Starting…"
                  : useCodex && !backupOk
                  ? "No, start now"
                  : needSearch && searchStatus !== "ok"
                  ? "Skip and start"
                  : "Start Fairy"}
              </button>
            </div>
          )}
          {useCodex && allThreeDone && (
            <div className="welcome-links">
              <button type="button" className="welcome-link" disabled={saving} onClick={() => setCustomize((c) => !c)}>
                {customize ? "Hide model settings" : "Customize models ›"}
              </button>
              <button
                type="button"
                className="welcome-link"
                disabled={saving}
                onClick={() => {
                  setUseCodex(false);
                  setCustomize(false);
                  setChatgptEmail("");
                  setChatgptModels([]);
                  invoke("chatgpt_sign_out").catch(() => {});
                  showKeys(KEYS_LINE);
                }}
              >
                Use API keys instead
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
  const showChatgpt = slot === "deep" || slot === "fast" || slot === "agent";
  const keyForm = (
    <form className="mail-form" onSubmit={submit}>
      {showChatgpt && (
        <div className="mail-form-note">
          {slot === "agent"
            ? "或者用 API Key（DeepSeek 等支持 Responses API 的模型）；用 ChatGPT 时，套餐额度用完也会改用它。"
            : "或者配置备用 API Key；登录 ChatGPT 时优先用套餐额度，额度用完自动回退到这个 Key。"}
        </div>
      )}
      <input
        type="password"
        placeholder={(slot && API_KEY_PLACEHOLDERS[slot]) || "粘贴主默认供应商 API Key"}
        value={key}
        onChange={(e) => setKey(e.target.value)}
        autoFocus={!showChatgpt}
      />
      <button type="submit" disabled={busy || !key.trim()}>{busy ? "检查中…" : "确认"}</button>
      {error && <div className="mail-err">{error}</div>}
    </form>
  );
  if (showChatgpt) {
    return (
      <>
        <ChatgptCard />
        {keyForm}
      </>
    );
  }
  return keyForm;
}
