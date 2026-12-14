import { invoke } from "@tauri-apps/api/core";
export const compressPastedImage = (blob: Blob): Promise<string | null> =>
  new Promise((resolve) => {
    const url = URL.createObjectURL(blob);
    const img = new Image();
    img.onload = () => {
      URL.revokeObjectURL(url);
      const MAX_EDGE = 1568;
      const scale = Math.min(1, MAX_EDGE / Math.max(img.naturalWidth || 1, img.naturalHeight || 1));
      const w = Math.max(1, Math.round(img.naturalWidth * scale));
      const h = Math.max(1, Math.round(img.naturalHeight * scale));
      const canvas = document.createElement("canvas");
      canvas.width = w;
      canvas.height = h;
      const ctx = canvas.getContext("2d");
      if (!ctx) return resolve(null);
      ctx.fillStyle = "#ffffff";
      ctx.fillRect(0, 0, w, h);
      ctx.drawImage(img, 0, 0, w, h);
      resolve(canvas.toDataURL("image/jpeg", 0.85));
    };
    img.onerror = () => {
      URL.revokeObjectURL(url);
      resolve(null);
    };
    img.src = url;
  });

export const readFileBase64 = (file: Blob): Promise<string> =>
  new Promise((resolve, reject) => {
    const reader = new FileReader();
    reader.onload = () => {
      const res = typeof reader.result === "string" ? reader.result : "";
      const idx = res.indexOf(",");
      resolve(idx >= 0 ? res.slice(idx + 1) : res);
    };
    reader.onerror = () => reject(reader.error ?? new Error("读取文件失败"));
    reader.readAsDataURL(file);
  });

export type ChatFile = { name: string; path: string; size: number };
export type Attachment = { image: string } | { file: ChatFile };

export async function prepareAttachment(file: File): Promise<Attachment> {
  if (file.type.startsWith("image/")) {
    const image = await compressPastedImage(file);
    if (!image) throw new Error("无法读取图片 " + file.name);
    return { image };
  }
  if (file.size > 25 * 1024 * 1024) throw new Error(file.name + " 超过 25 MB");
  return { file: await invoke<ChatFile>("save_chat_attachment", {
    name: file.name || "attachment", dataBase64: await readFileBase64(file),
  }) };
}
