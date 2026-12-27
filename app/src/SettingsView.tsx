import { useEffect, useRef, useState } from "react";
import { invoke } from "@tauri-apps/api/core";
import { ChatgptCard } from "./ChatgptCard";
import { VoiceKeyForm } from "./VoiceKeyForm";

const sections = ["对话与账号", "视频流与决策", "语音转写"] as const;

export function SettingsView() {
  const [section, setSection] = useState<typeof sections[number]>("对话与账号");
  return (
    <>
      <div className="settings-tabs" role="group" aria-label="设置类别">
        {sections.map(name => (
          <button key={name} type="button" aria-pressed={section === name} onClick={() => setSection(name)}>
            {name}
          </button>
        ))}
      </div>
      <div className="scroll settings-scroll" key={section}>
        {section === "对话与账号" && <><ChatgptCard /><ModelKeyForm /></>}
        {section === "视频流与决策" && <LiveSettings />}
        {section === "语音转写" && <VoiceKeyForm />}
      </div>
    </>
  );
}

const slots = {
  primary: "默认供应商",
  deep: "主对话 / 深度模型",
  fast: "轻量后台",
  agent: "任务助手 / 短对话",
};

function ModelKeyForm() {
  const [slot, setSlot] = useState<keyof typeof slots>("primary");
  const password = useRef<HTMLInputElement>(null);
  const [filled, setFilled] = useState(false);
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState("");
  const [saved, setSaved] = useState("");
  const save = async () => {
    const key = password.current?.value.trim();
    if (!key || busy) return;
    setBusy(true);
    setError("");
    try {
      const result = await invoke<{ ok: boolean; error: string; warning: string | null }>("setup_api_key", { key, slot });
      if (!result.ok) {
        setError(result.error);
        return;
      }
      setSaved("已验证并保存，正在重启 Fairy…" + (result.warning ?? ""));
      window.setTimeout(() => void invoke("setup_finish"), 1400);
    } catch (e) {
      setError(String(e));
    } finally {
      setBusy(false);
    }
  };
  return (
    <form className="wx-card mail-form" aria-label="对话模型设置"
      onSubmit={e => { e.preventDefault(); void save(); }}>
      <div className="wx-head">
        <span className="wx-title">模型 API Key</span>
        <select aria-label="密钥用途" value={slot} disabled={busy || !!saved}
          onChange={e => { setSlot(e.target.value as keyof typeof slots); setFilled(false); setError(""); }}>
          {Object.entries(slots).map(([id, name]) => <option key={id} value={id}>{name}</option>)}
        </select>
      </div>
      {saved ? <div role="status" className="wx-done">{saved}</div> : <>
        <div className="mail-hint">国内模型优先直连，国外模型默认使用代理。保存后 Fairy 会自动重启。</div>
        <div className="settings-entry">
          <input key={slot} ref={password} type="password" placeholder={`粘贴${slots[slot]} API Key`}
            aria-label={`${slots[slot]} API Key`} autoComplete="off" spellCheck={false}
            disabled={busy} onChange={e => { setFilled(!!e.target.value.trim()); setError(""); }} />
          <button className="wx-btn" disabled={!filled || busy}>{busy ? "验证中…" : "验证并保存"}</button>
        </div>
      </>}
      {error && <div role="alert" className="mail-error">{error}</div>}
    </form>
  );
}

const videos = { gemini: "Gemini Live", qwen: "千问 Omni" };
const sources = { stored: "系统凭据", environment: "环境变量", file: "本机配置", unset: "未配置" };
type Video = keyof typeof videos;
type Status = { active: Video } & Record<Video | "systemOne", keyof typeof sources>;
type Change =
  | { action: "select" | "removeVideo"; model: Video }
  | { action: "saveVideo"; model: Video; key: string }
  | { action: "saveDecision"; key: string }
  | { action: "removeDecision" };

function LiveSettings() {
  const [status, setStatus] = useState<Status>();
  const [picked, setPicked] = useState<Video>();
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState("");
  const update = async (change: Change | null) => {
    setBusy(true);
    setError("");
    try {
      setStatus(await invoke<Status>("live_settings", { change }));
      return true;
    } catch (e) {
      setError(String(e));
      return false;
    } finally {
      setBusy(false);
    }
  };
  useEffect(() => { void update(null); }, []);
  if (!status) return error ? <div className="mail-error" role="alert">{error}</div> :
    <div className="mail-hint">正在读取 Live 设置…</div>;

  const video = picked ?? status.active;
  return <>
    <section className="wx-card">
      <div className="wx-head">
        <span className="wx-title">视频流模型</span>
        <span className="settings-source">{status[status.active] === "unset" ? "未启用" : `当前 · ${videos[status.active]}`}</span>
      </div>
      <div className="settings-tabs" role="group" aria-label="视频流模型">
        {(Object.keys(videos) as Video[]).map(model => (
          <button type="button" key={model} aria-pressed={model === video} disabled={busy}
            onClick={() => { setPicked(model); setError(""); }}>{videos[model]}</button>
        ))}
      </div>
      <div className="mail-hint">Live 会把语音和画面发给所选模型。切换后，在浮条的「⋯」里选择「退出 Live」，下次进入时生效。普通聊天的语音转文字不受影响。</div>
      <LiveKeyEditor key={video} status={status} model={video} busy={busy} update={update} />
    </section>
    <section className="wx-card">
      <div className="wx-head">
        <span className="wx-title">决策模型</span>
        <span className="settings-source">豆包 SystemOne</span>
      </div>
      <div className="mail-hint">使用火山方舟 API Key，为桌面操作定位点击位置、复核执行结果。</div>
      <LiveKeyEditor status={status} model="systemOne" busy={busy} update={update} />
    </section>
    {error && <div className="mail-error" role="alert">{error}</div>}
  </>;
}

function LiveKeyEditor({ status, model, busy, update }: {
  status: Status; model: Video | "systemOne"; busy: boolean; update: (change: Change) => Promise<boolean>;
}) {
  const decision = model === "systemOne";
  const name = decision ? "豆包 SystemOne" : videos[model];
  const source = status[model];
  const [mode, setMode] = useState<"view" | "edit" | "remove">("view");
  const [filled, setFilled] = useState(false);
  const password = useRef<HTMLInputElement>(null);
  const edit = source === "unset" || mode === "edit";
  const save = async (change: Change) => {
    if (!await update(change)) return;
    setMode("view");
    setFilled(false);
  };
  return (
    <form className="mail-form settings-key" aria-label={`${name} 密钥`}
      onSubmit={e => {
        e.preventDefault();
        const key = password.current?.value.trim();
        if (key && !busy) void save(decision ? { action: "saveDecision", key } : { action: "saveVideo", model, key });
      }}>
      {edit ? <div className="settings-entry">
        <input type="password" ref={password} aria-label={`${name} API Key`} autoComplete="off" spellCheck={false}
          placeholder={`粘贴${decision ? "火山方舟" : name} API Key`} disabled={busy}
          onChange={e => setFilled(!!e.target.value.trim())} />
        <button className="wx-btn" disabled={!filled || busy}>{decision ? "保存密钥" : "保存并启用"}</button>
        {mode === "edit" && <button type="button" className="wx-btn wx-btn-subtle" disabled={busy}
          onClick={() => { setMode("view"); setFilled(false); }}>取消</button>}
      </div> : mode === "remove" ? <>
        <div className="mail-hint">从系统凭据移除 {name} 密钥？已有的本机配置或环境变量会恢复生效。</div>
        <div className="speech-actions">
          <button type="button" className="wx-btn" disabled={busy}
            onClick={() => void save(decision ? { action: "removeDecision" } : { action: "removeVideo", model })}>确认移除</button>
          <button type="button" className="wx-btn wx-btn-subtle" disabled={busy} onClick={() => setMode("view")}>取消</button>
        </div>
      </> : <div className="speech-actions">
        <span className="wx-dot on" />
        <span className="settings-source" role="status">已配置 · {sources[source]}</span>
        {!decision && model !== status.active && <button type="button" className="wx-btn" disabled={busy}
          onClick={() => void save({ action: "select", model })}>启用</button>}
        <button type="button" className="wx-btn wx-btn-subtle" disabled={busy} onClick={() => setMode("edit")}>更换密钥</button>
        {source === "stored" && <button type="button" className="wx-btn wx-btn-subtle" disabled={busy}
          onClick={() => setMode("remove")}>移除</button>}
      </div>}
    </form>
  );
}
