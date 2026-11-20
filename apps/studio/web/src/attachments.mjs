/** Message attachment policy, shared by the composers and their tests. The server
 * decides types from the bytes; the browser checks count and size, after images are
 * resized, so a screenshot fits. Every agent request is capped at 2 MiB, which is why a
 * message's files total 1 MB. */

export const MAX_FILES = 8;
export const MAX_MESSAGE_BYTES = 1 << 20;
/** Providers scale images to about this long edge, so the model loses nothing. */
export const IMAGE_LONG_EDGE = 1568;
/** A resized image aims for at most this, leaving room for more files; an image this small
 * and no larger than the long edge keeps its original bytes. */
export const IMAGE_TARGET_BYTES = 512 * 1024;
/** Resizing for size never goes below this long edge. */
export const IMAGE_MIN_EDGE = 512;

export const ATTACHMENT_ACCEPT = [
  "image/png", "image/jpeg", "image/gif", "image/webp", "application/pdf", "text/*", "application/json",
  ".md", ".markdown", ".csv", ".json", ".txt", ".log", ".yaml", ".yml", ".toml", ".xml", ".html", ".css",
  ".js", ".jsx", ".ts", ".tsx", ".mjs", ".py", ".rb", ".go", ".rs", ".java", ".kt", ".swift", ".c", ".h",
  ".cpp", ".sh", ".sql",
].join(",");

export function formatBytes(bytes) {
  if (bytes < 1024) return `${bytes} B`;
  if (bytes < 1024 * 1024) return `${Math.round(bytes / 1024)} KB`;
  return `${(bytes / (1024 * 1024)).toFixed(1)} MB`;
}

export function isImage(mediaType) {
  return /^image\/(png|jpeg|gif|webp)$/.test(mediaType);
}

export function typeLabel(mediaType) {
  if (isImage(mediaType)) return "Image";
  return { "application/pdf": "PDF", "text/markdown": "Markdown", "text/csv": "CSV", "application/json": "JSON" }[mediaType] ?? "Text";
}

/** How a picked image is prepared: kept as is, resized, or refused (GIFs can't be resized). */
export function imagePlan({ type, size, width, height }) {
  const longEdge = Math.max(width, height);
  if (type === "image/gif") return size <= MAX_MESSAGE_BYTES ? "keep" : "refuse";
  if (/^image\/(png|jpeg|webp)$/.test(type) && longEdge <= IMAGE_LONG_EDGE && size <= IMAGE_TARGET_BYTES) return "keep";
  return "resize";
}

/** The scaled size that fits the long edge, never enlarging. */
export function fitLongEdge(width, height) {
  const scale = Math.min(1, IMAGE_LONG_EDGE / Math.max(width, height));
  return { width: Math.max(1, Math.round(width * scale)), height: Math.max(1, Math.round(height * scale)) };
}

export const limitCopy = {
  tooMany: `Attach up to ${MAX_FILES} files per message.`,
  tooLarge: (name, size) => `${name} is ${formatBytes(size)}; the limit is 1 MB per message.`,
  gif: (name, size) => `${name} is ${formatBytes(size)}; GIFs can’t be resized, and the limit is 1 MB per message.`,
  stillLarge: (name, size) => `${name} is still ${formatBytes(size)} after resizing; the limit is 1 MB per message.`,
  overTotal: (name, size, others) => `${name} is ${formatBytes(size)}, and with the other files (${formatBytes(others)}) that’s over the 1 MB limit per message. Remove a file.`,
};

/** Why `size` more bytes can't join `others`' files, or null when they fit. */
export function budgetError(name, size, others) {
  if (size > MAX_MESSAGE_BYTES) return limitCopy.tooLarge(name, size);
  if (size + others > MAX_MESSAGE_BYTES) return limitCopy.overTotal(name, size, others);
  return null;
}

/** Sending waits for every upload and is blocked by any failed file. Text may be empty
 * once at least one file is ready. */
export function canSend(text, chips) {
  if (chips.some((chip) => chip.status !== "ready")) return false;
  return text.trim().length > 0 || chips.length > 0;
}

/** The finished uploads among a composer's chips, as the server's references to them: what a
 * message sends, and what a draft keeps. A chip still uploading or failed is not one. */
export function readyFiles(chips) {
  return chips.flatMap(({ status, id, name, mediaType, size }) => (status === "ready" && id ? [{ id, name, mediaType, size }] : []));
}

/** Files kept with a draft, read back from storage: the references, or none when what was
 * stored is not a list of at most MAX_FILES well-formed ones. */
export function keptFiles(value) {
  const valid = Array.isArray(value) && value.length <= MAX_FILES && value.every((file) => file
    && typeof file.id === "string" && typeof file.name === "string" && typeof file.mediaType === "string"
    && Number.isSafeInteger(file.size));
  return valid ? value.map(({ id, name, mediaType, size }) => ({ id, name, mediaType, size })) : [];
}
