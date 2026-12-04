import { useEffect, useState } from "react";
import { invoke } from "@tauri-apps/api/core";

/** A skill staged by Fairy's `install_skill` (skills.rs), waiting for the user's decision. */
type Staged = {
  id: string;
  name: string;
  description: string;
  source: string;
  files: [string, number][];
  body: string;
  warnings: string[];
  replaces: boolean;
};

const size = (n: number) => (n < 1024 ? `${n} B` : n < 1024 * 1024 ? `${(n / 1024).toFixed(1)} KB` : `${(n / 1024 / 1024).toFixed(1)} MB`);

/**
 * Confirmation card under Fairy's reply. `form` is "skill:<id>" while waiting, then
 * "skill_done:<name>" or "skill_cancel:<name>". Only this click installs a skill.
 */
export function SkillCard({ msgId, form }: { msgId: string; form: string }) {
  const [kind, arg] = [form.slice(0, form.indexOf(":")), form.slice(form.indexOf(":") + 1)];
  const [staged, setStaged] = useState<Staged | null | undefined>(undefined);
  const [open, setOpen] = useState(false);
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState<string | null>(null);

  useEffect(() => {
    if (kind !== "skill") return;
    invoke<Staged | null>("skill_preview", { id: arg })
      .then(setStaged)
      .catch(() => setStaged(null));
  }, [kind, arg]);

  if (kind === "skill_done") return <div className="skill-card settled">已安装 skill「{arg}」，之后的任务里助手会按需使用它。</div>;
  if (kind === "skill_cancel") return <div className="skill-card settled">已取消安装「{arg}」。</div>;
  if (staged === undefined) return <div className="skill-card settled">正在读取 skill…</div>;
  if (staged === null) return <div className="skill-card settled">这个安装请求已过期。</div>;

  const decide = async (allow: boolean) => {
    if (busy) return;
    setBusy(true);
    setError(null);
    await invoke("skill_confirm", { id: staged.id, allow, msgId }).catch((e) => setError(String(e)));
    setBusy(false);
  };

  return (
    <div className="skill-card">
      <div className="skill-head">
        <svg className="skill-ico" viewBox="0 0 16 16" width="13" height="13" aria-hidden>
          <path d="M3 2.5h7l3 3v8H3z" fill="none" stroke="currentColor" strokeWidth="1.3" strokeLinejoin="round" />
          <path d="M5.5 8h5M5.5 10.5h3.5" stroke="currentColor" strokeWidth="1.3" strokeLinecap="round" />
        </svg>
        <span className="skill-name">{staged.name}</span>
        <span className="skill-meta">
          {staged.files.length} 个文件{staged.replaces ? " · 将替换已装版本" : ""}
        </span>
      </div>
      <div className="skill-desc">{staged.description}</div>
      <div className="skill-source" title={staged.source}>
        来源：{staged.source}
      </div>
      {staged.warnings.map((w) => (
        <div className="skill-warn" key={w}>
          {w}
        </div>
      ))}
      <button className="skill-toggle" onClick={() => setOpen((o) => !o)}>
        {open ? "收起内容" : "查看内容"}
      </button>
      {open && (
        <div className="skill-detail">
          <pre className="skill-body">{staged.body || "（SKILL.md 没有正文）"}</pre>
          <div className="skill-files">
            {staged.files.slice(0, 40).map(([f, n]) => (
              <div key={f}>
                <span>{f}</span>
                <span>{size(n)}</span>
              </div>
            ))}
            {staged.files.length > 40 && <div>…另有 {staged.files.length - 40} 个文件</div>}
          </div>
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
