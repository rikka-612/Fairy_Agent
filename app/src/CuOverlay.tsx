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

export default function CuOverlay() {
  const { app, fullOverlay, foreground, visible, stopping, esc, learning } = useComputerUseStatus();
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
          <FairyEye size={68} state={stopping ? "alert" : "thinking"} />
        </div>
        <div className="cuo-banner">
          <span className="cuo-dot" />
          <span className="cuo-title">
            {stopping ? "Fairy 正在停止…" : app ? `Fairy is using · ${app}` : "Fairy is using"}
          </span>
          {!stopping && esc && <kbd className="cuo-esc" title="按 Esc 停止">Esc</kbd>}
        </div>
      </div>
    </div>
  );
}
