// End-to-end browser verification for Thread Visual Overview v2 against the built `dist/` bundle.
// Covers Active + Heavy settled scenarios, Light & Dark themes, 1440px desktop & 390px narrow,
// cohesive "Where we're at" with latest visual aids, Before/Split/After comparator, ImageLightbox,
// inline expandable milestone artifacts, inline human Discussion comments, and milestone jump to Full timeline.
import assert from 'node:assert/strict';
import { createServer } from 'node:http';
import { mkdir, readFile } from 'node:fs/promises';
import { extname, join, resolve } from 'node:path';
import { fileURLToPath } from 'node:url';
import { chromium } from 'playwright';

const ROOT = fileURLToPath(new URL('..', import.meta.url));
const DIST = join(ROOT, 'dist');
const EVIDENCE_DIR = (() => {
  const flag = process.argv.find(arg => arg.startsWith('--evidence-dir='))?.slice('--evidence-dir='.length);
  return flag ? resolve(flag) : null;
})();

const MIME = {
  '.html': 'text/html; charset=utf-8',
  '.js': 'text/javascript; charset=utf-8',
  '.css': 'text/css; charset=utf-8',
  '.svg': 'image/svg+xml',
  '.png': 'image/png',
  '.woff2': 'font/woff2',
  '.json': 'application/json; charset=utf-8',
};

const uuid = n => `00000000-0000-4000-8000-${String(n).padStart(12, '0')}`;
const t = minutes => new Date(Date.parse('2026-12-15T10:00:00Z') + minutes * 60_000).toISOString();

const THREAD_ID = 'visual-overview-thread';
const PROTO_ID = uuid(1);
const BEFORE_DESKTOP_LIGHT_ID = uuid(2);
const AFTER_DESKTOP_LIGHT_ID = uuid(3);
const EVIDENCE_ID = uuid(4);
const REVIEW_SHOT_ID = uuid(5);
const BEFORE_DESKTOP_DARK_ID = uuid(6);
const AFTER_DESKTOP_DARK_ID = uuid(7);
const BEFORE_MOBILE_LIGHT_ID = uuid(8);
const AFTER_MOBILE_LIGHT_ID = uuid(9);
const BEFORE_MOBILE_DARK_ID = uuid(10);
const AFTER_MOBILE_DARK_ID = uuid(11);
const BEFORE_WIDE_ID = uuid(12);
const AFTER_WIDE_ID = uuid(13);
const BEFORE_MISMATCH_PORTRAIT_ID = uuid(14);
const AFTER_MISMATCH_WIDE_ID = uuid(15);
const VIDEO_ID = uuid(16);
const BROKEN_VIDEO_ID = uuid(17);

const svgImage = (title, accent, rows, { dark = false, width = 1440, height = 900 } = {}) => {
  const bg = dark ? '#09090b' : '#fafafa';
  const card = dark ? '#18181b' : '#ffffff';
  const stroke = dark ? '#27272a' : '#e4e4e7';
  const ink = dark ? '#f4f4f5' : '#18181b';
  const muted = dark ? '#a1a1aa' : '#71717a';
  const pad = width < 500 ? 18 : 40;
  const innerW = width - pad * 2;
  const innerH = height - pad * 2;
  const rowGap = width < 500 ? 64 : 88;
  const rowH = width < 500 ? 32 : 40;
  const badgeW = width < 500 ? 150 : 260;
  const badgeH = width < 500 ? 30 : 42;
  const fontSize = width < 500 ? 15 : 22;
  return Buffer.from(`
<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 ${width} ${height}" width="${width}" height="${height}">
  <rect width="${width}" height="${height}" fill="${bg}"/>
  <rect x="${pad}" y="${pad}" width="${innerW}" height="${innerH}" rx="20" fill="${card}" stroke="${stroke}" stroke-width="3"/>
  <rect x="${pad + 28}" y="${pad + 34}" width="${Math.round(innerW * 0.36)}" height="${width < 500 ? 18 : 26}" rx="6" fill="${ink}" opacity="0.88"/>
  <rect x="${width - pad - badgeW - 24}" y="${pad + 24}" width="${badgeW}" height="${badgeH}" rx="${Math.round(badgeH / 2)}" fill="${accent}" opacity="0.18"/>
  <text x="${width - pad - badgeW - 6}" y="${pad + 24 + Math.round(badgeH * 0.66)}" font-family="system-ui, sans-serif" font-size="${fontSize}" font-weight="600" fill="${accent}">${title}</text>
  <line x1="${pad}" y1="${pad + 86}" x2="${width - pad}" y2="${pad + 86}" stroke="${stroke}" stroke-width="2"/>
  ${rows.map((pct, i) => `<rect x="${pad + 28}" y="${pad + 120 + i * rowGap}" width="${Math.round((innerW - 56) * pct)}" height="${rowH}" rx="10" fill="${i === 0 ? accent : muted}" opacity="${i === 0 ? '0.32' : '0.2'}"/>`).join('')}
</svg>
`);
};

const PROTO_HTML = Buffer.from(`<!doctype html>
<html lang="en"><head><meta charset="utf-8"><style>
body{margin:0;padding:18px;font-family:system-ui,-apple-system,sans-serif;background:#fafafa;color:#18181b}
.card{border:1px solid #e4e4e7;border-radius:10px;padding:14px;background:#fff}
.kicker{font-size:11px;font-weight:600;letter-spacing:.06em;text-transform:uppercase;color:#71717a}
h3{margin:6px 0 4px;font-size:15px}
p{margin:0 0 12px;font-size:13px;color:#52525b}
.spacer{height:520px;border-radius:8px;background:#f4f4f5;display:flex;align-items:center;justify-content:center;font-size:12px;color:#71717a}
</style></head><body>
<div class="card">
  <div class="kicker">Proposed UX Prototype</div>
  <h3>Visual-first Thread Overview</h3>
  <p>Inline context, status with latest visual proof, borderless Remaining/Done, and inline human Discussion.</p>
  <div class="spacer">Extended prototype body (&gt; FOLDED_HEIGHT)</div>
</div>
<script>window.parent.postMessage({ hamsterMediaHeight: 680 }, '*');</script>
</body></html>`);

const MEDIA_PAYLOADS = new Map([
  [PROTO_ID, { contentType: 'text/html; charset=utf-8', body: PROTO_HTML }],
  [BEFORE_DESKTOP_LIGHT_ID, { contentType: 'image/svg+xml', body: svgImage('Before · Desktop Light', '#71717a', [0.82, 0.68, 0.9, 0.56, 0.74, 0.62], { dark: false, width: 1440, height: 900 }) }],
  [AFTER_DESKTOP_LIGHT_ID, { contentType: 'image/svg+xml', body: svgImage('After · Desktop Light', '#10b981', [0.94, 0.48, 0.48, 0.84, 0.66], { dark: false, width: 1440, height: 900 }) }],
  [BEFORE_DESKTOP_DARK_ID, { contentType: 'image/svg+xml', body: svgImage('Before · Desktop Dark', '#a1a1aa', [0.82, 0.68, 0.9, 0.56, 0.74, 0.62], { dark: true, width: 1440, height: 900 }) }],
  [AFTER_DESKTOP_DARK_ID, { contentType: 'image/svg+xml', body: svgImage('After · Desktop Dark', '#34d399', [0.94, 0.48, 0.48, 0.84, 0.66], { dark: true, width: 1440, height: 900 }) }],
  [BEFORE_MOBILE_LIGHT_ID, { contentType: 'image/svg+xml', body: svgImage('Before · Mobile', '#71717a', [0.88, 0.7, 0.92, 0.64, 0.8, 0.72, 0.6, 0.84], { dark: false, width: 390, height: 844 }) }],
  [AFTER_MOBILE_LIGHT_ID, { contentType: 'image/svg+xml', body: svgImage('After · Mobile', '#10b981', [0.94, 0.78, 0.78, 0.86, 0.68, 0.9, 0.72, 0.64], { dark: false, width: 390, height: 844 }) }],
  [BEFORE_MOBILE_DARK_ID, { contentType: 'image/svg+xml', body: svgImage('Before · Mobile Dark', '#a1a1aa', [0.88, 0.7, 0.92, 0.64, 0.8, 0.72, 0.6, 0.84], { dark: true, width: 390, height: 844 }) }],
  [AFTER_MOBILE_DARK_ID, { contentType: 'image/svg+xml', body: svgImage('After · Mobile Dark', '#34d399', [0.94, 0.78, 0.78, 0.86, 0.68, 0.9, 0.72, 0.64], { dark: true, width: 390, height: 844 }) }],
  [EVIDENCE_ID, { contentType: 'text/html; charset=utf-8', body: Buffer.from('<html><body>evidence.html</body></html>') }],
  [REVIEW_SHOT_ID, { contentType: 'image/svg+xml', body: svgImage('Dark Theme Check', '#3b82f6', [0.58, 0.84, 0.68, 0.52], { dark: true, width: 1440, height: 900 }) }],
  [BEFORE_WIDE_ID, { contentType: 'image/svg+xml', body: svgImage('Before · Wide Strip', '#71717a', [0.85, 0.65, 0.72], { dark: false, width: 1400, height: 460 }) }],
  [AFTER_WIDE_ID, { contentType: 'image/svg+xml', body: svgImage('After · Wide Strip', '#10b981', [0.92, 0.8, 0.6], { dark: false, width: 1400, height: 460 }) }],
  [BEFORE_MISMATCH_PORTRAIT_ID, { contentType: 'image/svg+xml', body: svgImage('Before · Portrait', '#71717a', [0.85, 0.62, 0.78, 0.54, 0.7, 0.64], { dark: false, width: 390, height: 844 }) }],
  [AFTER_MISMATCH_WIDE_ID, { contentType: 'image/svg+xml', body: svgImage('After · Wide Banner', '#10b981', [0.9, 0.74, 0.62], { dark: false, width: 1400, height: 460 }) }],
]);

// Three seconds: blank white for 0.6 s, then blue, as a recording that starts before its page has loaded.
const LATE_START_WEBM = Buffer.from('GkXfo59ChoEBQveBAULygQRC84EIQoKEd2VibUKHgQJChYECGFOAZwEAAAAAAAN7EU2bdLpNu4tTq4QVSalmU6yBoU27i1OrhBZUrmtTrIHYTbuMU6uEElTDZ1OsggElTbuMU6uEHFO7a1OsggNT7AEAAAAAAABZAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAVSalmsirXsYMPQkBNgI1MYXZmNjIuMTIuMTAyV0GNTGF2ZjYyLjEyLjEwMkSJiECncAAAAAAAFlSua8iuAQAAAAAAAD/XgQFzxYhYyjKaFJOT/5yBACK1nIN1bmSIgQCGhVZfVlA4g4EBI+ODhAvrwgDgkLCBQLqBKJqBAlWwhFW5gQESVMNn/HNzoGPAgGfImkWjh0VOQ09ERVJEh41MYXZmNjIuMTIuMTAyc3PWY8CLY8WIWMoymhSTk/9nyKFFo4dFTkNPREVSRIeUTGF2YzYyLjI4LjEwMiBsaWJ2cHhnyKFFo4hEVVJBVElPTkSHkzAwOjAwOjAzLjAwMDAwMDAwMAAfQ7Z1QafngQCjqIEAAICwAgCdASpAACgAAEcIhYWIhYSIAgIABo5PzMeb8VgA/v+j3gCjloEAyADRAQABEBAAGAAYWC/0AAiMAACjloEBkADRAQABEBAAGAAYWC/0AAiMAACjwYECWIBQAwCdASpAACgAAEcIhYWIhYSIAgICdaoD+AIHCNVnmY830gD+/00S//xYV/FhX8WFf/FhX/z8zu3F/OYAo5aBAyAA0QEAARAQABgAGFgv9AAIjAAAo5aBA+gA0QEAARAQABgAGFgv9AAIjAAAo5aBBLAA0QEAARAQABgAGFgv9AAIjAAAo5aBBXgA0QEAARAQABgAGFgv9AAIjAAAo5aBBkAA0QEAARAQABgAGFgv9AAIjAAAo5aBBwgA0QEAARAQABgAGFgv9AAIjAAAo5WBB9AAsQEAARAQFGAAYWC/0AAiMACjloEImADRAQABEBAAGAAYWC/0AAiMAACjloEJYADRAQABEBAAGAAYWC/0AAiMAACjloEKKADRAQABEBAAGAAYWC/0AAiMAACjloEK8ADRAQABEBAAGAAYWC/0AAiMAAAcU7tro7uPs4EAt4r3gQHxggGm8IEDu5CzggJYt4r3gQHxggGm8IFd', 'base64');
MEDIA_PAYLOADS.set(VIDEO_ID, { contentType: 'video/webm', body: LATE_START_WEBM });
MEDIA_PAYLOADS.set(BROKEN_VIDEO_ID, { contentType: 'video/mp4', body: Buffer.from('not a video') });

function makeActiveThread() {
  const opening = '## Goal\n\nShow **progress** in the Overview.\n\n- Keep `status` visible\n- Link to [details](https://example.org)\n\n<iframe></iframe> [unsafe](javascript:alert(1))';
  return {
    id: THREAD_ID,
    orgId: 'org-1',
    projectId: 'proj-sys',
    project: 'System',
    version: 1,
    runId: null,
    title: 'Visual-first thread overview in Studio',
    summary: '',
    brief: opening,
    phase: 'building',
    revision: 0,
    stage: 'Review',
    state: 'Needs you',
    pinned: false,
    viewerId: 'u-max',
    origin: { conversationId: 'chief-origin', at: t(0), by: 'Max Tuzzolino' },
    members: [
      { id: 'u-max', name: 'Max Tuzzolino', role: 'owner' },
      { id: 'u-jordan', name: 'Jordan Lee', role: 'member' },
    ],
    permissions: { comment: true, execute: true },
    messages: [
      { id: 'msg-open', authorId: 'u-max', author: 'Max Tuzzolino', text: opening, at: t(1) },
      { id: 'msg-jordan', authorId: 'u-jordan', author: 'Jordan Lee', text: 'Keeping the composer pinned at the bottom makes steering work seamless.', at: t(12) },
    ],
    conversation: [
      {
        entryId: 'e-proto',
        kind: 'comment',
        at: t(5),
        by: { memberId: 'u-max', name: 'Max Tuzzolino' },
        body: `Sharing the interactive v2 layout prototype for review. [media:${PROTO_ID}]`,
        data: { milestone: 'proposed_ux', mediaIds: [PROTO_ID] },
      },
      {
        entryId: 'e-sandbox',
        kind: 'comment',
        at: t(15),
        by: { memberId: 'u-jordan', name: 'Jordan Lee' },
        body: 'Synced branch checkpoint #1 and ran typecheck.',
        data: { agent: 'delivery-sandbox' },
      },
      {
        entryId: 'e-review',
        kind: 'comment',
        at: t(25),
        by: { memberId: 'u-max', name: 'Max Tuzzolino' },
        about: { kind: 'change', id: 'chg-3', title: 'Wire inline visual overview & lightbox' },
        body: `Much nicer — verified dark theme contrast and narrow layout. [media:${REVIEW_SHOT_ID}]`,
        data: { mediaIds: [REVIEW_SHOT_ID] },
      },
    ],
    media: [
      { id: PROTO_ID, kind: 'html', mediaType: 'text/html', caption: 'Interactive prototype: Thread Visual Overview v2', by: 'Max Tuzzolino', byId: 'u-max', at: t(5) },
      { id: BEFORE_DESKTOP_LIGHT_ID, kind: 'image', mediaType: 'image/svg+xml', side: 'before', pair: 'desktop-light', caption: 'Thread Overview desktop light', by: 'Jordan Lee', byId: 'u-jordan', at: t(20), width: 1440, height: 900 },
      { id: AFTER_DESKTOP_LIGHT_ID, kind: 'image', mediaType: 'image/svg+xml', side: 'after', pair: 'desktop-light', caption: 'Thread Overview desktop light', by: 'Jordan Lee', byId: 'u-jordan', at: t(20.1), width: 1440, height: 900 },
      { id: BEFORE_DESKTOP_DARK_ID, kind: 'image', mediaType: 'image/svg+xml', side: 'before', pair: 'desktop-dark', caption: 'Thread Overview desktop dark', by: 'Jordan Lee', byId: 'u-jordan', at: t(20.2), width: 1440, height: 900 },
      { id: AFTER_DESKTOP_DARK_ID, kind: 'image', mediaType: 'image/svg+xml', side: 'after', pair: 'desktop-dark', caption: 'Thread Overview desktop dark', by: 'Jordan Lee', byId: 'u-jordan', at: t(20.3), width: 1440, height: 900 },
      { id: BEFORE_MOBILE_LIGHT_ID, kind: 'image', mediaType: 'image/svg+xml', side: 'before', pair: 'mobile-light', caption: 'Thread Overview mobile light', by: 'Jordan Lee', byId: 'u-jordan', at: t(20.4), width: 390, height: 844 },
      { id: AFTER_MOBILE_LIGHT_ID, kind: 'image', mediaType: 'image/svg+xml', side: 'after', pair: 'mobile-light', caption: 'Thread Overview mobile light', by: 'Jordan Lee', byId: 'u-jordan', at: t(20.5), width: 390, height: 844 },
      { id: BEFORE_MOBILE_DARK_ID, kind: 'image', mediaType: 'image/svg+xml', side: 'before', pair: 'mobile-dark', caption: 'Thread Overview mobile dark', by: 'Jordan Lee', byId: 'u-jordan', at: t(20.6), width: 390, height: 844 },
      { id: AFTER_MOBILE_DARK_ID, kind: 'image', mediaType: 'image/svg+xml', side: 'after', pair: 'mobile-dark', caption: 'Thread Overview mobile dark', by: 'Jordan Lee', byId: 'u-jordan', at: t(20.7), width: 390, height: 844 },
      { id: EVIDENCE_ID, kind: 'html', mediaType: 'text/html', caption: 'evidence.html — verification report', by: 'Jordan Lee', byId: 'u-jordan', at: t(22) },
      { id: REVIEW_SHOT_ID, kind: 'image', mediaType: 'image/svg+xml', caption: 'Dark theme contrast check', by: 'Max Tuzzolino', byId: 'u-max', at: t(25), width: 1440, height: 900 },
    ],
    holds: [{ hold_id: 'hold-1', state: 'in_force', holds: 'the release', expires_at: null, holder: { name: 'Max Tuzzolino' } }],
    teamWork: {
      state: 'completed',
      progress: 'Ready for review',
      updatedAt: t(25),
      attention: { stage: 'Review', state: 'Needs you', waitingFor: null },
      activity: { kind: 'none', reason: 'completed', execution: null, observedAt: t(25) },
      sourceChanges: [
        { id: 'chg-1', repository: 'gethamster/oss-system', state: 'merged', title: 'Add inline Context & Where we are at', raisedBy: 'Jordan Lee', approvedBy: 'Max Tuzzolino', raisedAt: t(6), approvedAt: t(10) },
        { id: 'chg-2', repository: 'gethamster/oss-system', state: 'merged', title: 'Move raw feed behind Full timeline tab', raisedBy: 'Jordan Lee', approvedBy: 'Max Tuzzolino', raisedAt: t(11), approvedAt: t(14) },
        { id: 'chg-4', repository: 'gethamster/oss-system', state: 'pending', title: 'Polish milestone change links', raisedBy: 'Jordan Lee', raisedAt: t(3), updatedAt: t(3) },
        { id: 'chg-3', repository: 'gethamster/oss-system', state: 'pending', sourceBranch: 'chowed/visual-overview-gallery', headSha: '9f8e7d6c5b4a', title: 'Wire inline visual overview & lightbox', raisedBy: 'Jordan Lee', raisedAt: t(19), updatedAt: t(25) },
      ],
      questions: [
        { id: 'q-1', question: 'Auto-pin latest Before/After pair on UI changes?', respondentId: 'u-max', answer: null, answeredBy: null, answeredAt: null },
      ],
      deliveries: [],
      recovery: null,
      workspace: null,
      scopeBinding: null,
      startImages: [],
      previews: [],
      screenshots: [],
    },
    records: { artifacts: [], prototypes: [], releases: [], approvals: [] },
    discussions: [],
    knowledgeProposals: [],
    acceptedKnowledge: [],
    conversationId: null,
    closure: { canClose: true },
  };
}

function makeHeavySettledThread() {
  const base = makeActiveThread();
  const changes = Array.from({ length: 7 }, (_, i) => ({
    id: `chg-heavy-${i + 1}`,
    repository: 'gethamster/oss-system',
    state: 'merged',
    title: `Milestone delivery change #${i + 1}`,
    raisedBy: 'Jordan Lee',
    approvedBy: 'Max Tuzzolino',
    raisedAt: t(5 + i * 10),
    approvedAt: t(8 + i * 10),
  }));
  const extraComments = Array.from({ length: 8 }, (_, i) => ({
    entryId: `e-human-${i + 1}`,
    kind: 'comment',
    at: t(10 + i * 4),
    by: { memberId: i % 2 === 0 ? 'u-max' : 'u-jordan', name: i % 2 === 0 ? 'Max Tuzzolino' : 'Jordan Lee' },
    body: `Teammate discussion note #${i + 1} on settled layout.`,
  }));
  return {
    ...base,
    holds: [],
    version: 10,
    title: 'Multi-change virtualized thread timeline & media strip',
    executionBrief: 'Eliminate scroll jank on long-running threads by keeping Overview compact and promoting only the latest verified visuals.',
    stage: 'Done',
    state: 'Done',
    messages: [
      { id: 'msg-heavy-open', authorId: 'u-max', author: 'Max Tuzzolino', text: 'Eliminate scroll jank on long-running threads by keeping Overview compact and promoting only the latest verified visuals.', at: t(1) },
    ],
    conversation: extraComments,
    media: [
      { id: BEFORE_DESKTOP_LIGHT_ID, kind: 'image', mediaType: 'image/svg+xml', side: 'before', pair: 'pair-heavy', caption: 'Heavy thread layout', by: 'Jordan Lee', byId: 'u-jordan', at: t(60), width: 1440, height: 900 },
      { id: AFTER_DESKTOP_LIGHT_ID, kind: 'image', mediaType: 'image/svg+xml', side: 'after', pair: 'pair-heavy', caption: 'Heavy thread layout', by: 'Jordan Lee', byId: 'u-jordan', at: t(61), width: 1440, height: 900 },
      { id: EVIDENCE_ID, kind: 'html', mediaType: 'text/html', caption: 'evidence.html — heavy verification', by: 'Jordan Lee', byId: 'u-jordan', at: t(62) },
    ],
    teamWork: {
      ...base.teamWork,
      attention: { stage: 'Done', state: 'Done', waitingFor: null },
      sourceChanges: changes,
      questions: [],
    },
  };
}

function makeBeforeAfterModesThread() {
  const base = makeActiveThread();
  return {
    ...base,
    version: 20,
    title: 'Before/After comparison modes — wide, standard, and mismatched pairs',
    executionBrief: 'Verify opaque Split overlay, aspect-ratio Split gating, and smart Stacked defaults for wide horizontal pairs.',
    media: [
      // 1. Standard matching 16:10 landscape pair
      { id: BEFORE_DESKTOP_LIGHT_ID, kind: 'image', mediaType: 'image/svg+xml', side: 'before', pair: 'pair-a-standard', caption: 'Standard 16:10 desktop layout', by: 'Jordan Lee', byId: 'u-jordan', at: t(70), width: 1440, height: 900 },
      { id: AFTER_DESKTOP_LIGHT_ID, kind: 'image', mediaType: 'image/svg+xml', side: 'after', pair: 'pair-a-standard', caption: 'Standard 16:10 desktop layout', by: 'Jordan Lee', byId: 'u-jordan', at: t(70.5), width: 1440, height: 900 },
      // 2. Wide horizontal pair (>= 2:1) — omits metadata dimensions to also verify onLoad naturalWidth/naturalHeight fallback
      { id: BEFORE_WIDE_ID, kind: 'image', mediaType: 'image/svg+xml', side: 'before', pair: 'pair-b-wide', caption: 'Wide horizontal Slack banner', by: 'Jordan Lee', byId: 'u-jordan', at: t(70.2) },
      { id: AFTER_WIDE_ID, kind: 'image', mediaType: 'image/svg+xml', side: 'after', pair: 'pair-b-wide', caption: 'Wide horizontal Slack banner', by: 'Jordan Lee', byId: 'u-jordan', at: t(70.3) },
      // 3. Mismatched pair (portrait Before + wide landscape After)
      { id: BEFORE_MISMATCH_PORTRAIT_ID, kind: 'image', mediaType: 'image/svg+xml', side: 'before', pair: 'pair-c-mismatched', caption: 'Mismatched portrait before + wide banner after', by: 'Jordan Lee', byId: 'u-jordan', at: t(70.1), width: 390, height: 844 },
      { id: AFTER_MISMATCH_WIDE_ID, kind: 'image', mediaType: 'image/svg+xml', side: 'after', pair: 'pair-c-mismatched', caption: 'Mismatched portrait before + wide banner after', by: 'Jordan Lee', byId: 'u-jordan', at: t(70.15), width: 1400, height: 460 },
    ],
  };
}

function makeVideoThread() {
  const base = makeActiveThread();
  const by = { by: 'Jordan Lee', byId: 'u-jordan', at: t(80) };
  return {
    ...base,
    version: 22,
    conversation: [{
      entryId: 'e-videos', kind: 'comment', at: t(80), by: { memberId: 'u-jordan', name: 'Jordan Lee' },
      body: 'Recordings from the last run.', data: { mediaIds: [VIDEO_ID, REVIEW_SHOT_ID, BROKEN_VIDEO_ID] },
    }],
    media: [
      { id: VIDEO_ID, kind: 'video', mediaType: 'video/webm', caption: 'Late start', ...by },
      { id: REVIEW_SHOT_ID, kind: 'image', mediaType: 'image/svg+xml', caption: 'Still', ...by, width: 1440, height: 900 },
      { id: BROKEN_VIDEO_ID, kind: 'video', mediaType: 'video/mp4', caption: 'Unplayable', ...by },
    ],
  };
}

const PICTURE_PAGES = [
  ['Before, live: a finished thread reads Closed on the Slack card', '#71717a'],
  ['After, live: the Slack card reads Finished', '#10b981'],
  ['Before, live: the web thread page reads Closed', '#71717a'],
  ['After, live: the web thread page reads Finished', '#10b981'],
  ['After, live: Slack asks for the reason and the replacing thread', '#10b981'],
  ['After, live: the Slack side panel after closing', '#10b981'],
].map(([caption, accent], index) => {
  const id = uuid(30 + index);
  const picture = svgImage(caption.slice(0, 13), accent, [0.82, 0.68, 0.9, 0.56], { height: 1000 }).toString('base64');
  MEDIA_PAYLOADS.set(id, { contentType: 'text/html; charset=utf-8', body: Buffer.from(`<!doctype html><title>${caption}</title><body style="margin:0;background:#111"><img alt="${caption}" style="max-width:100%" src="data:image/svg+xml;base64,${picture}"><script>new ResizeObserver(() => parent.postMessage({ hamsterMediaHeight: Math.ceil(document.documentElement.getBoundingClientRect().height) }, '*')).observe(document.documentElement)</script>`) });
  return { id, kind: 'html', mediaType: 'text/html', caption, by: 'Jordan Lee', byId: 'u-jordan', at: t(90 + index / 10), changes: [{ changeId: 'chg-1', headSha: 'abc1234' }] };
});

/** A merged change whose evidence is six HTML pages that each hold one picture. */
function makePicturePagesThread() {
  const base = makeActiveThread();
  return {
    ...base,
    version: 23,
    title: 'Closed threads say why they closed',
    conversation: [],
    media: PICTURE_PAGES,
    teamWork: { ...base.teamWork, questions: [], sourceChanges: [{ ...base.teamWork.sourceChanges[0], headSha: 'abc1234' }] },
  };
}

let currentThread = makeActiveThread();
const recordedCommands = [];

const server = createServer(async (req, res) => {
  const url = new URL(req.url, 'http://127.0.0.1');
  const path = url.pathname;
  const json = (body, status = 200) => {
    res.statusCode = status;
    res.setHeader('Content-Type', 'application/json');
    res.end(JSON.stringify(body));
  };

  if (path === '/auth/session') {
    return json({
      user: { id: 'u-max', name: 'Max Tuzzolino' },
      csrfToken: 'fixture',
      organizations: [{ id: 'org-1', name: 'Hamster' }],
      projects: [{ id: 'proj-sys', orgId: 'org-1', name: projectName }],
    });
  }
  if (path === '/api/v1/intelligence/presentation') return json({});
  if (path.endsWith('/outbound-connections')) return json({ requests: [] });
  if (path === '/api/v1/threads') {
    const { messages, members, permissions, knowledgeProposals, acceptedKnowledge, conversationId, ...summary } = currentThread;
    return json([{ ...summary, lastMessage: messages.at(-1) ?? null }]);
  }
  if (path === `/api/v1/threads/${THREAD_ID}`) return json(currentThread);
  if (path === `/api/v1/threads/${THREAD_ID}/commands` && req.method === 'POST') {
    let raw = '';
    for await (const chunk of req) raw += chunk;
    const payload = JSON.parse(raw);
    const cmdType = payload.action ?? payload.type ?? payload.command;
    const cmdText = payload.payload?.text ?? payload.text ?? '';
    const cmdMilestone = payload.payload?.milestone ?? null;
    recordedCommands.push({ action: cmdType, payload: payload.payload ?? {} });
    if (cmdType === 'comment') {
      const nextEntry = {
        entryId: `e-posted-${Date.now()}`,
        kind: 'comment',
        at: t(90),
        by: { memberId: 'u-max', name: 'Max Tuzzolino' },
        body: cmdText,
        data: cmdMilestone ? { milestone: cmdMilestone } : {},
      };
      currentThread = {
        ...currentThread,
        version: currentThread.version + 1,
        conversation: [...currentThread.conversation, nextEntry],
      };
    }
    return json(currentThread);
  }
  if (path.startsWith('/api/v1/media/')) {
    const id = decodeURIComponent(path.slice('/api/v1/media/'.length).split('/')[0]);
    const media = MEDIA_PAYLOADS.get(id);
    if (media) {
      res.statusCode = 200;
      res.setHeader('Content-Type', media.contentType);
      res.setHeader('Accept-Ranges', 'bytes');
      const range = /^bytes=(\d+)-(\d*)$/.exec(req.headers.range ?? '');
      if (!range) return res.end(media.body);
      const [from, to] = [Number(range[1]), Math.min(Number(range[2] || Infinity), media.body.length - 1)];
      res.statusCode = 206;
      res.setHeader('Content-Range', `bytes ${from}-${to}/${media.body.length}`);
      return res.end(media.body.subarray(from, to + 1));
    }
    res.statusCode = 404;
    return res.end('Not found');
  }
  if (path.startsWith('/api/')) return json([]);

  // Serve built `dist/` files.
  const filePath = path === '/' ? join(DIST, 'index.html') : join(DIST, path);
  try {
    const content = await readFile(filePath);
    res.statusCode = 200;
    res.setHeader('Content-Type', MIME[extname(filePath)] || 'application/octet-stream');
    res.end(content);
  } catch {
    const indexHtml = await readFile(join(DIST, 'index.html'));
    res.statusCode = 200;
    res.setHeader('Content-Type', 'text/html; charset=utf-8');
    res.end(indexHtml);
  }
});

await new Promise(resolve => server.listen(0, '127.0.0.1', resolve));
const { port } = server.address();
const base = `http://127.0.0.1:${port}`;

let browser;
const consoleErrors = [];
let projectName = 'System';
const pageErrors = [];

async function setTheme(page, theme) {
  await page.evaluate(mode => {
    document.documentElement.classList.toggle('dark', mode === 'dark');
    document.documentElement.style.colorScheme = mode;
  }, theme);
  await page.evaluate(() => new Promise(r => requestAnimationFrame(() => requestAnimationFrame(r))));
  await page.waitForFunction(() => !document.getAnimations().some(a => a instanceof CSSTransition && a.playState === 'running'));
}

async function capture(page, name) {
  if (!EVIDENCE_DIR) return;
  await mkdir(EVIDENCE_DIR, { recursive: true });
  await page.screenshot({ path: resolve(EVIDENCE_DIR, name), fullPage: false });
}

try {
  browser = await chromium.launch({
    executablePath: process.env.CHROME_EXECUTABLE || '/Applications/Google Chrome.app/Contents/MacOS/Google Chrome',
    headless: true,
  });
  const context = await browser.newContext({ viewport: { width: 1440, height: 1000 } });
  const page = await context.newPage();
  page.setDefaultTimeout(10000);
  page.on('console', msg => { if (msg.type() === 'error') { consoleErrors.push(msg.text()); console.error('[console.error]', msg.text()); } });
  page.on('pageerror', err => { pageErrors.push(err.message); console.error('[pageerror]', err.message); });

  // 1. Active scenario — desktop light & dark.
  currentThread = makeActiveThread();
  await page.goto(`${base}/#thread=${THREAD_ID}`);
  const overview = page.locator('[data-thread-overview]');
  await overview.waitFor();

  // Header shows Overview | Full timeline tablist (active tab = Overview) and starts scrolled to top.
  assert.equal(await page.locator('[data-thread-view-tab="overview"]').getAttribute('aria-selected'), 'true');
  assert.equal(await page.locator('[data-thread-view-tab="timeline"]').getAttribute('aria-selected'), 'false');
  assert.equal(await page.locator('[data-messages-surface="overview"]').evaluate(el => el.scrollTop), 0, 'Overview opens at scrollTop=0');

  // Visual aids are folded directly inside "Where we're at" (no separate visual aids section).
  const whereSection = overview.locator('[data-overview-section="where-were-at"]');
  await whereSection.locator('[data-overview-visuals]').waitFor();
  assert.equal(await whereSection.locator('[data-visual-card="proposed"]').count(), 1);
  assert.equal(await whereSection.locator('[data-visual-card="asbuilt"]').count(), 1);
  // evidence.html must NEVER appear in visuals.
  assert.equal(await overview.getByText(/evidence\.html/i).count(), 0);

  // Inline Discussion renders human comments and hides delivery-sandbox automated comment.
  const discussion = overview.locator('[data-overview-section="discussion"]');
  await discussion.waitFor();
  await discussion.getByText(/Keeping the composer pinned/i).waitFor();
  await discussion.getByText(/Much nicer — verified dark theme contrast/i).waitFor();
  assert.equal(await discussion.getByText(/Synced branch checkpoint/i).count(), 0);

  // Close side work panel for clean full-width evidence screenshots if open.
  const closeWorkBtn = page.getByRole('button', { name: 'Close page', exact: true });
  if (await closeWorkBtn.isVisible()) await closeWorkBtn.click();

  // Header column and Overview column share the same left axis on 1440px desktop.
  const axisCheck = await page.evaluate(() => {
    const header = document.querySelector('.conversation-header')?.getBoundingClientRect();
    const overviewEl = document.querySelector('[data-thread-overview]')?.getBoundingClientRect();
    if (!header || !overviewEl) return null;
    return { headerLeft: Math.round(header.left), overviewLeft: Math.round(overviewEl.left) };
  });
  assert.ok(axisCheck, 'Header and Overview bounding rects exist');
  assert.ok(
    Math.abs(axisCheck.headerLeft - axisCheck.overviewLeft) <= 2,
    `Header and Overview share left axis (${JSON.stringify(axisCheck)})`,
  );

  // Redundant CONTEXT / WHERE WE'RE AT eyebrows and desktop-only helper text are omitted.
  const description = overview.locator('[data-overview-section="context"]');
  assert.equal(await description.locator('h2').count(), 0);
  assert.equal(await description.getByRole('heading').innerText(), 'Goal');
  assert.equal(await description.locator('strong').innerText(), 'progress');
  assert.equal(await description.getByRole('listitem').count(), 2);
  assert.equal(await description.locator('code').innerText(), 'status');
  assert.equal(await description.getByRole('link').getAttribute('href'), 'https://example.org');
  assert.equal(await description.locator('iframe').count(), 0);
  assert.equal(await whereSection.locator('h2').count(), 0);
  assert.equal(await overview.getByText(/drag split to compare/i).count(), 0);

  // Verify Row 2 underline tab bar sits cleanly below H1, Open work panel is pinned far right,
  // and switching Overview <-> Full timeline has 0px geometry jump, preserves scroll positions, and never remounts ThreadOverview.
  await page.setViewportSize({ width: 1440, height: 900 });
  const measureChrome = () => page.evaluate(() => {
    const pick = sel => {
      const el = document.querySelector(sel);
      if (!el) return null;
      const r = el.getBoundingClientRect();
      return { left: Math.round(r.left * 10) / 10, top: Math.round(r.top * 10) / 10, width: Math.round(r.width * 10) / 10, bottom: Math.round(r.bottom * 10) / 10 };
    };
    const activeSurface = document.querySelector('[data-messages-surface="overview"]:not(.hidden), [data-messages-surface="timeline"]:not(.hidden)');
    const contentRect = activeSurface?.querySelector(':scope > .page-content')?.getBoundingClientRect();
    return {
      h1: pick('.conversation-header h1'),
      tabs: pick('[data-thread-view]'),
      header: pick('.conversation-header'),
      composer: pick('.conversation-composer'),
      contentLeft: contentRect ? Math.round(contentRect.left * 10) / 10 : null,
      contentWidth: contentRect ? Math.round(contentRect.width * 10) / 10 : null,
    };
  });
  await page.evaluate(() => {
    const ov = document.querySelector('[data-thread-overview]');
    if (ov) ov.__overviewSentinel = 'kept-mounted';
    const ovScroller = document.querySelector('[data-messages-surface="overview"]');
    if (ovScroller) ovScroller.scrollTop = 180;
  });
  const rectBefore = await measureChrome();
  assert.ok(rectBefore.tabs && rectBefore.h1 && rectBefore.tabs.top >= rectBefore.h1.bottom - 2, `Tabs sit on Row 2 below H1 (${JSON.stringify(rectBefore)})`);
  const row2Layout = await page.evaluate(() => {
    const row2 = document.querySelector('[data-thread-header-row2]');
    const tabs = document.querySelector('[data-thread-view]')?.getBoundingClientRect();
    const chipEl = document.querySelector('[data-thread-project-chip]');
    const chipStyle = chipEl ? getComputedStyle(chipEl) : null;
    const firstMeta = document.querySelector('[data-thread-header-meta-part]');
    const firstMetaRect = firstMeta?.getBoundingClientRect();
    const overviewMetaCount = document.querySelectorAll('[data-thread-overview] [data-overview-section="context"] [data-thread-header-meta-part]').length;
    if (!row2 || !tabs || !firstMetaRect) return null;
    return {
      row2BorderBottom: getComputedStyle(row2).borderBottomWidth,
      tabsRight: Math.round(tabs.right),
      metaLeft: Math.round(firstMetaRect.left),
      tabsCenterY: Math.round((tabs.top + tabs.bottom) / 2),
      metaCenterY: Math.round((firstMetaRect.top + firstMetaRect.bottom) / 2),
      chipDisplay: chipStyle?.display ?? null,
      firstMetaText: firstMeta.textContent?.trim() ?? '',
      overviewMetaCount,
    };
  });
  assert.ok(row2Layout, 'Row 2 tabs and metadata both render');
  assert.equal(row2Layout.chipDisplay, 'none', 'Redundant Project chip is hidden on desktop when matching active project');
  assert.equal(row2Layout.row2BorderBottom, '0px', 'Row 2 has no bottom border under header');
  assert.equal(row2Layout.firstMetaText, 'By Max Tuzzolino', 'Row 2 metadata uses concise "By <name>" copy');
  assert.ok(row2Layout.tabsRight < row2Layout.metaLeft, `Tabs sit directly left of metadata (${JSON.stringify(row2Layout)})`);
  assert.ok(Math.abs(row2Layout.tabsCenterY - row2Layout.metaCenterY) <= 2, `Tabs and metadata share vertical center (${JSON.stringify(row2Layout)})`);
  assert.equal(row2Layout.overviewMetaCount, 0, 'No duplicate metadata row inside ThreadOverview');
  await page.locator('[data-thread-view-tab="timeline"]').click();
  await page.locator('[data-timeline-bar]').waitFor();
  const rectTimeline = await measureChrome();
  await page.evaluate(() => {
    const tl = document.querySelector('[data-messages-surface="timeline"]');
    if (tl) {
      tl.dispatchEvent(new WheelEvent('wheel', { deltaY: -120, bubbles: true }));
      tl.scrollTop = Math.min(90, Math.max(0, tl.scrollHeight - tl.clientHeight));
    }
  });
  const savedTimelineScroll = await page.locator('[data-messages-surface="timeline"]').evaluate(el => el.scrollTop);
  await page.locator('[data-thread-view-tab="overview"]').click();
  await overview.waitFor();
  const rectAfter = await measureChrome();
  for (const key of ['h1', 'tabs', 'header', 'composer']) {
    assert.ok(
      Math.abs(rectBefore[key].left - rectTimeline[key].left) <= 0.5 && Math.abs(rectBefore[key].top - rectTimeline[key].top) <= 0.5 && Math.abs(rectBefore[key].width - rectTimeline[key].width) <= 0.5,
      `0px ${key} shift on Overview -> Timeline (${JSON.stringify({ before: rectBefore[key], timeline: rectTimeline[key] })})`,
    );
    assert.ok(
      Math.abs(rectBefore[key].left - rectAfter[key].left) <= 0.5 && Math.abs(rectBefore[key].top - rectAfter[key].top) <= 0.5 && Math.abs(rectBefore[key].width - rectAfter[key].width) <= 0.5,
      `0px ${key} shift on Timeline -> Overview (${JSON.stringify({ before: rectBefore[key], after: rectAfter[key] })})`,
    );
  }
  assert.ok(
    Math.abs(rectBefore.contentLeft - rectTimeline.contentLeft) <= 0.5 && Math.abs(rectBefore.contentWidth - rectTimeline.contentWidth) <= 0.5,
    `0px content column shift across surfaces (${JSON.stringify({ rectBefore, rectTimeline })})`,
  );
  assert.equal(await page.evaluate(() => document.querySelector('[data-thread-overview]')?.__overviewSentinel), 'kept-mounted', 'ThreadOverview stays mounted across tab switches (zero remount flash)');
  assert.equal(await page.locator('[data-messages-surface="overview"]').evaluate(el => el.scrollTop), 180, 'Overview scrollTop preserved across tab switches');
  await page.locator('[data-thread-view-tab="timeline"]').click();
  await page.locator('[data-timeline-bar]').waitFor();
  assert.equal(await page.locator('[data-messages-surface="timeline"]').evaluate(el => el.scrollTop), savedTimelineScroll, 'Timeline scrollTop preserved across tab switches');
  await page.locator('[data-thread-view-tab="overview"]').click();
  await page.locator('[data-messages-surface="overview"]').evaluate(el => { el.scrollTop = 0; });
  await page.setViewportSize({ width: 1440, height: 1000 });

  await setTheme(page, 'light');
  assert.equal(await page.evaluate(() => document.documentElement.scrollWidth <= window.innerWidth), true, 'Active desktop: no horizontal overflow');

  // Verify HTML Proposed UX card has NO "Show more" / "Show less" button, NO duplicate inner expand, and NO redundant "Inspect" button.
  const proposedCard = whereSection.locator('[data-visual-card="proposed"]');
  await proposedCard.locator('iframe').waitFor();
  await page.waitForTimeout(150);
  assert.equal(await proposedCard.locator('.html-frame-toggle').count(), 0, 'HTML card in Overview hides Show more / Show less');
  assert.equal(await proposedCard.getByRole('button', { name: /show more|show less/i }).count(), 0, 'HTML card has no Show more button');
  assert.equal(await proposedCard.locator('.html-frame-expand').count(), 0, 'HTML card has no duplicate inner HtmlFrame expand button');
  assert.equal(await proposedCard.getByRole('button', { name: /^inspect$/i }).count(), 0, 'HTML card has no redundant bottom Inspect button');
  assert.equal(await proposedCard.locator('[data-visual-inspect="proposed"]').count(), 1, 'HTML card has exactly one top-right expand button');

  // Full-width unified AsBuiltGalleryCard (active branch framing, Light/Dark collapsing, scenario pill strip).
  const asBuiltCard = whereSection.locator('[data-visual-card="asbuilt"]');
  assert.equal(await asBuiltCard.getAttribute('data-ba-mode'), 'side-by-side', 'AsBuiltGalleryCard defaults to Side-by-side');
  assert.equal(await asBuiltCard.getAttribute('data-ba-pair-id'), 'desktop-light', 'Light theme defaults desktop scenario to desktop-light');
  assert.equal(await asBuiltCard.getAttribute('data-ba-orientation'), 'landscape');
  assert.ok((await asBuiltCard.locator('[data-visual-card-header="asbuilt"]').textContent())?.includes('Built on this branch'), 'Active change shows Built on this branch header');
  assert.equal((await asBuiltCard.locator('[data-gallery-branch]').textContent())?.trim(), 'chowed/visual-overview-gallery');
  assert.equal(await asBuiltCard.locator('[data-gallery-scenario]').count(), 3, 'Collapsed Desktop + Mobile + single review shot = 3 scenario pills');
  assert.equal(await asBuiltCard.locator('[data-gallery-variant="light"]').getAttribute('aria-pressed'), 'true');
  assert.equal(await asBuiltCard.locator('[data-ba-pane="before"]').textContent(), 'Live');
  assert.equal(await asBuiltCard.locator('[data-ba-pane="after"]').textContent(), 'This branch');

  // Verify AsBuiltGalleryCard spans the full width of the visual grid and both Live & This branch panes sit side-by-side.
  const sbsGeometry = await whereSection.evaluate(root => {
    const grid = root.querySelector('[data-overview-visuals]')?.getBoundingClientRect();
    const card = root.querySelector('[data-visual-card="asbuilt"]')?.getBoundingClientRect();
    const beforePane = root.querySelector('[data-ba-pane="before"]')?.getBoundingClientRect();
    const afterPane = root.querySelector('[data-ba-pane="after"]')?.getBoundingClientRect();
    if (!grid || !card || !beforePane || !afterPane) return null;
    return {
      gridWidth: Math.round(grid.width),
      cardWidth: Math.round(card.width),
      beforeWidth: Math.round(beforePane.width),
      afterWidth: Math.round(afterPane.width),
      sameRow: Math.abs(beforePane.top - afterPane.top) <= 2,
      afterToRight: afterPane.left >= beforePane.right - 2,
    };
  });
  assert.ok(sbsGeometry, 'Side-by-side geometry exists');
  assert.ok(
    Math.abs(sbsGeometry.gridWidth - sbsGeometry.cardWidth) <= 2,
    `AsBuiltGalleryCard spans full visual grid width (${JSON.stringify(sbsGeometry)})`,
  );
  assert.equal(sbsGeometry.sameRow, true, 'Live and This branch panes sit side by side on desktop');
  assert.equal(sbsGeometry.afterToRight, true, 'This branch pane sits to the right of Live pane');
  assert.ok(sbsGeometry.beforeWidth >= 300 && sbsGeometry.afterWidth >= 300, `Desktop side-by-side panes are generous (${JSON.stringify(sbsGeometry)})`);

  await capture(page, 'overview-active-light.png');

  // Switching to dark theme automatically activates desktop-dark variant.
  await setTheme(page, 'dark');
  assert.equal(await asBuiltCard.getAttribute('data-ba-pair-id'), 'desktop-dark', 'Dark theme switches active variant to desktop-dark');
  assert.equal(await asBuiltCard.locator('[data-gallery-variant="dark"]').getAttribute('aria-pressed'), 'true');
  await capture(page, 'overview-active-dark.png');
  await setTheme(page, 'light');
  assert.equal(await asBuiltCard.getAttribute('data-ba-pair-id'), 'desktop-light');

  // Inline Light | Dark toggle overrides theme variant on the active scenario.
  await asBuiltCard.locator('[data-gallery-variant="dark"]').click();
  assert.equal(await asBuiltCard.getAttribute('data-ba-pair-id'), 'desktop-dark');
  await asBuiltCard.locator('[data-gallery-variant="light"]').click();
  assert.equal(await asBuiltCard.getAttribute('data-ba-pair-id'), 'desktop-light');

  // Switch scenario pill to portrait mobile pair and verify portrait side-by-side fills nicely without pillarbox crush.
  await asBuiltCard.locator('[data-gallery-scenario]').nth(1).click();
  assert.equal(await asBuiltCard.getAttribute('data-ba-pair-id'), 'mobile-light');
  assert.equal(await asBuiltCard.getAttribute('data-ba-orientation'), 'portrait');
  const portraitGeometry = await asBuiltCard.evaluate(card => {
    const beforePane = card.querySelector('[data-ba-pane="before"]')?.getBoundingClientRect();
    const afterPane = card.querySelector('[data-ba-pane="after"]')?.getBoundingClientRect();
    if (!beforePane || !afterPane) return null;
    return {
      beforeW: Math.round(beforePane.width),
      beforeH: Math.round(beforePane.height),
      afterH: Math.round(afterPane.height),
      sameRow: Math.abs(beforePane.top - afterPane.top) <= 2,
    };
  });
  assert.ok(portraitGeometry, 'Portrait side-by-side geometry exists');
  assert.equal(portraitGeometry.sameRow, true, 'Portrait phone pair sits side-by-side on desktop');
  assert.ok(portraitGeometry.beforeH >= 360, `Portrait panes give tall phone screenshots generous height (${JSON.stringify(portraitGeometry)})`);
  await asBuiltCard.scrollIntoViewIfNeeded();
  await page.waitForFunction(() => {
    const imgs = [...document.querySelectorAll('[data-visual-card="asbuilt"] img')];
    return imgs.length >= 2 && imgs.every(img => img.complete && img.naturalWidth > 0 && img.naturalHeight > img.naturalWidth);
  });
  await capture(page, 'overview-portrait-pair-light.png');

  // Switch scenario pill to single standalone screenshot and verify single stage renders cleanly.
  await asBuiltCard.locator('[data-gallery-scenario]').nth(2).click();
  assert.equal(await asBuiltCard.getAttribute('data-gallery-kind'), 'single');
  await asBuiltCard.locator('[data-gallery-stage="single"]').waitFor();

  // Return to Desktop scenario (index 0).
  await asBuiltCard.locator('[data-gallery-scenario]').nth(0).click();
  assert.equal(await asBuiltCard.getAttribute('data-ba-pair-id'), 'desktop-light');

  // Switch Side-by-side <-> Split and drag the split slider.
  await asBuiltCard.locator('[data-ba-toggle="split"]').click();
  assert.equal(await asBuiltCard.getAttribute('data-ba-mode'), 'split');
  await asBuiltCard.locator('[data-ba-slider]').fill('72');
  await capture(page, 'overview-split-light.png');
  await asBuiltCard.locator('[data-ba-toggle="side-by-side"]').click();
  assert.equal(await asBuiltCard.getAttribute('data-ba-mode'), 'side-by-side');

  // Inspect buttons live in the thin card header bar above the preview stage and are always visible.
  for (const id of ['proposed', 'asbuilt']) {
    const pos = await whereSection.evaluate((root, inspectId) => {
      const card = root.querySelector(`[data-visual-card="${inspectId}"]`);
      const header = root.querySelector(`[data-visual-card-header="${inspectId}"]`);
      const btn = root.querySelector(`[data-visual-inspect="${inspectId}"]`);
      if (!card || !header || !btn) return null;
      const cardRect = card.getBoundingClientRect();
      const headerRect = header.getBoundingClientRect();
      const btnRect = btn.getBoundingClientRect();
      const style = getComputedStyle(btn);
      return {
        opacity: style.opacity,
        insideHeader: header.contains(btn),
        topOffset: btnRect.top - cardRect.top,
        rightOffset: cardRect.right - btnRect.right,
        headerHeight: headerRect.height,
        duplicateHtmlExpand: card.querySelectorAll('.html-frame-expand').length,
      };
    }, id);
    assert.ok(pos, `Inspect button and header bar exist for ${id}`);
    assert.equal(pos.insideHeader, true, `${id} inspect button sits inside card header bar`);
    assert.equal(pos.opacity, '1', `${id} inspect button is always visible`);
    assert.ok(pos.topOffset >= 0 && pos.topOffset <= 32, `${id} inspect button sits in top-right header (topOffset=${pos.topOffset})`);
    assert.ok(pos.rightOffset >= 0 && pos.rightOffset <= 32, `${id} inspect button sits in top-right header (rightOffset=${pos.rightOffset})`);
    assert.equal(pos.duplicateHtmlExpand, 0, `${id} card does not render duplicate HtmlFrame expand buttons`);
  }

  // Inspect opens ImageLightbox across all image tiles in the gallery (5 images across 3 scenarios) and Proposed UX HTML prototype.
  await asBuiltCard.locator('[data-visual-inspect="asbuilt"]').click();
  const dialog = page.getByRole('dialog');
  await dialog.waitFor();
  await dialog.getByText('2 of 5').waitFor();
  await page.keyboard.press('Escape');
  await dialog.waitFor({ state: 'hidden' });

  await whereSection.locator('[data-visual-inspect="proposed"]').click();
  await dialog.waitFor();
  await dialog.locator('[data-html-modal-frame]').waitFor();
  await page.keyboard.press('Escape');
  await dialog.waitFor({ state: 'hidden' });

  // Inline expandable milestone artifacts: clicking a change row with artifacts expands drawer beneath it.
  const visualChangeRow = overview.locator('[data-overview-milestone-key="change:chg-3"][data-overview-group="remaining"]');
  assert.equal(await visualChangeRow.evaluate(el => el.tagName), 'BUTTON', 'Change row with artifacts stays a drawer toggle button');
  const visualChangeLink = overview.locator('a[data-overview-change-link="change:chg-3"]');
  assert.equal(await visualChangeLink.getAttribute('href'), '#releases?project=proj-sys&change=chg-3');
  assert.equal((await visualChangeLink.textContent())?.trim(), 'Review');
  await visualChangeRow.click();
  const drawer = overview.locator('[data-milestone-drawer="change:chg-3"]');
  await drawer.waitFor();
  assert.ok((await drawer.locator('[data-artifact-thumb]').count()) >= 2, 'Drawer renders compact artifact thumbnails');
  await capture(page, 'overview-milestone-expanded-light.png');

  // Clicking inside the expanded drawer keeps it open; clicking outside closes it; Escape closes it.
  await drawer.click({ position: { x: 8, y: 8 } });
  assert.equal(await drawer.isVisible(), true, 'Clicking inside expanded drawer keeps it open');
  await overview.locator('[data-overview-status]').click();
  await drawer.waitFor({ state: 'hidden' });

  await visualChangeRow.click();
  await drawer.waitFor();
  await page.keyboard.press('Escape');
  await drawer.waitFor({ state: 'hidden' });

  // Re-open drawer to verify "Jump to timeline" inside the drawer switches to Full timeline with Back to Overview + All|Key events.
  await visualChangeRow.click();
  await drawer.waitFor();
  await drawer.locator('[data-milestone-jump]').click();
  await page.locator('[data-timeline-bar]').waitFor();
  assert.equal(await page.locator('[data-thread-view-tab="timeline"]').getAttribute('aria-selected'), 'true');
  await page.locator('[data-conversation-filter]').waitFor();
  await page.locator('[data-back-to-overview]').click();
  await overview.waitFor();

  // Clicking the Review link on a change row with artifacts navigates straight to the change without toggling the drawer.
  await visualChangeLink.click();
  await page.waitForFunction(() => window.location.hash === '#releases?project=proj-sys&change=chg-3');
  await page.goto(`${base}/#thread=${THREAD_ID}`);
  await overview.waitFor();
  if (await closeWorkBtn.isVisible()) await closeWorkBtn.click();

  // Remaining change row WITHOUT visual artifacts renders directly as <a href="#releases?..."> and navigates to the change.
  const plainRemainingChange = overview.locator('a[data-overview-milestone-key="change:chg-4"][data-overview-group="remaining"]');
  assert.equal(await plainRemainingChange.getAttribute('href'), '#releases?project=proj-sys&change=chg-4');
  await plainRemainingChange.click();
  await page.waitForFunction(() => window.location.hash === '#releases?project=proj-sys&change=chg-4');
  await page.goto(`${base}/#thread=${THREAD_ID}`);
  await overview.waitFor();
  if (await closeWorkBtn.isVisible()) await closeWorkBtn.click();

  // Done change row WITHOUT visual artifacts renders directly as <a href="#releases?..."> with consistent "Open" action label.
  const doneChange = overview.locator('a[data-overview-milestone-key="change:chg-1"][data-overview-group="done"]');
  assert.equal(await doneChange.getAttribute('href'), '#releases?project=proj-sys&change=chg-1');
  assert.equal(await doneChange.getByText('Open', { exact: true }).count(), 1);
  await doneChange.click();
  await page.waitForFunction(() => window.location.hash === '#releases?project=proj-sys&change=chg-1');
  await page.goto(`${base}/#thread=${THREAD_ID}`);
  await overview.waitFor();
  if (await closeWorkBtn.isVisible()) await closeWorkBtn.click();

  // Non-change Remaining row (question) still jumps to Full timeline cleanly.
  const questionRow = overview.locator('button[data-overview-milestone="question"][data-overview-group="remaining"]').first();
  await questionRow.getByText('Answer', { exact: true }).waitFor();
  await overview.locator('[data-overview-milestone-key="hold:hold-1"]').getByText('View', { exact: true }).waitFor();
  await questionRow.click();
  await page.locator('[data-timeline-bar]').waitFor();
  assert.equal(await page.locator('[data-thread-view-tab="timeline"]').getAttribute('aria-selected'), 'true');
  await page.locator('[data-back-to-overview]').click();
  await overview.waitFor();

  // Pinned composer in Overview posts a comment and shows it immediately in Discussion.
  const composer = page.getByRole('combobox', { name: 'Comment on the thread' });
  await composer.fill('Ship this inline discussion view!');
  await page.getByRole('button', { name: 'Post comment' }).click();
  await overview.locator('[data-overview-section="discussion"]').getByText('Ship this inline discussion view!').waitFor();
  assert.equal(recordedCommands.at(-1)?.payload?.milestone, undefined, 'Routine comment omits milestone');

  // Optional composer milestone chip: select Decision, verify payload sends milestone, resets to None, and renders immediately in Overview.
  const picker = page.locator('[data-milestone-picker]');
  await picker.waitFor();
  assert.equal(await picker.getAttribute('data-milestone-value'), 'none');
  await picker.click();
  await page.locator('[data-milestone-option="decision"]').click();
  assert.equal(await picker.getAttribute('data-milestone-value'), 'decision');
  await composer.fill('Adopt explicit milestone tags for key thread events');
  await setTheme(page, 'light');
  await page.setViewportSize({ width: 1440, height: 900 });
  await capture(page, 'composer-milestone-selected-light.png');
  await page.getByRole('button', { name: 'Post comment' }).click();
  await overview.locator('[data-overview-milestone="decision"]').getByText('Adopt explicit milestone tags for key thread events').waitFor();
  assert.equal(recordedCommands.at(-1)?.payload?.milestone, 'decision', 'Tagged comment sends milestone in payload');
  assert.equal(await picker.getAttribute('data-milestone-value'), 'none', 'Milestone picker resets to none after send');
  await capture(page, 'composer-milestone-posted-light.png');
  await setTheme(page, 'dark');
  await capture(page, 'composer-milestone-posted-dark.png');
  await setTheme(page, 'light');
  await page.setViewportSize({ width: 1440, height: 1000 });

  // 390px narrow mobile viewport check (0 horizontal overflow, light & dark).
  await page.setViewportSize({ width: 390, height: 844 });
  await page.waitForFunction(() => document.documentElement.scrollWidth <= window.innerWidth, null, { timeout: 5000 });
  const narrowCheck = await page.evaluate(() => {
    const offenders = [...document.querySelectorAll('*')]
      .map(el => {
        const r = el.getBoundingClientRect();
        return { tag: el.tagName, cls: String(el.className).slice(0, 50), left: Math.round(r.left), width: Math.round(r.width), right: Math.round(r.right) };
      })
      .filter(item => item.right > window.innerWidth + 1)
      .slice(0, 6);
    return { scrollWidth: document.documentElement.scrollWidth, innerWidth: window.innerWidth, offenders };
  });
  assert.equal(narrowCheck.scrollWidth <= narrowCheck.innerWidth, true, `Active narrow 390px: no horizontal overflow (${JSON.stringify(narrowCheck)})`);
  assert.equal(await page.locator('[data-thread-project-chip]').isVisible(), true, 'Project chip is visible on 390px mobile when sidebar is collapsed');
  assert.equal((await page.locator('[data-thread-project-chip]').textContent())?.trim(), 'System');
  const narrowStack = await asBuiltCard.evaluate(card => {
    const beforePane = card.querySelector('[data-ba-pane="before"]')?.getBoundingClientRect();
    const afterPane = card.querySelector('[data-ba-pane="after"]')?.getBoundingClientRect();
    if (!beforePane || !afterPane) return null;
    return {
      stacked: afterPane.top >= beforePane.bottom - 2,
      beforeW: Math.round(beforePane.width),
      afterW: Math.round(afterPane.width),
    };
  });
  assert.ok(narrowStack?.stacked, `Side-by-side panes stack vertically at 390px (${JSON.stringify(narrowStack)})`);
  await asBuiltCard.scrollIntoViewIfNeeded();
  await setTheme(page, 'light');
  await capture(page, 'overview-active-narrow-light.png');
  await setTheme(page, 'dark');
  await capture(page, 'overview-active-narrow-dark.png');
  await setTheme(page, 'light');
  // A project name can be 200 characters: on a phone it takes two lines, on a wider screen one, and it ends in an ellipsis instead of widening the page.
  // Only light pictures here, so the before-and-after card has one switch and not two.
  projectName = 'Customer onboarding & Benachrichtigungseinstellungen (EMEA) 2026, with the billing move, the new sign-in, the invoices of the old storefront and the accounts of every partner in the region';
  currentThread = { ...currentThread, media: currentThread.media.filter(item => !/dark/i.test(item.pair ?? '')) };
  await page.goto('about:blank');
  await page.goto(`${base}/#thread=${THREAD_ID}`);
  const longChip = page.locator('[data-thread-project-chip]');
  await longChip.waitFor();
  assert.equal(await longChip.getAttribute('title'), projectName, 'A cut project name can still be read in full');
  assert.equal(await page.evaluate(() => document.documentElement.scrollWidth <= window.innerWidth), true, 'A long project name does not widen the page at 390px');
  assert.ok(await longChip.evaluate(chip => chip.getBoundingClientRect().right <= window.innerWidth), 'A long project name stays on the page at 390px');
  const chipLines = () => longChip.evaluate(chip => { const style = getComputedStyle(chip); return Math.round((chip.clientHeight - parseFloat(style.paddingTop) - parseFloat(style.paddingBottom)) / parseFloat(style.lineHeight)); });
  assert.equal(await chipLines(), 2, 'A long project name takes two lines at 390px, where nothing can hover to read the rest');
  await page.setViewportSize({ width: 800, height: 844 });
  assert.equal(await chipLines(), 1, 'A long project name keeps one line at 800px, where a hover reads the rest');
  await page.setViewportSize({ width: 390, height: 844 });
  // The card says the whole of what was built, with its view switch under it.
  const builtLabel = await asBuiltCard.locator('[data-visual-card-header="asbuilt"]').evaluate(header => {
    const label = header.querySelector('.font-semibold').getBoundingClientRect();
    const view = header.lastElementChild.getBoundingClientRect();
    return { label: [label.left, label.right, label.bottom].map(Math.round), view: [view.left, view.top].map(Math.round) };
  });
  assert.ok(builtLabel.view[1] >= builtLabel.label[2] || builtLabel.view[0] >= builtLabel.label[1], `The view switch does not cover what was built (${JSON.stringify(builtLabel)})`);
  projectName = 'System';
  await page.setViewportSize({ width: 1440, height: 1000 });

  // 2. Heavy settled scenario — Needs attention collapses completely when remaining === 0, >6 Completed overflow, >6 Discussion earlier disclosure.
  currentThread = makeHeavySettledThread();
  await page.goto('about:blank');
  await page.goto(`${base}/#thread=${THREAD_ID}`);
  await overview.waitFor();
  if (await closeWorkBtn.isVisible()) await closeWorkBtn.click();

  assert.equal(await overview.locator('[data-overview-column="remaining"]').count(), 0, 'Needs attention collapses completely when remaining === 0');
  await overview.locator('[data-overview-overflow="done"]').waitFor();
  await overview.locator('[data-overview-overflow="done"]').click();
  assert.equal(await overview.locator('[data-overview-column="done"] [data-overview-milestone]').count(), 8);

  const earlierBtn = overview.locator('[data-discussion-earlier]');
  await earlierBtn.waitFor();
  await earlierBtn.click();
  assert.equal(await overview.locator('[data-overview-comment]').count(), 8);

  await setTheme(page, 'light');
  await capture(page, 'overview-heavy-light.png');
  await setTheme(page, 'dark');
  await capture(page, 'overview-heavy-dark.png');

  // 3. Before/After Split gating, opaque Split overlay, and Stacked smart-default verification.
  currentThread = makeBeforeAfterModesThread();
  await page.setViewportSize({ width: 1440, height: 1000 });
  await setTheme(page, 'light');
  await page.goto('about:blank');
  await page.goto(`${base}/#thread=${THREAD_ID}`);
  await overview.waitFor();
  if (await closeWorkBtn.isVisible()) await closeWorkBtn.click();

  const baCard = overview.locator('[data-visual-card="asbuilt"]');
  await baCard.waitFor();

  // Pair 1: Standard 16:10 matching pair defaults to Side-by-side and offers Side-by-side, Stacked, and Split.
  assert.equal(await baCard.getAttribute('data-ba-pair-id'), 'pair-a-standard');
  assert.equal(await baCard.getAttribute('data-ba-mode'), 'side-by-side');
  assert.equal(await baCard.getAttribute('data-ba-can-split'), 'true');
  assert.equal(await baCard.locator('[data-ba-toggle="side-by-side"]').count(), 1);
  assert.equal(await baCard.locator('[data-ba-toggle="stacked"]').count(), 1);
  assert.equal(await baCard.locator('[data-ba-toggle="split"]').count(), 1);

  // Switch to Split and verify the clipped Before overlay has an opaque bg-surface-subtle background (no bleed-through).
  await baCard.locator('[data-ba-toggle="split"]').click();
  assert.equal(await baCard.getAttribute('data-ba-mode'), 'split');
  const splitOverlayBg = await baCard.locator('[data-ba-split-before]').evaluate(el => {
    const bg = getComputedStyle(el).backgroundColor;
    const stageBg = getComputedStyle(el.closest('[data-ba-stage="split"]')).backgroundColor;
    return { bg, stageBg };
  });
  assert.ok(
    splitOverlayBg.bg && splitOverlayBg.bg !== 'rgba(0, 0, 0, 0)' && splitOverlayBg.bg !== 'transparent',
    `Split Before overlay must have an opaque background (${JSON.stringify(splitOverlayBg)})`,
  );
  assert.equal(splitOverlayBg.bg, splitOverlayBg.stageBg, 'Split Before overlay matches bg-surface-subtle');
  await baCard.locator('[data-ba-slider]').fill('58');
  await baCard.scrollIntoViewIfNeeded();
  await capture(page, 'ba-standard-split-light.png');
  await setTheme(page, 'dark');
  const splitOverlayBgDark = await baCard.locator('[data-ba-split-before]').evaluate(el => getComputedStyle(el).backgroundColor);
  assert.ok(splitOverlayBgDark && splitOverlayBgDark !== 'rgba(0, 0, 0, 0)', 'Split Before overlay stays opaque in dark theme');
  await capture(page, 'ba-standard-split-dark.png');
  await setTheme(page, 'light');

  // Switch to wide horizontal pair (>= 2:1, with metadata dimensions omitted to test onLoad fallback):
  // Must automatically default to Stacked (Before full-width on top, After full-width below) and allow Side-by-side & Split.
  await baCard.locator('[data-gallery-scenario="pair-b-wide"]').click();
  assert.equal(await baCard.getAttribute('data-ba-pair-id'), 'pair-b-wide');
  await page.waitForFunction(() => {
    const card = document.querySelector('[data-visual-card="asbuilt"]');
    return card?.getAttribute('data-ba-mode') === 'stacked' && card?.getAttribute('data-ba-can-split') === 'true';
  });
  const stackedGeometry = await baCard.evaluate(card => {
    const stage = card.querySelector('[data-ba-stage="stacked"]')?.getBoundingClientRect();
    const beforePane = card.querySelector('[data-ba-pane="before"]')?.getBoundingClientRect();
    const afterPane = card.querySelector('[data-ba-pane="after"]')?.getBoundingClientRect();
    if (!stage || !beforePane || !afterPane) return null;
    return {
      stageW: Math.round(stage.width),
      beforeW: Math.round(beforePane.width),
      afterW: Math.round(afterPane.width),
      beforeH: Math.round(beforePane.height),
      afterH: Math.round(afterPane.height),
      afterBelowBefore: afterPane.top >= beforePane.bottom - 2,
    };
  });
  assert.ok(stackedGeometry, 'Stacked geometry exists');
  assert.equal(stackedGeometry.afterBelowBefore, true, `Stacked renders After below Before (${JSON.stringify(stackedGeometry)})`);
  assert.ok(
    Math.abs(stackedGeometry.stageW - stackedGeometry.beforeW) <= 2 && Math.abs(stackedGeometry.stageW - stackedGeometry.afterW) <= 2,
    `Stacked panes span full card width (${JSON.stringify(stackedGeometry)})`,
  );
  await baCard.scrollIntoViewIfNeeded();
  await capture(page, 'ba-wide-stacked-light.png');
  await setTheme(page, 'dark');
  await capture(page, 'ba-wide-stacked-dark.png');

  // Verify 390px narrow mobile viewport has 0 horizontal overflow on Stacked mode in Light & Dark.
  await page.setViewportSize({ width: 390, height: 844 });
  await page.waitForFunction(() => document.documentElement.scrollWidth <= window.innerWidth, null, { timeout: 5000 });
  assert.equal(await page.evaluate(() => document.documentElement.scrollWidth <= window.innerWidth), true, 'Wide stacked pair at 390px: no horizontal overflow');
  await baCard.scrollIntoViewIfNeeded();
  await setTheme(page, 'light');
  await capture(page, 'ba-wide-stacked-narrow-light.png');
  await setTheme(page, 'dark');
  await capture(page, 'ba-wide-stacked-narrow-dark.png');
  await setTheme(page, 'light');
  await page.setViewportSize({ width: 1440, height: 1000 });

  // Toggle wide pair to Side-by-side and Split cleanly (stay in Split to test fallback on next pair).
  await baCard.locator('[data-ba-toggle="side-by-side"]').click();
  assert.equal(await baCard.getAttribute('data-ba-mode'), 'side-by-side');
  await baCard.locator('[data-ba-toggle="split"]').click();
  assert.equal(await baCard.getAttribute('data-ba-mode'), 'split');

  // Switch to mismatched pair (portrait Before + wide landscape After) while in Split mode:
  // Split button must hide AND mode must automatically fall back to Side-by-side (never stuck in Split).
  await baCard.locator('[data-gallery-scenario="pair-c-mismatched"]').click();
  assert.equal(await baCard.getAttribute('data-ba-pair-id'), 'pair-c-mismatched');
  assert.equal(await baCard.getAttribute('data-ba-can-split'), 'false');
  assert.equal(await baCard.locator('[data-ba-toggle="split"]').count(), 0, 'Split toggle hidden for mismatched aspect ratios');
  assert.equal(await baCard.getAttribute('data-ba-mode'), 'side-by-side', 'Mismatched pair falls back from Split to Side-by-side');
  await baCard.scrollIntoViewIfNeeded();
  await capture(page, 'ba-mismatched-light.png');
  await setTheme(page, 'dark');
  await capture(page, 'ba-mismatched-dark.png');
  await setTheme(page, 'light');
  await baCard.locator('[data-ba-toggle="stacked"]').click();
  assert.equal(await baCard.getAttribute('data-ba-mode'), 'stacked');

  assert.deepEqual(pageErrors, [], `Unexpected page errors: ${pageErrors.join('; ')}`);
  // 4. Cross-project deep link on 1440px desktop: Project chip remains visible when thread.projectId !== activeProjectId.
  currentThread = { ...makeActiveThread(), version: 21, projectId: 'proj-external', project: 'External Project' };
  await page.setViewportSize({ width: 1440, height: 1000 });
  await setTheme(page, 'light');
  await page.goto('about:blank');
  await page.goto(`${base}/#thread=${THREAD_ID}`);
  await overview.waitFor();
  await page.locator('[data-thread-project-chip]').waitFor({ state: 'visible' });
  assert.equal(await page.locator('[data-thread-project-chip]').isVisible(), true, 'Project chip is visible on desktop for cross-project deep links');
  assert.equal((await page.locator('[data-thread-project-chip]').textContent())?.trim(), 'External Project');

  // 5. A video in the Discussion strip shows a frame from one second in, and opens in the viewer to play from its start.
  currentThread = makeVideoThread();
  await page.goto('about:blank');
  await page.goto(`${base}/#thread=${THREAD_ID}`);
  const videoTile = overview.getByRole('button', { name: 'Play video: Late start' });
  await videoTile.scrollIntoViewIfNeeded();
  await page.waitForFunction(id => {
    const video = document.querySelector(`[data-artifact-thumb="${id}"] video`);
    return video && video.readyState >= 2 && !video.seeking && video.currentTime === 1 && !video.controls;
  }, VIDEO_ID);
  await videoTile.focus();
  await page.keyboard.press('Enter');
  const player = page.getByRole('dialog', { name: 'Late start' }).locator('video');
  await player.waitFor();
  await page.waitForFunction(() => document.querySelector('[role="dialog"] video').played.length > 0);
  assert.ok(await player.evaluate(video => video.controls && video.played.start(0) < 0.5), 'The viewer plays the video from its start');
  const openedVideo = await player.elementHandle();
  await dialog.getByRole('button', { name: 'Next item' }).click();
  await dialog.getByRole('img', { name: 'Still' }).waitFor();
  await page.waitForFunction(video => video.paused, openedVideo); // Moving on stops the sound.
  await dialog.getByRole('button', { name: 'Next item' }).click();
  await dialog.getByRole('alert').waitFor();
  assert.equal(await dialog.getByRole('link', { name: 'Download video' }).getAttribute('href'), `/api/v1/media/${BROKEN_VIDEO_ID}`);
  await page.keyboard.press('Escape');
  await dialog.waitFor({ state: 'hidden' });
  await page.waitForFunction(id => document.activeElement?.getAttribute('data-artifact-thumb') === id, VIDEO_ID);

  // 6. Evidence sent as HTML pages shows in the gallery, in pairs, and only the selected pair loads.
  currentThread = makePicturePagesThread();
  await page.goto('about:blank');
  const loaded = [];
  page.on('request', request => { if (request.url().includes('/api/v1/media/')) loaded.push(request.url()); });
  await page.goto(`${base}/#thread=${THREAD_ID}`);
  const pages = overview.locator('[data-visual-card="asbuilt"]');
  await pages.locator('[data-html-frame="running"]').nth(1).waitFor();
  assert.equal(await pages.locator('[data-gallery-scenario]').count(), 4);
  assert.deepEqual(await pages.locator('[data-ba-pane]').evaluateAll(panes => panes.map(pane => pane.dataset.baPane)), ['before', 'after']);
  assert.equal(new Set(loaded).size, 2, `Only the pair on screen loads: ${loaded.join(', ')}`);
  for (const [name, width, height] of [['desktop', 1280, 900], ['narrow', 390, 844]]) {
    await page.setViewportSize({ width, height });
    for (const theme of ['light', 'dark']) {
      await setTheme(page, theme);
      await pages.scrollIntoViewIfNeeded();
      await pages.locator('[data-html-frame="running"] iframe').first().waitFor();
      await page.waitForTimeout(EVIDENCE_DIR ? 600 : 0);
      await capture(page, `picture-pages-${name}-${theme}.png`);
    }
    assert.ok(await page.evaluate(() => document.documentElement.scrollWidth <= innerWidth), `No sideways scroll at ${width}`);
  }
  await page.setViewportSize({ width: 1280, height: 900 });
  await pages.locator('[data-ba-toggle="stacked"]').click();
  await pages.getByRole('button', { name: 'Show more' }).first().waitFor(); // The whole picture, never cut off.
  await capture(page, 'picture-pages-stacked.png');
  await pages.getByRole('button', { name: /^Expand After, live/ }).click();
  await page.getByRole('dialog', { name: /After, live/ }).waitFor();
  await page.keyboard.press('Escape');

  assert.deepEqual(consoleErrors, [], `Unexpected console errors: ${consoleErrors.join('; ')}`);
  console.log('PASS thread-visual-overview: Active & Heavy settled, Light & Dark, 1440px & 390px, cohesive visuals, Before/Split/After, Lightbox, expandable milestone artifacts, inline Discussion, and Jump to timeline.');
} finally {
  await browser?.close();
  server.close();
}
