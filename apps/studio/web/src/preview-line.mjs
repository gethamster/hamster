// The thread timeline's Preview line for an app the thread's sandbox serves.
// `preview` is one of `teamWork.previews`, as Studio recorded it when the
// thread's agent declared the port. The link is rebuilt from the thread and
// port, so a record can never point the member elsewhere.

const UUID = /^[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}$/i;

function port(preview) {
  return Number.isInteger(preview?.port) && preview.port >= 1024 && preview.port <= 65535 ? preview.port : null;
}

/** `{ label, href }` for one recorded preview, or null for a record this version cannot read. */
export function previewLine(threadId, preview) {
  const number = port(preview);
  if (!number || typeof threadId !== 'string' || !UUID.test(threadId)) return null;
  const name = typeof preview.name === 'string' && /^[a-z0-9-]{1,32}$/.test(preview.name) ? preview.name : 'app';
  const where = `${name} on port ${number}`;
  return preview.active === true
    ? { label: `Preview: ${where}`, href: `/api/v1/threads/${threadId.toLowerCase()}/previews/${number}/` }
    : { label: `Preview stopped: ${where}`, href: null };
}

/**
 * Where each preview goes in a time-ordered timeline: before the first message
 * newer than the preview, or after every message. Untimed previews go first.
 */
export function previewPlacements(threadId, messages, previews) {
  if (!Array.isArray(previews)) return [];
  return previews
    .map(preview => ({ preview, line: previewLine(threadId, preview), at: Date.parse(preview?.at) }))
    .filter(placed => placed.line)
    .map(({ preview, line, at }) => {
      if (Number.isNaN(at)) return { index: 0, line, preview };
      const later = messages.findIndex(message => Date.parse(message.at) > at);
      return { index: later === -1 ? messages.length : later, line, preview };
    });
}
