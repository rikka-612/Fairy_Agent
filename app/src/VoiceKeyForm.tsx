import { useEffect, useRef, useState } from "react";
import { invoke } from "@tauri-apps/api/core";
import { listen } from "@tauri-apps/api/event";

type KeyInfo = {
  source: "unset" | "environment" | "development" | "stored" | "file";
  configured: boolean;
  error: string | null;
};

const sources = {
  unset: "未配置",
  environment: "环境变量",
  development: "开发配置",
  file: "本机文件",
  stored: "系统凭据",
};

type Action = "save" | "test" | "remove";

/** Keys go straight from the password input to the native speech service. */
export function VoiceKeyForm() {
  const [info, setInfo] = useState<KeyInfo | null>(null);
  const [busy, setBusy] = useState<Action | null>(null);
  const [editing, setEditing] = useState(false);
  const [confirming, setConfirming] = useState(false);
  const [filled, setFilled] = useState(false);
  const [notice, setNotice] = useState("");
  const [error, setError] = useState("");
  const password = useRef<HTMLInputElement>(null);

  useEffect(() => {
    let active = true;
    let version = 0;
    const refresh = async () => {
      const request = ++version;
      try {
        const current = await invoke<KeyInfo>("voice_key_status");
        if (active && request === version) setInfo(current);
      } catch {
        if (active) setError("无法读取语音设置，请重新打开设置。");
      }
    };
    const clear = () => {
      if (password.current) password.current.value = "";
      setFilled(false);
      setEditing(false);
      setConfirming(false);
    };
    const off = [
      listen("voice:settings", () => {
        clear();
        setNotice("");
        setError("");
        void refresh();
      }),
      listen("panel:hide", clear),
      listen("window:hidden", clear, { target: "main" }),
    ];
    void refresh();
    return () => {
      active = false;
      off.forEach(p => void p.then(unlisten => unlisten()));
    };
  }, []);

  const locked = info?.source === "environment" || info?.source === "development";
  const showInput = !locked && (!info?.configured || editing);
  const change = async (action: Action) => {
    const key = action === "save" ? password.current?.value.trim() : undefined;
    if (busy || (action === "save" && !key)) return;
    setBusy(action);
    setNotice("");
    setError("");
    try {
      const next = await invoke<KeyInfo>("voice_key_update", { change: { action, key } });
      setInfo(next);
      setEditing(false);
      setConfirming(false);
      setFilled(false);
      setNotice(action === "test" ? "连接正常，实时识别可用。" :
        action === "save" ? "已验证并保存，下次录音生效。" :
        next.configured ? "已移除保存的密钥，当前使用本机文件。" : "已移除语音密钥。");
    } catch (e) {
      setError(String(e));
    } finally {
      setBusy(null);
    }
  };

  return (
    <form className="mail-form speech-key" aria-label="豆包语音设置"
      onSubmit={e => { e.preventDefault(); if (showInput) void change("save"); }}>
      <div className="wx-head">
        <span className={`wx-dot${info?.configured ? " on" : ""}`} />
        <span className="wx-title">豆包语音</span>
        <span className="mail-hint">实时转写</span>
        <span className="speech-source">{info
          ? (info.configured ? "已配置 · " : info.error ? "不可用 · " : "") + sources[info.source]
          : "读取中…"}</span>
      </div>
      <div className="mail-hint">普通聊天和已配对手机的录音会发往豆包转写。Fairy Live 未配置视频流密钥时也使用此服务。</div>
      {locked && <div className="mail-hint">由{sources[info.source]}指定。要在这里更换，请先取消该配置并重启 Fairy。</div>}
      {showInput && <input type="password" ref={password} aria-label="豆包语音 API Key"
        placeholder="粘贴豆包语音 API Key" autoComplete="off" spellCheck={false}
        disabled={!!busy} onChange={e => { setFilled(!!e.target.value.trim()); setError(""); }} />}
      {confirming && <div className="mail-hint">移除系统凭据中的语音密钥？如有手动配置的本机文件，将恢复使用它。</div>}
      <div className="speech-actions">
        {showInput ? <>
          <button type="submit" className="wx-btn speech-save" disabled={!filled || !!busy}>
            {busy === "save" ? "正在验证…" : "验证并保存"}
          </button>
          {editing && <button type="button" className="wx-btn" disabled={!!busy}
            onClick={() => { setEditing(false); setFilled(false); setError(""); }}>取消</button>}
        </> : confirming ? <>
          <button type="button" className="wx-btn" disabled={!!busy} onClick={() => void change("remove")}>确认移除</button>
          <button type="button" className="wx-btn" disabled={!!busy} onClick={() => setConfirming(false)}>取消</button>
        </> : <>
          {info?.configured && <button type="button" className="wx-btn" disabled={!!busy} onClick={() => void change("test")}>
            {busy === "test" ? "正在测试…" : "测试连接"}
          </button>}
          {!locked && <button type="button" className="wx-btn" disabled={!!busy}
            onClick={() => { setEditing(true); setNotice(""); setError(""); }}>更换密钥</button>}
          {info?.source === "stored" && <button type="button" className="wx-btn wx-btn-subtle" disabled={!!busy}
            onClick={() => { setConfirming(true); setNotice(""); setError(""); }}>移除</button>}
        </>}
      </div>
      {notice && <div className="mail-hint" role="status">{notice}</div>}
      {(error || info?.error) && <div className="mail-error" role="alert">{error || info?.error}</div>}
    </form>
  );
}
