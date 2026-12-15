import { useCallback, useEffect, useState } from "react";
import { invoke } from "@tauri-apps/api/core";
import { listen } from "@tauri-apps/api/event";

type Status = {
  signedIn: boolean;
  email: string;
  planUsage: boolean;
  signingIn: boolean;
  usageUrl: string;
  preferApiKey: boolean;
  hasApiKey: boolean;
};

/** Sign in with ChatGPT (chatgpt.rs) and choose priority between ChatGPT plan and API Key. */
export function ChatgptCard() {
  const [status, setStatus] = useState<Status | null>(null);
  const [error, setError] = useState("");
  const [busy, setBusy] = useState(false);

  const refresh = useCallback(() => {
    invoke<Status>("chatgpt_status")
      .then((s) => setStatus(s))
      .catch(() => {});
  }, []);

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
      setStatus(await invoke<Status>("chatgpt_sign_in"));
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
    } finally {
      setBusy(false);
    }
  };

  const setPriority = async (preferApiKey: boolean) => {
    if (busy || status?.preferApiKey === preferApiKey) return;
    setError("");
    setBusy(true);
    try {
      setStatus(await invoke<Status>("chatgpt_set_priority", { preferApiKey }));
    } catch (e) {
      setError(String(e));
    } finally {
      setBusy(false);
    }
  };

  const openUsage = () => invoke("open_link", { url: status?.usageUrl ?? "https://chatgpt.com/settings/usage" }).catch(() => {});
  const connected = !!status?.signedIn;
  const waiting = busy || !!status?.signingIn;
  const preferApi = !!status?.preferApiKey;

  return (
    <div className="wx-card">
      <div className="wx-head">
        <span className={`wx-dot ${connected && status?.planUsage && !preferApi ? "on" : ""}`} />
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
              已连接 {status.email || "ChatGPT 账号"}。模型可在底部输入框旁随时热切换。
              <div className="chatgpt-actions" style={{ marginTop: 8, gap: 6, flexWrap: "wrap" }}>
                <button
                  type="button"
                  className={`wx-btn ${!preferApi ? "chatgpt-continue" : "wx-btn-subtle"}`}
                  disabled={waiting}
                  aria-pressed={!preferApi}
                  onClick={() => void setPriority(false)}
                >
                  优先 ChatGPT 套餐
                </button>
                <button
                  type="button"
                  className={`wx-btn ${preferApi ? "chatgpt-continue" : "wx-btn-subtle"}`}
                  disabled={waiting || !status.hasApiKey}
                  title={status.hasApiKey ? "优先使用已配置的 API Key，底部可热切换 API 模型" : "请先在下方配置 API Key"}
                  aria-pressed={preferApi}
                  onClick={() => void setPriority(true)}
                >
                  优先 API Key
                </button>
                <button type="button" className="wx-btn wx-btn-subtle" onClick={openUsage}>
                  Manage usage
                </button>
              </div>
            </>
          ) : (
            <>
              已登录 {status?.email}，但没有允许使用 ChatGPT 套餐额度。可以断开后重新登录并允许。
              <div className="chatgpt-actions">
                <button type="button" className="wx-btn" onClick={openUsage}>
                  Manage usage
                </button>
              </div>
            </>
          )}
        </div>
      ) : (
        <div className="wx-done">
          用 ChatGPT 账号（Plus / Pro）登录后，主对话、简单后台任务与 Codex 干活助手都可用 ChatGPT 套餐额度；也可随时切换为优先使用 API Key。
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
