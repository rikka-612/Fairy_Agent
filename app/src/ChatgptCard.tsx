import { useCallback, useEffect, useState } from "react";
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
};

/** Sign in with ChatGPT (chatgpt.rs): powers main chat, quick/background tasks, and Codex agent tasks. */
export function ChatgptCard() {
  const [status, setStatus] = useState<Status | null>(null);
  const [models, setModels] = useState<ChatGptModel[]>([]);
  const [deepModel, setDeepModel] = useState("");
  const [fastModel, setFastModel] = useState("");
  const [codexModel, setCodexModel] = useState("");
  const [loadingModels, setLoadingModels] = useState(false);
  const [error, setError] = useState("");
  const [busy, setBusy] = useState(false);

  const loadModels = useCallback(() => {
    setLoadingModels(true);
    invoke<ChatGptModelsResult>("chatgpt_models")
      .then((res) => {
        setModels(res.models);
        setDeepModel(res.currentDeep || res.defaultDeep);
        setFastModel(res.currentFast || res.defaultFast);
        setCodexModel(res.currentCodex || "");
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

  const saveModel = (nextDeep: string, nextFast: string, nextCodex = codexModel) => {
    setDeepModel(nextDeep);
    setFastModel(nextFast);
    setCodexModel(nextCodex);
    invoke("chatgpt_set_models", {
      deepModel: nextDeep || null,
      fastModel: nextFast || null,
      codexModel: nextCodex,
    }).catch((e) => setError(String(e)));
  };

  const openUsage = () => invoke("open_link", { url: status?.usageUrl ?? "https://chatgpt.com/settings/usage" }).catch(() => {});
  const connected = !!status?.signedIn;
  const waiting = busy || !!status?.signingIn;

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
              已连接 {status.email || "ChatGPT 账号"} · Using ChatGPT plan。主对话、快捷/轻量后台与 Codex 任务均优先使用套餐额度，额度用完自动回退到已配置的 API Key。
              {models.length > 0 && (
                <div className="chatgpt-models">
                  <label className="chatgpt-model-row">
                    <span>主对话 / 深度</span>
                    <select
                      value={deepModel}
                      disabled={loadingModels || waiting}
                      onChange={(e) => saveModel(e.target.value, fastModel)}
                    >
                      {!models.some((m) => m.slug === deepModel) && deepModel && (
                        <option value={deepModel}>{deepModel}</option>
                      )}
                      {models.map((m) => (
                        <option key={m.slug} value={m.slug}>
                          {m.displayName === m.slug ? m.slug : `${m.displayName} (${m.slug})`}
                        </option>
                      ))}
                    </select>
                  </label>
                  <label className="chatgpt-model-row">
                    <span>后台杂活</span>
                    <select
                      value={fastModel}
                      disabled={loadingModels || waiting}
                      onChange={(e) => saveModel(deepModel, e.target.value)}
                    >
                      {!models.some((m) => m.slug === fastModel) && fastModel && (
                        <option value={fastModel}>{fastModel}</option>
                      )}
                      {models.map((m) => (
                        <option key={m.slug} value={m.slug}>
                          {m.displayName === m.slug ? m.slug : `${m.displayName} (${m.slug})`}
                        </option>
                      ))}
                    </select>
                  </label>
                  <label className="chatgpt-model-row">
                    <span>Codex 任务 / 短对话</span>
                    <select
                      value={codexModel}
                      disabled={loadingModels || waiting}
                      onChange={(e) => saveModel(deepModel, fastModel, e.target.value)}
                    >
                      <option value="">Codex 默认</option>
                      {!models.some((m) => m.slug === codexModel) && codexModel && (
                        <option value={codexModel}>{codexModel}</option>
                      )}
                      {models.map((m) => (
                        <option key={m.slug} value={m.slug}>
                          {m.displayName === m.slug ? m.slug : `${m.displayName} (${m.slug})`}
                        </option>
                      ))}
                    </select>
                  </label>
                </div>
              )}
            </>
          ) : (
            <>已登录 {status?.email}，但没有允许使用 ChatGPT 套餐额度。可以断开后重新登录并允许。</>
          )}
          <div className="chatgpt-actions">
            <button type="button" className="wx-btn" onClick={openUsage}>
              Manage usage
            </button>
          </div>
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
