import { useRef, useState } from "react";
import { FileText, X } from "lucide-react";
import { uploadAttachment, type AttachmentTarget, type UploadedAttachment } from "../api";
import { IMAGE_MIN_EDGE, IMAGE_TARGET_BYTES, MAX_FILES, MAX_MESSAGE_BYTES, budgetError, canSend, fitLongEdge, imagePlan, isImage, limitCopy, typeLabel } from "../attachments.mjs";
import "./composer-attachments.css";
import { userMessage } from "../api-errors.mjs";

export type ComposerAttachment = {
  key: string;
  name: string;
  size: number;
  mediaType: string;
  status: "uploading" | "ready" | "error";
  id?: string;
  error?: string;
  /** A data URL of the uploaded image, for the chip. */
  preview?: string;
};

const readDataUrl = (file: Blob) => new Promise<string>((resolve, reject) => {
  const reader = new FileReader();
  reader.onload = () => resolve(String(reader.result));
  reader.onerror = () => reject(reader.error);
  reader.readAsDataURL(file);
});

const encode = (canvas: HTMLCanvasElement, type: string, quality: number) =>
  new Promise<Blob | null>(resolve => canvas.toBlob(resolve, type, quality));

/** Resizes a large image to the long edge the model uses and re-encodes it (WebP, else
 * JPEG) so a Retina screenshot or phone photo fits the per-message budget with room for
 * more: it steps quality, then size, down until the image is at most IMAGE_TARGET_BYTES.
 * Small images keep their bytes; GIFs are never re-encoded. An image the browser can't
 * decode goes up as is and the server decides. */
async function prepare(file: File): Promise<File | string> {
  if (!file.type.startsWith("image/")) return file;
  let bitmap: ImageBitmap;
  try { bitmap = await createImageBitmap(file, { imageOrientation: "from-image" }); }
  catch { return file; }
  const plan = imagePlan({ type: file.type, size: file.size, width: bitmap.width, height: bitmap.height });
  if (plan !== "resize") {
    bitmap.close();
    return plan === "keep" ? file : limitCopy.gif(file.name, file.size);
  }
  const canvas = document.createElement("canvas");
  const context = canvas.getContext("2d");
  if (!context) { bitmap.close(); return file; }
  let best: Blob | null = null;
  let { width, height } = fitLongEdge(bitmap.width, bitmap.height);
  search: while (true) {
    canvas.width = width; canvas.height = height;
    for (const quality of [0.85, 0.7]) {
      context.clearRect(0, 0, width, height);
      context.drawImage(bitmap, 0, 0, width, height);
      let blob = await encode(canvas, "image/webp", quality);
      if (blob?.type !== "image/webp") {
        // No WebP encoder (older Safari): JPEG has no alpha, so paint white first.
        context.fillStyle = "#fff"; context.fillRect(0, 0, width, height);
        context.drawImage(bitmap, 0, 0, width, height);
        blob = await encode(canvas, "image/jpeg", quality);
      }
      if (blob && (!best || blob.size < best.size)) best = blob;
      if (best && best.size <= IMAGE_TARGET_BYTES) break search;
    }
    if (Math.max(width, height) * 0.75 < IMAGE_MIN_EDGE) break;
    width = Math.round(width * 0.75); height = Math.round(height * 0.75);
  }
  bitmap.close();
  if (!best) return file;
  if (best.size > MAX_MESSAGE_BYTES) return limitCopy.stillLarge(file.name, best.size);
  const extension = best.type === "image/webp" ? "webp" : "jpg";
  return new File([best], `${file.name.replace(/\.[^.]+$/, "") || "image"}.${extension}`, { type: best.type });
}

/** Pending files for one composer target (a thread, or the organization on the new-thread
 * page) and `scope` (the conversation being written in): each is prepared and uploaded as
 * soon as it is attached. Another target or scope shows its own (empty) set. */
export function useComposerAttachments(target: AttachmentTarget | null, scope = "") {
  const targetKey = target ? JSON.stringify([target, scope]) : "";
  const [state, setState] = useState<{ key: string; items: ComposerAttachment[] }>({ key: targetKey, items: [] });
  const items = state.key === targetKey ? state.items : [];
  const latest = useRef(state); latest.current = state;
  // Bytes each accepted file adds to the message, kept outside render so files prepared
  // at the same time are checked against each other's final, resized size.
  const budget = useRef({ key: targetKey, sizes: new Map<string, number>() });
  const committed = (key: string) => {
    if (budget.current.key !== key) budget.current = { key, sizes: new Map() };
    return budget.current.sizes;
  };
  // Late results for a composer that moved on are dropped.
  const update = (key: string, change: (items: ComposerAttachment[]) => ComposerAttachment[]) =>
    setState(current => current.key === key ? { key, items: change(current.items) } : current);
  const patch = (key: string, chip: string, value: Partial<ComposerAttachment>) =>
    update(key, list => list.map(item => item.key === chip ? { ...item, ...value } : item));

  async function attach(files: File[]) {
    if (!target || !files.length) return;
    const key = targetKey;
    const existing = latest.current.key === key ? latest.current.items : [];
    const room = Math.max(0, MAX_FILES - existing.length);
    const added = files.map((file, index) => ({
      key: crypto.randomUUID(), name: file.name, size: file.size, mediaType: file.type,
      status: index < room ? "uploading" as const : "error" as const,
      error: index < room ? undefined : limitCopy.tooMany,
    }));
    setState(current => ({ key, items: [...(current.key === key ? current.items : []), ...added] }));
    await Promise.all(files.slice(0, room).map(async (original, index) => {
      const chip = added[index].key;
      const prepared = await prepare(original).catch(() => original);
      if (typeof prepared === "string") return patch(key, chip, { status: "error", error: prepared });
      const sizes = committed(key);
      const others = [...sizes.values()].reduce((total, size) => total + size, 0);
      const over = budgetError(prepared.name, prepared.size, others);
      if (over) return patch(key, chip, { status: "error", error: over, name: prepared.name, size: prepared.size });
      sizes.set(chip, prepared.size);
      patch(key, chip, { name: prepared.name, size: prepared.size, mediaType: prepared.type });
      try {
        const uploaded = await uploadAttachment(target, prepared);
        const preview = isImage(uploaded.mediaType) ? await readDataUrl(prepared).catch(() => undefined) : undefined;
        patch(key, chip, { status: "ready", id: uploaded.id, name: uploaded.name, size: uploaded.size, mediaType: uploaded.mediaType, preview });
      } catch (error) {
        sizes.delete(chip);
        patch(key, chip, { status: "error", error: userMessage(error, "The upload failed. Try again.") });
      }
    }));
  }

  return {
    items,
    attach,
    remove: (chip: string) => { committed(targetKey).delete(chip); update(targetKey, list => list.filter(item => item.key !== chip)); },
    clear: () => { committed(targetKey).clear(); update(targetKey, () => []); },
    /** Puts uploaded files back as ready chips, counted against the message's budget. */
    restore: (files: UploadedAttachment[]) => {
      const sizes = committed(targetKey);
      const restored = files.map(({ id, name, mediaType, size }) => ({ key: crypto.randomUUID(), id, name, mediaType, size, status: "ready" as const }));
      for (const item of restored) sizes.set(item.key, item.size);
      update(targetKey, list => [...list, ...restored]);
    },
    /** The uploaded files, in attach order. */
    uploaded: items.flatMap(({ status, id, name, mediaType, size }) => status === "ready" && id ? [{ id, name, mediaType, size }] : []),
    /** Ids of the uploaded files, in attach order. */
    ids: items.flatMap(item => item.status === "ready" && item.id ? [item.id] : []),
    canSend: (text: string) => canSend(text, items),
    busy: items.some(item => item.status !== "ready"),
  };
}

/** The pending files above the composer: thumbnails for images, chips for other files.
 * A failed file's chip says so in a word; the full reason, and what to do, is listed below. */
export function ComposerAttachments({ items, onRemove }: { items: ComposerAttachment[]; onRemove: (key: string) => void }) {
  if (!items.length) return null;
  const failed = items.filter(item => item.status === "error");
  return <div className="composer-attachments">
    <ul role="list" className="composer-attachment-list" aria-label="Attached files">
      {items.map(item => {
        const image = item.status === "ready" && item.preview;
        const status = item.status === "uploading" ? "Uploading…" : item.status === "error" ? "Can’t attach" : typeLabel(item.mediaType);
        return <li key={item.key} className={`composer-attachment${image ? " composer-attachment-image" : ""}`}
          data-status={item.status} aria-busy={item.status === "uploading" || undefined}
          title={item.name}>
          {image ? <img src={item.preview} alt={item.name} /> : <>
            <span className="composer-attachment-icon" aria-hidden="true"><FileText size={16} /></span>
            <span className="composer-attachment-text">
              <span className="composer-attachment-name">{item.name}</span>
              <span className="composer-attachment-status">{status}</span>
            </span>
          </>}
          {item.status !== "uploading" && <button type="button" className="composer-attachment-remove"
            aria-label={`Remove ${item.name}`} onClick={() => onRemove(item.key)}><X size={12} aria-hidden="true" /></button>}
        </li>;
      })}
    </ul>
    {failed.length > 0 && <ul className="composer-attachment-errors" role="alert">
      {failed.map(item => <li key={item.key}>{item.error}</li>)}
    </ul>}
  </div>;
}
