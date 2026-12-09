import { useCallback, useEffect, useState, type ReactNode } from "react";
import { invoke } from "@tauri-apps/api/core";
import { listen } from "@tauri-apps/api/event";

type Status = {
  signedIn: boolean;
  email: string;
  planUsage: boolean;
  signingIn: boolean;
  usageUrl: string;
};

type ChatGptModel = {
  slug: string;
  displayName: string;
};

type ChatGptModelsResult = {
  models: ChatGptModel[];
  defaultDeep: string;
  defaultFast: string;
  currentDeep: string;
  currentFast: string;
  /** Codex tasks: empty means Codex's own default. */
  currentCodex: string;
  /** Codex tasks' thinking effort: empty means Codex's own default. */
  currentCodexEffort: string;
  currentDeepEffort: string;
  currentFastEffort: string;
};

/** What each of Fairy's three kinds of work runs on, with the plan. */
type Choice = {
  deep: string;
  deepEffort: string;
  fast: string;
  fastEffort: string;
  codex: string;
  codexEffort: string;
};

const DEEP_EFFORTS: Array<[string, string]> = [["low", "低"], ["medium", "中"], ["high", "高"]];
const FAST_EFFORTS: Array<[string, string]> = [["none", "最低"], ["low", "低"], ["medium", "中"]];
const CODEX_EFFORTS: Array<[string, string]> = [["", "默认"], ["low", "低"], ["medium", "中"], ["high", "高"]];

const label = (list: Array<[string, string]>, value: string) => list.find(([v]) => v === value)?.[1] ?? value;

/** Sign in with ChatGPT (chatgpt.rs): powers main chat, quick/background tasks, and Codex agent tasks. */
export function ChatgptCard() {
  const [status, setStatus] = useState<Status | null>(null);
  const [models, setModels] = useState<ChatGptModel[]>([]);
  // What is saved, and what the open form shows until it is confirmed.
  const [saved, setSaved] = useState<Choice | null>(null);
  const [draft, setDraft] = useState<Choice | null>(null);
  const [editing, setEditing] = useState(false);
  const [loadingModels, setLoadingModels] = useState(false);
  const [error, setError] = useState("");
  const [busy, setBusy] = useState(false);

  const loadModels = useCallback(() => {
    setLoadingModels(true);
    invoke<ChatGptModelsResult>("chatgpt_models")
      .then((res) => {
        setModels(res.models);
        const choice = {
          deep: res.currentDeep || res.defaultDeep,
          deepEffort: res.currentDeepEffort || "high",
          fast: res.currentFast || res.defaultFast,
          fastEffort: res.currentFastEffort || "low",
          codex: res.currentCodex || "",
          codexEffort: res.currentCodexEffort || "",
        };
        setSaved(choice);
        setDraft(choice);
      })
      .catch(() => {})
      .finally(() => setLoadingModels(false));
  }, []);

  const refresh = useCallback(() => {
    invoke<Status>("chatgpt_status")
      .then((s) => {
        setStatus(s);
        if (s.signedIn && s.planUsage) {
          loadModels();
        } else {
          setModels([]);
        }
      })
      .catch(() => {});
  }, [loadModels]);

  useEffect(() => {
    refresh();
    const un = listen("chatgpt:changed", refresh);
    return () => {
      un.then((f) => f()).catch(() => {});
    };
  }, [refresh]);

  const signIn = async () => {
    setError("");
    setBusy(true);
    try {
      const s = await invoke<Status>("chatgpt_sign_in");
      setStatus(s);
      if (s.signedIn && s.planUsage) {
        loadModels();
      }
    } catch (e) {
      setError(String(e));
    } finally {
      setBusy(false);
      refresh();
    }
  };

  const signOut = async () => {
    setError("");
    setBusy(true);
    try {
      setStatus(await invoke<Status>("chatgpt_sign_out"));
      setModels([]);
    } finally {
      setBusy(false);
    }
  };

  const confirm = async () => {
    if (!draft) return;
    setError("");
    setBusy(true);
    try {
      await invoke("chatgpt_set_models", {
        deepModel: draft.deep || null,
        fastModel: draft.fast || null,
        codexModel: draft.codex,
        codexEffort: draft.codexEffort,
        deepEffort: draft.deepEffort,
        fastEffort: draft.fastEffort,
      });
      setSaved(draft);
      setEditing(false);
    } catch (e) {
      setError(String(e));
    } finally {
      setBusy(false);
    }
  };

  const openUsage = () => invoke("open_link", { url: status?.usageUrl ?? "https://chatgpt.com/settings/usage" }).catch(() => {});
  const connected = !!status?.signedIn;
  const waiting = busy || !!status?.signingIn;
  const name = (slug: string) => {
    const m = models.find((x) => x.slug === slug);
    return m && m.displayName !== m.slug ? m.displayName : slug;
  };
  const modelOptions = (current: string) => (
    <>
      {!models.some((m) => m.slug === current) && current && <option value={current}>{current}</option>}
      {models.map((m) => (
        <option key={m.slug} value={m.slug} title={m.slug}>{name(m.slug)}</option>
      ))}
    </>
  );
  const effortOptions = (list: Array<[string, string]>) =>
    list.map(([value, text]) => <option key={value} value={value}>{text}</option>);
  const row = (title: string, hint: string, model: ReactNode, effort: ReactNode) => (
    <div className="chatgpt-model-row">
      <span className="chatgpt-model-title">{title}<small>{hint}</small></span>
      {model}
      {effort}
    </div>
  );

  return (
    <div className="wx-card">
      <div className="wx-head">
        <span className={`wx-dot ${connected && status?.planUsage ? "on" : ""}`} />
        <span className="wx-title">ChatGPT</span>
        {connected && (
          <button type="button" className="wx-btn wx-btn-subtle" disabled={waiting} onClick={signOut}>
            断开
          </button>
        )}
      </div>
      {connected ? (
        <div className="wx-done">
          {status?.planUsage ? (
            <>
              已连接 {status.email || "ChatGPT 账号"}。主对话、后台杂活和 Codex 任务都先用套餐额度，用完自动改用已配置的 API Key。
              {models.length > 0 && saved && draft && (editing ? (
                <div className="chatgpt-models">
                  {row("主对话", "聊天、深度任务、操控电脑",
                    <select value={draft.deep} disabled={loadingModels || waiting}
                      onChange={(e) => setDraft({ ...draft, deep: e.target.value })}>{modelOptions(draft.deep)}</select>,
                    <select value={draft.deepEffort} disabled={waiting}
                      onChange={(e) => setDraft({ ...draft, deepEffort: e.target.value })}>{effortOptions(DEEP_EFFORTS)}</select>)}
                  {row("后台杂活", "邮件分类、记忆、兴趣巡检",
                    <select value={draft.fast} disabled={loadingModels || waiting}
                      onChange={(e) => setDraft({ ...draft, fast: e.target.value })}>{modelOptions(draft.fast)}</select>,
                    <select value={draft.fastEffort} disabled={waiting}
                      onChange={(e) => setDraft({ ...draft, fastEffort: e.target.value })}>{effortOptions(FAST_EFFORTS)}</select>)}
                  {row("Codex 任务", "干活助手、浏览器、短对话",
                    <select value={draft.codex} disabled={loadingModels || waiting}
                      onChange={(e) => setDraft({ ...draft, codex: e.target.value })}>
                      <option value="">Codex 默认</option>
                      {modelOptions(draft.codex)}
                    </select>,
                    <select value={draft.codexEffort} disabled={waiting}
                      onChange={(e) => setDraft({ ...draft, codexEffort: e.target.value })}>{effortOptions(CODEX_EFFORTS)}</select>)}
                  <div className="chatgpt-actions">
                    <button type="button" className="wx-btn wx-btn-subtle" disabled={waiting}
                      onClick={() => { setDraft(saved); setEditing(false); }}>
                      取消
                    </button>
                    <button type="button" className="wx-btn" disabled={waiting} onClick={() => void confirm()}>
                      {busy ? "保存中…" : "确认"}
                    </button>
                  </div>
                </div>
              ) : (
                <div className="chatgpt-summary">
                  <dl>
                    <dt>主对话</dt><dd>{name(saved.deep)} · 思考{label(DEEP_EFFORTS, saved.deepEffort)}</dd>
                    <dt>后台杂活</dt><dd>{name(saved.fast)} · 思考{label(FAST_EFFORTS, saved.fastEffort)}</dd>
                    <dt>Codex 任务</dt><dd>{saved.codex ? name(saved.codex) : "Codex 默认模型"} · 思考{label(CODEX_EFFORTS, saved.codexEffort)}</dd>
                  </dl>
                  <button type="button" className="wx-btn wx-btn-subtle" disabled={waiting} onClick={() => { setDraft(saved); setEditing(true); }}>
                    修改
                  </button>
                </div>
              ))}
            </>
          ) : (
            <>已登录 {status?.email}，但没有允许使用 ChatGPT 套餐额度。可以断开后重新登录并允许。</>
          )}
          {!editing && (
            <div className="chatgpt-actions">
              <button type="button" className="wx-btn" onClick={openUsage}>
                Manage usage
              </button>
            </div>
          )}
        </div>
      ) : (
        <div className="wx-done">
          用 ChatGPT 账号（Plus / Pro）登录后，主对话、简单后台任务与 Codex 干活助手都优先走你的 ChatGPT 套餐额度，不需要 API Key。
          <div className="chatgpt-actions">
            <button type="button" className="wx-btn chatgpt-continue" disabled={waiting} onClick={signIn}>
              {waiting ? "请在浏览器里完成授权…" : "Continue with ChatGPT"}
            </button>
          </div>
        </div>
      )}
      {error && <div className="wx-hint chatgpt-error">{error}</div>}
    </div>
  );
}
