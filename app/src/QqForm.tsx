import { useEffect, useState } from "react";
import { invoke } from "@tauri-apps/api/core";
import { listen } from "@tauri-apps/api/event";

type QqStatus = {
  connected: boolean;
  online: boolean;
  appId: string;
  paired: boolean;
  pairCode: string;
};

/** Connect the user's own QQ bot: AppID + AppSecret, then pair one QQ user by code. */
export function QqForm() {
  const [status, setStatus] = useState<QqStatus | null>(null);
  const [appId, setAppId] = useState("");
  const [secret, setSecret] = useState("");
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState("");

  useEffect(() => {
    let alive = true;
    invoke<QqStatus>("qq_status").then((s) => alive && setStatus(s)).catch(() => {});
    const un = listen<QqStatus>("qq:status", ({ payload }) => alive && setStatus(payload));
    return () => {
      alive = false;
      un.then((f) => f());
    };
  }, []);

  const connect = async () => {
    setBusy(true);
    setError("");
    try {
      setStatus(await invoke<QqStatus>("qq_connect", { appId, secret }));
      setSecret("");
    } catch (e) {
      setError(String(e));
    } finally {
      setBusy(false);
    }
  };

  const disconnect = async () => {
    await invoke("qq_disconnect_cmd").catch(() => {});
    setStatus({ connected: false, online: false, appId: "", paired: false, pairCode: "" });
  };

  const repair = async () => setStatus(await invoke<QqStatus>("qq_repair"));

  const connected = status?.connected ?? false;
  return (
    <div className="wx-card">
      <div className="wx-head">
        <span className={`wx-dot ${connected && status?.online && status.paired ? "on" : ""}`} />
        <span className="wx-title">QQ 机器人连接</span>
        {connected && (
          <button type="button" className="wx-btn wx-btn-subtle" onClick={disconnect}>
            断开连接
          </button>
        )}
      </div>

      {!connected ? (
        <div className="wx-body qq-body">
          <div className="wx-hint">
            在 QQ 机器人开放平台（q.qq.com）建一个自己的机器人，从「开发设置」复制 AppID 和 AppSecret 填在这里。机器人还没上线时，先在「沙箱配置」里把自己的 QQ 加进私聊名单。
          </div>
          <input className="qq-input" placeholder="AppID" value={appId} onChange={(e) => setAppId(e.target.value)} spellCheck={false} />
          <input
            className="qq-input"
            placeholder="AppSecret"
            type="password"
            value={secret}
            onChange={(e) => setSecret(e.target.value)}
            onKeyDown={(e) => e.key === "Enter" && appId && secret && !busy && connect()}
          />
          {error && <div className="wx-hint qq-error">{error}</div>}
          <button type="button" className="wx-btn" disabled={busy || !appId.trim() || !secret.trim()} onClick={connect}>
            {busy ? "正在验证…" : "连接"}
          </button>
        </div>
      ) : status?.paired ? (
        <div className="wx-done">
          {status.online ? "已连接" : "已配对，正在连接 QQ 网关…"}（机器人 {status.appId}）。现在可以在 QQ 私聊里给 Fairy 发消息派活，任务完成和提醒也会发到 QQ。
          <button type="button" className="wx-btn wx-btn-subtle qq-repair" onClick={repair}>
            重新配对
          </button>
        </div>
      ) : (
        <div className="wx-body qq-body">
          <div className="wx-hint">{status?.online ? "机器人已上线。" : "正在连接 QQ 网关…"}用 QQ 私聊给机器人发送这个配对码：</div>
          <div className="qq-code">{status?.pairCode}</div>
          <div className="wx-hint">只有发了配对码的那个 QQ 能和 Fairy 对话。</div>
        </div>
      )}
    </div>
  );
}
