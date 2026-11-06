// The thread timeline's Preview line for an app the thread's sandbox serves.
// `preview` is one of `teamWork.previews`, as Studio recorded it when the
// thread's agent declared the port. Only a member who can run both the thread and
// its project gets the stable link, which the preview runtime serves on this host.

import { timelineIndex } from './timeline-placement.mjs';

const UUID = /^[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}$/i;

function port(preview) {
  return Number.isInteger(preview?.port) && preview.port >= 1024 && preview.port <= 65535 ? preview.port : null;
}

/** `{ label, active, href, wake }` for one recorded preview, or null for a record this version cannot read. */
export function previewLine(threadId, preview) {
  const number = port(preview);
  if (!number || typeof threadId !== 'string' || !UUID.test(threadId)) return null;
  const thread = threadId.toLowerCase();
  const name = typeof preview.name === 'string' && /^[a-z0-9-]{1,32}$/.test(preview.name) ? preview.name : 'app';
  const where = `${name} on port ${number}`;
  if (preview.active !== true) return { label: `Preview stopped: ${where}`, active: false, href: null, wake: null };
  return preview.canOpen === true
    ? {
      label: `Preview: ${where}`,
      active: true,
      href: `/sandbox-previews/open/${thread}/${number}`,
      wake: `/api/v1/threads/${thread}/previews/${number}/wake`,
    }
    : { label: `Preview: ${where}`, active: true, href: null, wake: null };
}

/** Where each preview goes in the timeline (see `timelineIndex`). */
export function previewPlacements(threadId, messages, previews) {
  if (!Array.isArray(previews)) return [];
  return previews
    .map(preview => ({ preview, line: previewLine(threadId, preview) }))
    .filter(placed => placed.line)
    .map(({ preview, line }) => ({ index: timelineIndex(messages, preview?.at), line, preview }));
}
