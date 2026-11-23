import { useRef, useState } from "react";
import { FileText, Video, X } from "lucide-react";
import { uploadAttachment, uploadMedia, type AttachmentTarget } from "../api";
import type { MessageAttachment } from "./MessageAttachments";
import { IMAGE_MIN_EDGE, IMAGE_TARGET_BYTES, MAX_FILES, MAX_MESSAGE_BYTES, budgetError, canSend, fitLongEdge, imagePlan, isImage, isMediaUpload, isVideo, limitCopy, mediaLimitError, readyFiles, typeLabel } from "../attachments.mjs";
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
  /** A media item of the thread rather than a message file: it shows on the timeline. */
  media?: boolean;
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

/** Pending files for one composer target (a thread) and `scope` (the conversation being
 * written in): each is prepared and uploaded as soon as it is attached. Another target or
 * scope shows its own (empty) set. `kept` are uploaded files the composer starts with: the
 * ones a draft kept (`readyFiles`). */
export function useComposerAttachments(target: AttachmentTarget | null, scope = "", kept: MessageAttachment[] = []) {
  const targetKey = target ? JSON.stringify([target, scope]) : "";
  const [state, setState] = useState<{ key: string; items: ComposerAttachment[] }>(() => ({
    key: targetKey,
    items: kept.map((file): ComposerAttachment => ({
      ...file, key: crypto.randomUUID(), status: "ready",
      preview: file.media && isImage(file.mediaType) ? `/api/v1/media/${encodeURIComponent(file.id)}/preview` : undefined,
    })),
  }));
  const items = state.key === targetKey ? state.items : [];
  const latest = useRef(state); latest.current = state;
  // Bytes each accepted file adds to the message, kept outside render so files prepared
  // at the same time are checked against each other's final, resized size.
  const budget = useRef({ key: targetKey, sizes: new Map<string, number>(state.items.filter(item => !item.media).map(item => [item.key, item.size])) });
  const committed = (key: string) => {
    if (budget.current.key !== key) budget.current = { key, sizes: new Map() };
    return budget.current.sizes;
  };
  // Late results for a composer that moved on are dropped.
  const update = (key: string, change: (items: ComposerAttachment[]) => ComposerAttachment[]) =>
    setState(current => current.key === key ? { key, items: change(current.items) } : current);
  const patch = (key: string, chip: string, value: Partial<ComposerAttachment>) =>
    update(key, list => list.map(item => item.key === chip ? { ...item, ...value } : item));
  /** Counts `size` bytes of `chip` against the message's budget, or says why they don't fit. */
  const admit = (key: string, chip: string, name: string, size: number) => {
    const sizes = committed(key);
    const over = budgetError(name, size, [...sizes.values()].reduce((total, bytes) => total + bytes, 0));
    if (!over) sizes.set(chip, size);
    return over;
  };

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
      if (isMediaUpload(original.type)) return attachMedia(key, chip, original);
      const prepared = await prepare(original).catch(() => original);
      if (typeof prepared === "string") return patch(key, chip, { status: "error", error: prepared });
      const over = admit(key, chip, prepared.name, prepared.size);
      if (over) return patch(key, chip, { status: "error", error: over, name: prepared.name, size: prepared.size });
      patch(key, chip, { name: prepared.name, size: prepared.size, mediaType: prepared.type });
      try {
        const uploaded = await uploadAttachment(target, prepared);
        const preview = isImage(uploaded.mediaType) ? await readDataUrl(prepared).catch(() => undefined) : undefined;
        patch(key, chip, { status: "ready", id: uploaded.id, name: uploaded.name, size: uploaded.size, mediaType: uploaded.mediaType, preview });
      } catch (error) {
        committed(key).delete(chip);
        patch(key, chip, { status: "error", error: userMessage(error, "The upload failed. Try again.") });
      }
    }));
  }

  /** An image or video goes up whole as a media item of the thread (no resizing, outside the 1 MB budget); the chip
   * shows the item's preview. */
  async function attachMedia(key: string, chip: string, file: File) {
    const over = mediaLimitError(file.name, file.type, file.size);
    if (over || !target) return patch(key, chip, { status: "error", error: over ?? limitCopy.tooMany });
    try {
      const item = await uploadMedia(target.threadId, file);
      patch(key, chip, {
        status: "ready", id: item.id, name: file.name, size: item.size, mediaType: item.mediaType, media: true,
        preview: isImage(item.mediaType) ? `/api/v1/media/${encodeURIComponent(item.id)}/preview` : undefined,
      });
    } catch (error) {
      patch(key, chip, { status: "error", error: userMessage(error, "The upload failed. Try again.") });
    }
  }

  /** The uploaded files, in attach order. */
  const uploaded: MessageAttachment[] = readyFiles(items);
  return {
    items,
    attach,
    remove: (chip: string) => { committed(targetKey).delete(chip); update(targetKey, list => list.filter(item => item.key !== chip)); },
    clear: () => { committed(targetKey).clear(); update(targetKey, () => []); },
    /** Puts a refused message's files back, admitted as an attached file is: past the file count
     * or the byte budget, a file comes back as a failed chip that says why. */
    restore: (files: MessageAttachment[]) => {
      const existing = latest.current.key === targetKey ? latest.current.items : [];
      const room = Math.max(0, MAX_FILES - existing.length);
      const restored = files.map(({ id, name, mediaType, size, media }, index): ComposerAttachment => {
        const key = crypto.randomUUID();
        const error = index >= room ? limitCopy.tooMany : media ? null : admit(targetKey, key, name, size);
        if (error) return { key, name, mediaType, size, status: "error", error };
        const preview = media && isImage(mediaType) ? `/api/v1/media/${encodeURIComponent(id)}/preview` : undefined;
        return { key, id, name, mediaType, size, status: "ready", ...(media ? { media: true, preview } : {}) };
      });
      update(targetKey, list => [...list, ...restored]);
    },
    uploaded,
    /** Ids of the uploaded files, in attach order. */
    ids: uploaded.map(file => file.id),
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
            <span className="composer-attachment-icon" aria-hidden="true">{isVideo(item.mediaType) ? <Video size={16} /> : <FileText size={16} />}</span>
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
