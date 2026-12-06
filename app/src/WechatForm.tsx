import { useCallback, useEffect, useState } from "react";
import { invoke } from "@tauri-apps/api/core";
import QRCode from "qrcode";

type WechatStatus = {
  connected: boolean;
  botId: string;
  userId: string;
};

type QrStart = {
  qrcode: string;
  qrContent: string;
};

type QrPoll = {
  status: "wait" | "scaned" | "confirmed" | "expired" | string;
  botId?: string;
  userId?: string;
};

export function WechatForm() {
  const [status, setStatus] = useState<WechatStatus | null>(null);
  const [qrcode, setQrcode] = useState<string>("");
  const [qrImg, setQrImg] = useState<string>("");
  const [phase, setPhase] = useState<"loading" | "wait" | "scaned" | "confirmed" | "expired" | "error">("loading");
  const [error, setError] = useState<string>("");

  const startQr = useCallback(async () => {
    setPhase("loading");
    setError("");
    setQrImg("");
    setQrcode("");
    try {
      const res = await invoke<QrStart>("wechat_qr_start");
      const dataUrl = await QRCode.toDataURL(res.qrContent, {
        width: 200,
        margin: 1,
        color: { dark: "#111827", light: "#ffffff" },
      });
      setQrcode(res.qrcode);
      setQrImg(dataUrl);
      setPhase("wait");
    } catch (e) {
      setError(String(e));
      setPhase("error");
    }
  }, []);

  useEffect(() => {
    let alive = true;
    invoke<WechatStatus>("wechat_status")
      .then((s) => {
        if (!alive) return;
        setStatus(s);
        if (s.connected) {
          setPhase("confirmed");
        } else {
          startQr();
        }
      })
      .catch(() => {
        if (alive) startQr();
      });
    return () => {
      alive = false;
    };
  }, [startQr]);

  useEffect(() => {
    if (!qrcode || (phase !== "wait" && phase !== "scaned")) return;
    let alive = true;
    let timer: number | undefined;
    const tick = async () => {
      try {
        const res = await invoke<QrPoll>("wechat_qr_poll", { qrcode });
        if (!alive) return;
        if (res.status === "confirmed") {
          setStatus({ connected: true, botId: res.botId ?? "", userId: res.userId ?? "" });
          setPhase("confirmed");
          return;
        }
        if (res.status === "expired") {
          setPhase("expired");
          return;
        }
        if (res.status === "scaned") {
          setPhase("scaned");
        }
      } catch (e) {
        if (!alive) return;
        setError(String(e));
      }
      if (alive) timer = window.setTimeout(tick, 1500);
    };
    timer = window.setTimeout(tick, 1500);
    return () => {
      alive = false;
      if (timer) clearTimeout(timer);
    };
  }, [qrcode, phase]);

  const disconnect = async () => {
    await invoke("wechat_disconnect_cmd").catch(() => {});
    setStatus({ connected: false, botId: "", userId: "" });
    startQr();
  };

  return (
    <div className="wx-card">
      <div className="wx-head">
        <span className={`wx-dot ${phase === "confirmed" ? "on" : ""}`} />
        <span className="wx-title">个人微信连接（iLink）</span>
        {phase === "confirmed" && (
          <button type="button" className="wx-btn wx-btn-subtle" onClick={disconnect}>
            断开连接
          </button>
        )}
      </div>

      {phase === "confirmed" ? (
        <div className="wx-done">
          已连接个人微信{status?.userId ? `（${status.userId.slice(0, 16)}…）` : ""}。现在可以直接在手机微信里给 Fairy 发消息派活，后台任务完成与提醒也会自动推送到微信。
        </div>
      ) : (
        <div className="wx-body">
          {qrImg ? (
            <img className="wx-qr" src={qrImg} alt="微信扫码绑定二维码" />
          ) : (
            <div className="wx-qr placeholder">{phase === "loading" ? "正在获取二维码…" : "二维码不可用"}</div>
          )}
          <div className="wx-hint">
            {phase === "wait" && "用手机个人微信「扫一扫」上方二维码"}
            {phase === "scaned" && "已扫码，请在手机微信上点「确认」"}
            {phase === "expired" && "二维码已过期，请点击刷新"}
            {phase === "error" && (error || "获取二维码失败")}
          </div>
          {(phase === "expired" || phase === "error" || phase === "wait") && (
            <button type="button" className="wx-btn" onClick={startQr}>
              刷新二维码
            </button>
          )}
        </div>
      )}
    </div>
  );
}
