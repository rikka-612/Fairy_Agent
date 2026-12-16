import { invoke } from "@tauri-apps/api/core";
// Keep a browser decoder for formats outside the native image codecs.
const browserImage = (blob: Blob): Promise<string | null> =>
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
      const ctx = canvas.getContext("2d", { willReadFrequently: true });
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
  if (file.size > 25 * 1024 * 1024) throw new Error(file.name + " 超过 25 MB");
  if (file.type.startsWith("image/") || (!file.type && /\.(png|jpe?g|gif|bmp|tiff?|webp)$/i.test(file.name))) {
    // Clipboard PNGs should not pass through a hardware-accelerated WebView
    // canvas. Preview exactly the bytes we send with the question.
    const image = !file.type || /^image\/(png|x-png|jpe?g|gif|bmp|tiff|webp)$/i.test(file.type)
      ? await invoke<string>("prepare_chat_image", { dataBase64: await readFileBase64(file) })
      : await browserImage(file);
    if (!image) throw new Error("无法读取图片 " + file.name);
    return { image };
  }
  return { file: await invoke<ChatFile>("save_chat_attachment", {
    name: file.name || "attachment", dataBase64: await readFileBase64(file),
  }) };
}

export type DraftFiles = { images: string[]; files: ChatFile[]; reading: boolean; error: string };
export const emptyDraft = (): DraftFiles => ({ images: [], files: [], reading: false, error: "" });

/** The paste event precedes Enter, but decoding may finish after it. A send
 * waits for this draft only, regardless of the timing of React renders. */
export class AttachmentDraft {
  private value = emptyDraft();
  private pending = Promise.resolve();
  private generation = 0;
  private waiting = false;
  private readonly changed: (value: DraftFiles) => void;

  constructor(changed: (value: DraftFiles) => void) {
    this.changed = changed;
  }

  private update(patch: Partial<DraftFiles>) {
    this.value = { ...this.value, ...patch };
    this.changed(this.value);
  }

  clear() {
    this.generation++;
    this.pending = Promise.resolve();
    this.waiting = false;
    this.update(emptyDraft());
  }

  remove(kind: "files" | "images", index: number) {
    this.update({ [kind]: this.value[kind].filter((_, i) => i !== index) });
  }

  dismissError() { this.update({ error: "" }); }

  addPath(file: ChatFile) {
    const { files } = this.value;
    if (files.length < 5 && !files.some((f) => f.path === file.path)) {
      this.update({ files: [...files, file] });
    }
  }

  add(files: File[], prepare = prepareAttachment) {
    const generation = this.generation;
    this.update({ reading: true, error: "" });
    const job = this.pending.then(async () => {
      for (const file of files.slice(0, 9)) {
        if (generation !== this.generation) return;
        try {
          const result = await prepare(file);
          if (generation !== this.generation) return;
          if ("image" in result) {
            if (this.value.images.length >= 4) throw new Error("最多添加 4 张图片");
            this.update({ images: [...this.value.images, result.image] });
          } else {
            this.addPath(result.file);
          }
        } catch (err) {
          if (generation === this.generation) this.update({ error: String(err) });
        }
      }
    });
    this.pending = job;
    void job.then(() => {
      if (job === this.pending) this.update({ reading: false });
    });
  }

  async ready(): Promise<DraftFiles | null> {
    if (this.waiting) return null;
    this.waiting = true;
    const generation = this.generation;
    let job;
    do {
      job = this.pending;
      await job;
      if (generation !== this.generation) return null;
    } while (job !== this.pending);
    this.waiting = false;
    return this.value.error ? null : this.value;
  }
}
