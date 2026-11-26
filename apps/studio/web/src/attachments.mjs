/** Message attachment policy, shared by the composers and their tests. The server
 * decides types from the bytes; the browser checks count and size, after images are
 * resized, so a screenshot fits. Every agent request is capped at 2 MiB, which is why a
 * message's files total 1 MB.
 *
 * In a thread, images and videos go up as media instead (decision 622a0587, 4.2): stored
 * whole, up to 10 MiB per image and 50 MiB per video, shown on the thread's timeline, and
 * the agent gets each one's preview. They count toward the file count, not the 1 MB. */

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
  "image/png", "image/jpeg", "image/gif", "image/webp", "video/mp4", "video/webm", "application/pdf", "text/*", "application/json",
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

/** The largest image and video a thread's media take (`media/kind.rs`). */
export const MEDIA_IMAGE_BYTES = 10 * 1024 * 1024;
export const MEDIA_VIDEO_BYTES = 50 * 1024 * 1024;

export function isVideo(mediaType) {
  return /^video\/(mp4|webm)$/.test(mediaType);
}

/** Whether a picked file goes up as media: an image or a video a thread's timeline can show. */
export function isMediaUpload(mediaType) {
  return isImage(mediaType) || isVideo(mediaType);
}

/** Why a picked image or video can't go up as media, or null when its size fits. */
export function mediaLimitError(name, mediaType, size) {
  if (isVideo(mediaType) && size > MEDIA_VIDEO_BYTES) return `${name} is ${formatBytes(size)}; a video can be at most 50 MB. Send a shorter or smaller video.`;
  if (isImage(mediaType) && size > MEDIA_IMAGE_BYTES) return `${name} is ${formatBytes(size)}; an image can be at most 10 MB. Send a smaller image.`;
  return null;
}

export function typeLabel(mediaType) {
  if (isImage(mediaType)) return "Image";
  if (isVideo(mediaType)) return "Video";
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
  return chips.flatMap(({ status, id, name, mediaType, size, media }) => (status === "ready" && id
    ? [{ id, name, mediaType, size, ...(media ? { media: true } : {}) }] : []));
}

/** Files kept with a draft, read back from storage: the references, or none when what was
 * stored is not a list of at most MAX_FILES well-formed ones. */
export function keptFiles(value) {
  const valid = Array.isArray(value) && value.length <= MAX_FILES && value.every((file) => file
    && typeof file.id === "string" && typeof file.name === "string" && typeof file.mediaType === "string"
    && Number.isSafeInteger(file.size) && (file.media === undefined || file.media === true));
  return valid ? value.map(({ id, name, mediaType, size, media }) => ({ id, name, mediaType, size, ...(media ? { media: true } : {}) })) : [];
}
