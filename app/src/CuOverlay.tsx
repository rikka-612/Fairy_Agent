import { useEffect, useState } from "react";
import { invoke } from "@tauri-apps/api/core";
import { listen } from "@tauri-apps/api/event";
import { FairyEye } from "./FairyEye";
import "./App.css";

export type ComputerUseStatus = {
  taskId?: string;
  app?: string;
  stopping?: boolean;
  fullOverlay?: boolean;
  foreground: boolean;
  visible?: boolean;
  esc: boolean;
  /** Recording a workflow: Fairy watches the user's demonstration. */
  learning?: boolean;
  /** The task stopped to ask the user this, and waits for the answer. */
  asking?: string | null;
};

export function useComputerUseStatus() {
  const [status, setStatus] = useState<ComputerUseStatus>({ fullOverlay: false, foreground: false, visible: false, esc: false });
  useEffect(() => {
    let active = true;
    let received = false;
    const listener = listen<ComputerUseStatus>("cu:overlay", ({ payload }) => {
      received = true;
      if (active) setStatus(payload);
    });
    listener.then(() => invoke<ComputerUseStatus>("cu_overlay_state")).then((initial) => {
      if (active && !received) setStatus(initial);
    }).catch(() => {});
    return () => {
      active = false;
      listener.then((unlisten) => unlisten()).catch(() => {});
    };
  }, []);
  return status;
}

/** The app's name for an English line: "文本编辑 (TextEdit)" → "TextEdit". */
export function englishAppName(app?: string): string | undefined {
  if (!app || /^(桌面|整个桌面|屏幕|整个屏幕|desktop|screen)$/i.test(app.trim())) return undefined;
  const inParens = app.match(/[(（]\s*([^()（）]*[A-Za-z][^()（）]*?)\s*[)）]\s*$/);
  if (inParens) return inParens[1];
  return app;
}

export default function CuOverlay() {
  const { app, fullOverlay, foreground, visible, stopping, esc, learning, asking } = useComputerUseStatus();
  if (!(visible ?? (fullOverlay || foreground))) return null;
  if (learning) {
    return (
      <div className="cuo cuo-learning">
        <div className="cuo-glow" />
        <div className="cuo-head">
          <div className="cuo-eye">
            <FairyEye size={68} state="hint" />
          </div>
          <div className="cuo-banner">
            <span className="cuo-dot" />
            <span className="cuo-title">Fairy is learning</span>
          </div>
        </div>
      </div>
    );
  }
  return (
    <div className="cuo">
      <div className="cuo-glow" />
      <div className="cuo-head">
        <div className="cuo-eye">
          <FairyEye size={68} state={stopping ? "alert" : asking ? "hint" : "thinking"} />
        </div>
        <div className="cuo-banner">
          <span className="cuo-dot" />
          <span className="cuo-title">
            {stopping
              ? "Fairy 正在停止…"
              : asking
                ? "Fairy has a question"
                : `Fairy is using ${englishAppName(app) ?? "your computer"}`}
          </span>
          {!stopping && esc && <kbd className="cuo-esc" title="按 Esc 停止">Esc</kbd>}
        </div>
      </div>
    </div>
  );
}
