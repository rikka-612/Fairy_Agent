import { bakeFigureStyles } from "./plot/fit";
import { createContext, useCallback, useContext, useEffect, useId, useLayoutEffect, useRef, useState } from "react";
import { invoke } from "@tauri-apps/api/core";
import { copyFromButton } from "./clipboard";
import type { Checklist, Draft } from "./markdown";

export function useChecklistStates() {
  const [states, setStates] = useState(() => new Map<string, boolean>());
  useEffect(() => {
    invoke<Record<string, boolean>>("checklists_state").then((saved) => {
      // A toggle may have completed while the initial snapshot was loading.
      setStates((current) => new Map([...Object.entries(saved), ...current]));
    }).catch((error) => {
      void invoke("frontend_log", { msg: `checklists_state failed: ${error}` }).catch(() => {});
    });
  }, []);

  const toggle = useCallback(async (msgId: string, itemId: string, done: boolean) => {
    await invoke("checklist_toggle", { msgId, itemId, done });
    setStates((current) => new Map(current).set(`${msgId}:${itemId}`, done));
  }, []);

  return { states, toggle };
}

export const DeliverablesContext = createContext<{
  wechatConnected: boolean;
  fillComposer: (value: string) => void;
  checklists: ReturnType<typeof useChecklistStates>;
} | null>(null);

export function ChecklistCard({ data, msgId }: { data: Checklist; msgId?: string }) {
  const context = useContext(DeliverablesContext);
  const [pending, setPending] = useState(() => new Map<string, boolean>());
  const [error, setError] = useState("");
  const titleId = useId();
  const items = data.items.map((item) => ({
    ...item,
    done: pending.get(item.id) ?? context?.checklists.states.get(`${msgId}:${item.id}`) ?? item.done,
  }));
  const completed = items.filter((item) => item.done).length;

  const toggle = async (itemId: string, done: boolean) => {
    if (!msgId || !context) return;
    setError("");
    setPending((current) => new Map(current).set(itemId, done));
    try {
      await context.checklists.toggle(msgId, itemId, done);
    } catch (reason) {
      setError(`清单更新失败 · ${reason}`);
    } finally {
      setPending((current) => {
        const next = new Map(current);
        next.delete(itemId);
        return next;
      });
    }
  };

  return (
    <section className="deliverable-card checklist-card" aria-labelledby={titleId}>
      <header className="deliverable-header">
        <strong id={titleId}>{data.title}</strong>
        <span className="checklist-count" aria-label={`已完成 ${completed} 项，共 ${items.length} 项`} aria-live="polite">
          {completed}/{items.length}
        </span>
      </header>
      <ul className="checklist-items">
        {items.map((item) => (
          <li className={`checklist-item${item.done ? " done" : ""}`} key={item.id}>
            <label className="checklist-label">
              <input type="checkbox" checked={item.done} disabled={!msgId} aria-disabled={pending.has(item.id)}
                onChange={(e) => { if (!pending.has(item.id)) void toggle(item.id, e.currentTarget.checked); }} />
              <span className="checklist-box" aria-hidden="true" />
              <span>
                <span className="checklist-text">{item.text}</span>
                {item.note && <small className="checklist-note">{item.note}</small>}
              </span>
            </label>
            {!item.done && msgId && context && (
              <div className="checklist-actions">
                <button type="button" aria-label={`提醒 · ${item.text}`} onClick={() => context.fillComposer(`帮我为「${item.text}」设置一个提醒`)}>提醒</button>
                <button type="button" aria-label={`跟踪 · ${item.text}`} onClick={() => context.fillComposer(`帮我持续跟踪「${item.text}」`)}>跟踪</button>
              </div>
            )}
          </li>
        ))}
      </ul>
      {error && <div className="deliverable-error" role="alert">{error}</div>}
    </section>
  );
}

const draftKinds = { email: "邮件", message: "消息", note: "便笺" };

export function DraftCard({ data, streaming }: { data: Draft; streaming: boolean }) {
  const wechatConnected = useContext(DeliverablesContext)?.wechatConnected;
  const [body, setBody] = useState(data.body);
  const [sending, setSending] = useState(false);
  const [sent, setSent] = useState(false);
  const [error, setError] = useState("");
  const titleId = useId();
  const fullText = data.subject ? `${data.subject}\n\n${body}` : body;

  const send = async () => {
    setSending(true);
    setSent(false);
    setError("");
    try {
      await invoke("wechat_send_text_cmd", { text: fullText });
      setSent(true);
    } catch (reason) {
      setError(`微信发送失败 · ${reason}`);
    } finally {
      setSending(false);
    }
  };

  return (
    <section className="deliverable-card draft-card" aria-labelledby={titleId}>
      <header className="deliverable-header">
        <span className="draft-kind">{draftKinds[data.kind]}</span>
        <strong id={titleId}>{data.title}</strong>
      </header>
      {(data.to || data.subject) && (
        <dl className="draft-meta">
          {data.to && <><dt>To</dt><dd>{data.to}</dd></>}
          {data.subject && <><dt>Subject</dt><dd>{data.subject}</dd></>}
        </dl>
      )}
      <div className="draft-editor" data-value={body}>
        <textarea aria-label={`${data.title}正文`} value={body} readOnly={streaming || sending} onChange={(e) => {
          setBody(e.currentTarget.value);
          setSent(false);
        }} />
      </div>
      {!streaming && (
        <footer className="draft-actions">
          <button type="button" disabled={!fullText.trim()} onClick={async (e) => {
            setError("");
            if (!await copyFromButton(e.currentTarget, fullText)) setError("复制失败，请重试。");
          }}><span>复制全文</span><span role="status">已复制</span></button>
          {wechatConnected && (
            <button type="button" disabled={sending || !fullText.trim()} onClick={send}>
              {sending ? "发送中…" : "发到微信"}
            </button>
          )}
          {sent && <span className="deliverable-status" role="status">已发送</span>}
        </footer>
      )}
      {error && <div className="deliverable-error" role="alert">{error}</div>}
    </section>
  );
}

function figureImage(svg: SVGSVGElement) {
  const { width, height } = svg.viewBox.baseVal;
  if (!(width > 0 && height > 0 && Number.isFinite(width) && Number.isFinite(height))) {
    throw new Error("图形尺寸无效。");
  }
  const size = svg.getBoundingClientRect();
  const longestSide = Math.min(2048, Math.max(960, width * 2, height * 2, size.width * 2, size.height * 2));
  const scale = longestSide / Math.max(width, height);
  const w = Math.max(1, Math.round(width * scale));
  const h = Math.max(1, Math.round(height * scale));
  const style = getComputedStyle(svg);
  const clone = svg.cloneNode(true) as SVGSVGElement;
  bakeFigureStyles(svg, clone);
  clone.setAttribute("width", String(w));
  clone.setAttribute("height", String(h));
  clone.setAttribute("color", style.color);
  if (!clone.hasAttribute("font-family")) clone.setAttribute("font-family", style.fontFamily);

  // Standalone SVG images cannot inherit the palette from Fairy's document.
  for (const node of [clone, ...Array.from(clone.querySelectorAll("[fill], [stroke], [stop-color]"))]) {
    for (const attr of ["fill", "stroke", "stop-color"]) {
      const match = node.getAttribute(attr)?.match(/^var\((--[\w-]+)(?:,\s*(.+))?\)$/);
      if (match) node.setAttribute(attr, style.getPropertyValue(match[1]).trim() || match[2] || "none");
    }
  }

  const blob = new Blob([new XMLSerializer().serializeToString(clone)], { type: "image/svg+xml;charset=utf-8" });
  return { blob, w, h, paper: style.getPropertyValue("--figure-paper").trim() };
}

async function pngBase64(svg: SVGSVGElement) {
  const { blob, w, h, paper } = figureImage(svg);
  const url = URL.createObjectURL(blob);
  try {
    const image = new Image();
    await new Promise<void>((resolve, reject) => {
      image.onload = () => resolve();
      image.onerror = () => reject(new Error("无法读取图形。"));
      image.src = url;
    });
    const canvas = document.createElement("canvas");
    canvas.width = w;
    canvas.height = h;
    const ctx = canvas.getContext("2d");
    if (!ctx) throw new Error("无法创建图片画布。");
    ctx.fillStyle = paper || "#fff";
    ctx.fillRect(0, 0, w, h);
    ctx.drawImage(image, 0, 0, w, h);
    return canvas.toDataURL("image/png").split(",", 2)[1];
  } finally {
    URL.revokeObjectURL(url);
  }
}

function FigureLightbox({ blob, title, close }: { blob: Blob; title: string; close: () => void }) {
  const dialog = useRef<HTMLDialogElement>(null);
  const img = useRef<HTMLImageElement>(null);
  const titleId = useId();

  useLayoutEffect(() => {
    const modal = dialog.current!;
    const url = URL.createObjectURL(blob);
    img.current!.src = url;
    modal.showModal();
    return () => {
      modal.close();
      URL.revokeObjectURL(url);
    };
  }, [blob]);

  return (
    <dialog ref={dialog} className="figure-lightbox" aria-labelledby={titleId}
      onCancel={(e) => { e.preventDefault(); close(); }}
      onClick={(e) => { if (e.target === e.currentTarget) close(); }}>
      <div className="figure-lightbox-body">
        <header className="deliverable-header">
          <strong id={titleId}>{title}</strong>
          <button type="button" onClick={close} aria-label="关闭" autoFocus>×</button>
        </header>
        <img ref={img} alt={title} />
      </div>
    </dialog>
  );
}

export function FigureActions({ svg }: { svg: SVGSVGElement }) {
  const wechatConnected = useContext(DeliverablesContext)?.wechatConnected;
  const [preview, setPreview] = useState<Blob | null>(null);
  const [busy, setBusy] = useState<"save" | "send" | null>(null);
  const [status, setStatus] = useState("");
  const [error, setError] = useState("");
  const title = svg.getAttribute("aria-label") || svg.querySelector("title")?.textContent?.trim() || "图表";

  const zoom = () => {
    setError("");
    try {
      setPreview(figureImage(svg).blob);
    } catch (reason) {
      setError(String(reason));
    }
  };

  const exportFigure = async (action: "save" | "send") => {
    setBusy(action);
    setError("");
    setStatus("");
    try {
      const dataBase64 = await pngBase64(svg);
      const path = await invoke<string>("save_figure_png", { name: title, dataBase64 });
      if (action === "send") {
        await invoke("wechat_send_file_cmd", { path });
        setStatus("已发送");
      } else {
        setStatus("已保存");
        await invoke("open_local_file", { path }).catch((reason) => setError(`${path} · ${reason}`));
      }
    } catch (reason) {
      setError(String(reason));
    } finally {
      setBusy(null);
    }
  };

  return (
    <>
      <div className="figure-actions" role="group" aria-label="图形操作">
        <button type="button" onClick={zoom}>放大</button>
        <button type="button" disabled={busy !== null} onClick={() => void exportFigure("save")}>{busy === "save" ? "保存中…" : "保存"}</button>
        {wechatConnected && <button type="button" disabled={busy !== null} onClick={() => void exportFigure("send")}>{busy === "send" ? "发送中…" : "发微信"}</button>}
      </div>
      {status && <div className="deliverable-status figure-status" role="status">{status}</div>}
      {error && <div className="deliverable-error" role="alert">{error}</div>}
      {preview && <FigureLightbox blob={preview} title={title} close={() => setPreview(null)} />}
    </>
  );
}
