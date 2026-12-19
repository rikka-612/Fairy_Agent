import { useEffect, useState } from "react";
import { invoke } from "@tauri-apps/api/core";
import { listen } from "@tauri-apps/api/event";

type BridgeStatus = {
  connected: boolean;
  browser: "edge" | "chrome" | null;
  connectedBrowsers: ("chrome" | "edge")[];
  port: number;
  pairCode: string | null;
  extensionDir: string;
};

export function BrowserBridgeCard() {
  const [status, setStatus] = useState<BridgeStatus>();
  const [message, setMessage] = useState("");
  const [busy, setBusy] = useState(false);

  useEffect(() => {
    let active = true;
    const load = () => {
      void invoke<BridgeStatus>("workflow_bridge_status")
        .then(value => { if (active) setStatus(value); })
        .catch(error => { if (active) setMessage(String(error)); });
    };
    load();
    const unlisten = listen("workflow:bridge", load);
    const timer = window.setInterval(load, 5000);
    return () => {
      active = false;
      clearInterval(timer);
      void unlisten.then(stop => stop());
    };
  }, []);

  async function refresh() {
    setBusy(true);
    try {
      setStatus(await invoke<BridgeStatus>("workflow_bridge_pair_code"));
      setMessage("");
    } catch (error) {
      setMessage(String(error));
    } finally {
      setBusy(false);
    }
  }

  async function copyCode() {
    if (!status?.pairCode) return;
    try {
      await navigator.clipboard.writeText(status.pairCode);
      setMessage("已复制配对码");
    } catch {
      setMessage("请选中配对码后手动复制");
    }
  }

  return (
    <section className="mail-form workflow-card" aria-label="浏览器扩展配对">
      <div className="workflow-card-heading">
        <strong>浏览器扩展</strong>
        <span role="status" data-connected={status?.connected}>
          {status?.connected ? "已连接 " + status.connectedBrowsers.map(b => b === "edge" ? "Edge" : "Chrome").join("、") : "未连接"}
        </span>
      </div>
      {status && <>
        <div className="workflow-bridge-values">
          <span>本地端口 <code>{status.port || "不可用"}</code></span>
          <span>配对码 <code>{status.pairCode ?? "—"}</code></span>
        </div>
        <div className="workflow-directory" title={status.extensionDir}>{status.extensionDir}</div>
      </>}
      <div className="main-approve">
        <button onClick={() => void invoke("workflow_open_extension_dir").catch(error => setMessage(String(error)))}>打开扩展文件夹</button>
        <button onClick={() => void refresh()} disabled={busy}>刷新配对码</button>
        <button className="primary" onClick={() => void copyCode()} disabled={!status?.pairCode}>复制配对码</button>
      </div>
      {(status?.connectedBrowsers.length ?? 0) < 2 && <small>Chrome 和 Edge 可同时连接。在浏览器中加载此扩展，每个浏览器使用单独的配对码。</small>}
      {message && <small role="status">{message}</small>}
    </section>
  );
}

type ParamValue = string | number | boolean | string[];
type FieldKind = "fixed" | "user" | "file" | "upload";
type Field = { step: number; label: string; kind: FieldKind; from?: string; param?: string; value?: ParamValue };
type WorkflowInfo = {
  id: string;
  params: { name: string; description: string; default?: ParamValue; multiple?: boolean; kind?: "file"; from?: string }[];
  fields: Field[];
  fieldsConfirmed: boolean;
  steps?: string[];
};

const show = (value?: ParamValue) => Array.isArray(value) ? value.join("、") : String(value ?? "");

// Which fields stay as demonstrated, which the user gives each run, and which are read
// from an uploaded file. Confirmed once after recording; changeable later.
function FieldsEditor({ id, info }: { id: string; info: WorkflowInfo }) {
  const files = info.params.filter(p => p.kind === "file").map(p => p.name);
  const [draft, setDraft] = useState<Record<number, { kind: FieldKind; from?: string }>>({});
  const [saving, setSaving] = useState(false);
  const [error, setError] = useState("");
  const current = (field: Field) => draft[field.step] ?? { kind: field.kind, from: field.from };
  async function confirm() {
    setSaving(true);
    setError("");
    try {
      const fields = info.fields.filter(f => f.kind !== "upload")
        .filter(f => { const d = draft[f.step]; return d && (d.kind !== f.kind || d.from !== f.from); })
        .map(f => ({ step: f.step, kind: draft[f.step].kind, from: draft[f.step].from }));
      await invoke("workflow_set_fields_cmd", { id, fields });
      setDraft({});
    } catch (error) {
      setError(String(error));
    } finally {
      setSaving(false);
    }
  }
  if (!info.fields.length) return null;
  return (
    <div className="workflow-fields">
      <span>{info.fieldsConfirmed ? "字段" : "请确认这些字段以后怎么填"}</span>
      {info.fields.map(field => {
        const value = current(field);
        if (field.kind === "upload") return <div key={field.step} className="workflow-field"><b>{field.label}</b><small>每次上传你给的文件</small></div>;
        return (
          <div key={field.step} className="workflow-field">
            <b>{field.label}</b>
            <select value={value.kind} disabled={saving}
              onChange={event => {
                const kind = event.target.value as FieldKind;
                setDraft(previous => ({ ...previous, [field.step]: { kind, from: kind === "file" ? value.from ?? files[0] : undefined } }));
              }}>
              <option value="fixed">固定{field.kind === "fixed" && field.value !== undefined ? `：${show(field.value)}` : "为示范时的值"}</option>
              <option value="user">每次由我提供</option>
              {files.length > 0 && <option value="file">从文件里读取</option>}
            </select>
            {value.kind === "file" && (
              <select value={value.from} disabled={saving}
                onChange={event => setDraft(previous => ({ ...previous, [field.step]: { kind: "file", from: event.target.value } }))}>
                {files.map(name => <option key={name} value={name}>{name}</option>)}
              </select>
            )}
          </div>
        );
      })}
      {(!info.fieldsConfirmed || Object.keys(draft).length > 0) && (
        <button type="button" disabled={saving} onClick={() => void confirm()}>{saving ? "正在保存…" : "确认字段"}</button>
      )}
      {error && <small role="alert">{error}</small>}
    </div>
  );
}

// A saved workflow in the chat: its fields to confirm, or its steps. It runs when the
// user asks Fairy in the chat, never from here: Fairy fills the values (reading files
// as needed) and shows where each came from before anything is submitted.
export function WorkflowCard({ id }: { id: string }) {
  const [info, setInfo] = useState<WorkflowInfo>();
  const [loaded, setLoaded] = useState(false);
  const [error, setError] = useState("");

  useEffect(() => {
    let active = true;
    const load = () => {
      void invoke<WorkflowInfo[]>("workflow_list_cmd")
        .then(list => {
          if (!active) return;
          setInfo(list.find(item => item.id === id));
          setLoaded(true);
        })
        .catch(error => { if (active) setError(String(error)); });
    };
    load();
    const unlisten = listen("workflow:list", load);
    return () => {
      active = false;
      void unlisten.then(stop => stop());
    };
  }, [id]);

  if (loaded && !info) return <div className="mail-form done">工作流已删除</div>;
  return (
    <div className="mail-form workflow-card">
      {info && <FieldsEditor id={id} info={info} />}
      {info && !info.fields.length && !!info.steps?.length &&
        <ol className="workflow-steps">{info.steps.map((step, i) => <li key={i}>{step}</li>)}</ol>}
      {info && <small>以后在对话里跟 Fairy 说要做这件事，她会自己运行。</small>}
      {error && <small role="alert">{error}</small>}
    </div>
  );
}
