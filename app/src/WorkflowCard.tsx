import { useEffect, useState } from "react";
import { invoke } from "@tauri-apps/api/core";
import { listen } from "@tauri-apps/api/event";

type BridgeStatus = {
  connected: boolean;
  browser: "edge" | "chrome" | null;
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
          {status?.connected ? "已连接 " + (status.browser === "edge" ? "Edge" : "Chrome") : "未连接"}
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
      {!status?.connected && <small>在 Chrome 或 Edge 的扩展页面开启开发者模式，选择「加载已解压的扩展程序」，再填写端口和配对码。</small>}
      {message && <small role="status">{message}</small>}
    </section>
  );
}

type ParamValue = string | number | boolean | string[];
type WorkflowInfo = {
  id: string;
  params: { name: string; description: string; default?: ParamValue; multiple?: boolean }[];
};
type WorkflowResult = { outputs: unknown[]; last_download: string | null; healed_steps: number };

export function WorkflowCard({ id }: { id: string }) {
  const [info, setInfo] = useState<WorkflowInfo>();
  const [loaded, setLoaded] = useState(false);
  const [fields, setFields] = useState<Record<string, string>>({});
  const [result, setResult] = useState<WorkflowResult>();
  const [error, setError] = useState("");
  const [running, setRunning] = useState(false);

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

  async function run(event: React.FormEvent) {
    event.preventDefault();
    if (!info || running) return;
    setResult(undefined);
    setError("");
    setRunning(true);
    try {
      const values: Record<string, ParamValue> = {};
      for (const param of info.params) {
        const field = fields[param.name];
        if (field === undefined) {
          if (param.default !== undefined) values[param.name] = param.default;
        } else {
          values[param.name] = param.multiple ? field.split("\n").filter(Boolean) : field;
        }
      }
      setResult(await invoke<WorkflowResult>("workflow_run_cmd", { id, params: values }));
    } catch (error) {
      setError(String(error));
    } finally {
      setRunning(false);
    }
  }

  if (loaded && !info) return <div className="mail-form done">工作流已删除</div>;
  return (
    <form className="mail-form workflow-card" onSubmit={run}>
      {info?.params.map(param => {
        const initial = Array.isArray(param.default) ? param.default.join("\n") : String(param.default ?? "");
        const props = {
          value: fields[param.name] ?? initial,
          disabled: running,
          required: param.default === undefined,
          onChange: (event: React.ChangeEvent<HTMLInputElement | HTMLTextAreaElement>) =>
            setFields(previous => ({ ...previous, [param.name]: event.target.value })),
        };
        return (
          <label key={param.name}>
            <span>{param.description || param.name} <code>{param.name}</code></span>
            {param.multiple ? <textarea {...props} placeholder="每行一个选项" rows={3} /> : <input {...props} />}
          </label>
        );
      })}
      <div className="main-approve">
        <button type="submit" className="primary" disabled={!info || running}>{running ? "正在运行…" : "运行工作流"}</button>
      </div>
      {error && <small role="alert">{error}</small>}
      {result && <>
        <small role="status">已完成{result.healed_steps > 0 && " · 已修复 " + result.healed_steps + " 步"}</small>
        {result.last_download && <div className="workflow-directory">{result.last_download}</div>}
        {result.outputs.length > 0 && <pre className="action-preview">{result.outputs.map(output =>
          typeof output === "string" ? output : JSON.stringify(output, null, 2)).join("\n\n")}</pre>}
      </>}
    </form>
  );
}
