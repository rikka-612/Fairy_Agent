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

/** Sign in with ChatGPT (chatgpt.rs): Codex agent tasks then run on the user's plan. */
export function ChatgptCard() {
  const [status, setStatus] = useState<Status | null>(null);
  const [error, setError] = useState("");
  const [busy, setBusy] = useState(false);

  const refresh = useCallback(() => {
    invoke<Status>("chatgpt_status").then(setStatus).catch(() => {});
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
              已连接 {status.email || "ChatGPT 账号"} · Using ChatGPT plan。后台任务由官方 Codex 来做，用这个账号的套餐额度。
            </>
          ) : (
            <>已登录 {status?.email}，但没有允许使用 ChatGPT 套餐额度，后台任务用不了它。可以断开后重新登录并允许。</>
          )}
          <div className="chatgpt-actions">
            <button type="button" className="wx-btn" onClick={openUsage}>
              Manage usage
            </button>
          </div>
        </div>
      ) : (
        <div className="wx-done">
          用 ChatGPT 账号（Plus / Pro）登录后，后台任务由官方 Codex 来做，用你的 ChatGPT 套餐额度，不需要 API Key。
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
