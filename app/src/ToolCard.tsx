import { useEffect, useState } from "react";
import { invoke } from "@tauri-apps/api/core";

/** A tool Fairy wrote for itself (`install_tool`, kit/usertools.rs) that its review flagged, waiting for the user’s decision. */
type Staged = {
  id: string;
  tool: { name: string; description: string; parameters: unknown; runtime: string; timeoutS: number };
  script: string;
  replaces: boolean;
};

/**
 * Confirmation card under Fairy's reply. `form` is "tool:<id>" while waiting, then
 * "tool_done:<name>" or "tool_cancel:<name>". Only this click installs the tool.
 */
export function ToolCard({ msgId, form }: { msgId: string; form: string }) {
  const [kind, arg] = [form.slice(0, form.indexOf(":")), form.slice(form.indexOf(":") + 1)];
  const [staged, setStaged] = useState<Staged | null | undefined>(undefined);
  const [showParams, setShowParams] = useState(false);
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState<string | null>(null);

  useEffect(() => {
    if (kind !== "tool") return;
    invoke<Staged | null>("user_tool_preview", { id: arg })
      .then(setStaged)
      .catch(() => setStaged(null));
  }, [kind, arg]);

  if (kind === "tool_done") return <div className="skill-card settled">已安装自制工具「{arg}」，Fairy 之后可以直接用它。</div>;
  if (kind === "tool_cancel") return <div className="skill-card settled">已取消安装「{arg}」。</div>;
  if (staged === undefined) return <div className="skill-card settled">正在读取工具…</div>;
  if (staged === null) return <div className="skill-card settled">这个安装请求已过期。</div>;

  const decide = async (allow: boolean) => {
    if (busy) return;
    setBusy(true);
    setError(null);
    await invoke("user_tool_confirm", { id: staged.id, allow, msgId }).catch((e) => setError(String(e)));
    setBusy(false);
  };

  return (
    <div className="skill-card">
      <div className="skill-head">
        <svg className="skill-ico" viewBox="0 0 16 16" width="13" height="13" aria-hidden>
          <path d="M10.5 2.5a3 3 0 0 0-2.9 3.8L2.8 11.1a1.2 1.2 0 0 0 1.7 1.7l4.8-4.8a3 3 0 0 0 3.8-2.9l-1.7 1.1-1.6-.4-.4-1.6z" fill="none" stroke="currentColor" strokeWidth="1.2" strokeLinejoin="round" />
        </svg>
        <span className="skill-name">x_{staged.tool.name}</span>
        <span className="skill-meta">
          {staged.tool.runtime}
          {staged.replaces ? " · 将替换旧版本" : ""}
        </span>
      </div>
      <div className="skill-desc">{staged.tool.description}</div>
      <div className="skill-warn">装上后 Fairy 可以随时用你的权限运行这段脚本，请看一眼它会做什么。</div>
      <div className="skill-detail">
        <pre className="skill-body">{staged.script}</pre>
      </div>
      <button className="skill-toggle" onClick={() => setShowParams((o) => !o)}>
        {showParams ? "收起参数" : "查看参数"}
      </button>
      {showParams && (
        <div className="skill-detail">
          <pre className="skill-body">{JSON.stringify(staged.tool.parameters, null, 2)}</pre>
        </div>
      )}
      {error && <div className="mail-error">{error}</div>}
      <div className="main-approve">
        <button onClick={() => decide(false)} disabled={busy}>
          取消
        </button>
        <button className="primary" onClick={() => decide(true)} disabled={busy}>
          {busy ? "正在安装…" : "安装"}
        </button>
      </div>
    </div>
  );
}
