// The thread timeline's Preview line for an app the thread's sandbox serves.
// `preview` is one of `teamWork.previews`, as Studio recorded it when the
// thread's agent declared the port. Only a member who can run both the thread and
// its project gets the stable link, which the preview runtime serves on this host.

import { timelineIndex } from './timeline-placement.mjs';

const UUID = /^[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}$/i;

function port(preview) {
  return Number.isInteger(preview?.port) && preview.port >= 1024 && preview.port <= 65535 ? preview.port : null;
}

/** Whether a recorded preview opens for this viewer: a running app on a valid port they may open. */
export function previewOpens(preview) {
  return port(preview) !== null && preview.active === true && preview.canOpen === true;
}

/**
 * `{ label, active, href, wake }` for one recorded preview, or null for a record this version
 * cannot read. The label is for people: a port number tells them nothing. `named` adds the
 * app's name, only when the thread serves more than one app.
 */
export function previewLine(threadId, preview, named = false) {
  const number = port(preview);
  if (!number || typeof threadId !== 'string' || !UUID.test(threadId)) return null;
  const thread = threadId.toLowerCase();
  const name = typeof preview.name === 'string' && /^[a-z0-9-]{1,32}$/.test(preview.name) ? preview.name : 'app';
  const which = named ? ` · ${name}` : '';
  if (preview.active !== true) return { label: `App preview ended${which}`, active: false, href: null, wake: null };
  return previewOpens(preview)
    ? {
      label: `Live app preview${which}`,
      active: true,
      href: `/sandbox-previews/open/${thread}/${number}`,
      wake: `/api/v1/threads/${thread}/previews/${number}/wake`,
    }
    : { label: `Live app preview${which} · only people who can run this thread can open it`, active: true, href: null, wake: null };
}

/**
 * Where each preview goes in the timeline (see `timelineIndex`). A stopped preview of an app
 * that runs again (the same port, declared by a later start) is left out: it is the same app.
 */
export function previewPlacements(threadId, messages, previews) {
  if (!Array.isArray(previews)) return [];
  const running = new Set(previews.filter(preview => preview?.active === true).map(port));
  const shown = previews.filter(preview => preview?.active === true || !running.has(port(preview)));
  const named = new Set(shown.map(port).filter(Boolean)).size > 1;
  return shown
    .map(preview => ({ preview, line: previewLine(threadId, preview, named) }))
    .filter(placed => placed.line)
    .map(({ preview, line }) => ({ index: timelineIndex(messages, preview?.at), line, preview }));
}
