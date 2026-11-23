import { useEffect, useId, useRef, useState } from 'react';
import { ImagePlus, Play } from 'lucide-react';
import { ApiError, request } from './api';
import { userMessage } from './api-errors.mjs';
import { Button } from './components/ui/button';
import { Input } from './components/ui/input';
import { PillPicker } from './components/PillPicker';
import { ImageLightbox } from './components/ImageLightbox';
import { toast } from './components/ui/sonner';
import { EVIDENCE_TYPES, captionFromFile, evidenceRows, mediaLinks, takenAt, type Evidence } from './evidence.mjs';
import './evidence.css';

export type Listing = { media: Evidence[]; canAdd: boolean };
type Created = { media: { id: string }; uploadUrl: string };

function mediaRoute(orgId: string, projectId: string) {
  return `/api/v1/admin/organizations/${encodeURIComponent(orgId)}/projects/${encodeURIComponent(projectId)}/media`;
}

async function sha256(file: File) {
  const digest = await crypto.subtle.digest('SHA-256', await file.arrayBuffer());
  return Array.from(new Uint8Array(digest), byte => byte.toString(16).padStart(2, '0')).join('');
}

/** Records the item for `target`, then sends the file to the upload link Studio returns. */
async function addEvidence(orgId: string, projectId: string, target: string, file: File, caption: string, side: string) {
  const created = await request<Created>(mediaRoute(orgId, projectId), {
    method: 'POST',
    body: JSON.stringify({
      mediaType: file.type, size: file.size, sha256: await sha256(file), caption, target,
      ...(side ? { side, pair: 'evidence' } : {}),
    }),
  });
  await request(created.uploadUrl, { method: 'PUT', body: file, headers: { 'Content-Type': file.type } });
}

/**
 * A change's or a Releases build's Evidence, loaded for `target`. Shows nothing to a member who cannot read the
 * target, and nothing at all when there is no evidence and they cannot add any.
 */
export function EvidenceSection({ orgId, projectId, target, headSha, of = 'change' }: { orgId: string; projectId: string; target: string; headSha?: string; of?: 'change' | 'build' }) {
  const [listing, setListing] = useState<Listing | null>(null);
  const [error, setError] = useState('');
  const [cycle, setCycle] = useState(0);
  useEffect(() => {
    const controller = new AbortController();
    request<Listing>(`${mediaRoute(orgId, projectId)}?target=${encodeURIComponent(target)}`, { signal: controller.signal })
      .then(value => { if (!controller.signal.aborted) { setListing(value); setError(''); } })
      .catch(failure => {
        if (controller.signal.aborted) return;
        // A target this member cannot read has no Evidence section at all.
        if (failure instanceof ApiError && failure.status === 404) { setListing({ media: [], canAdd: false }); setError(''); }
        else setError(userMessage(failure));
      });
    return () => controller.abort();
  }, [orgId, projectId, target, cycle]);
  if (!listing && !error) return null;
  return <EvidenceView listing={listing ?? { media: [], canAdd: false }} error={error} headSha={headSha} of={of} onAdd={async (file, caption, side) => {
    await addEvidence(orgId, projectId, target, file, caption, side);
    setCycle(value => value + 1);
    toast.success('Evidence added.', { id: 'evidence:add' });
  }} />;
}

/**
 * The Evidence section as loaded: its images and videos, a before and an after side by side, each labelled "taken
 * at" when it was attached at an older head than `headSha`, and Add evidence for a member who may add.
 * `linksFor` names each item's file and still (the session routes by default).
 */
export function EvidenceView({ listing, error = '', headSha, of = 'change', onAdd, adding: startAdding = false, linksFor = mediaLinks }: {
  listing: Listing; error?: string; headSha?: string; of?: 'change' | 'build'; onAdd: (file: File, caption: string, side: string) => Promise<void>;
  adding?: boolean; linksFor?: (media: Evidence['media']) => { src: string; still: string | null };
}) {
  const [adding, setAdding] = useState(startAdding);
  const [open, setOpen] = useState<{ src: string; name: string } | null>(null);
  if (!listing.media.length && !listing.canAdd && !error) return null;
  const rows = evidenceRows(listing.media);
  return <section aria-label="Evidence" className="evidence">
    <header className="evidence-head">
      <h3>Evidence</h3>
      {listing.canAdd && !adding && <Button variant="outline" size="sm" onClick={() => setAdding(true)}><ImagePlus />Add evidence</Button>}
    </header>
    {error && <p role="alert" className="text-sm text-destructive">{error}</p>}
    {adding && <AddEvidence onCancel={() => setAdding(false)} onAdd={async (file, caption, side) => { await onAdd(file, caption, side); setAdding(false); }} />}
    {!listing.media.length && !adding && !error && <p className="text-sm text-muted-foreground">{of === 'build' ? 'No evidence yet. Add a screenshot or a short recording of this build working.' : 'No evidence yet. Add a screenshot or a short recording of the change working.'}</p>}
    {rows.map(row => <div key={row[0].attachment.id} className="evidence-row" data-pair={row.length > 1 || undefined}>
      {row.map(({ media, attachment }) => {
        const links = linksFor(media);
        const taken = takenAt(attachment, headSha);
        return <figure key={attachment.id}>
          {media.kind === 'video'
            ? <video controls preload="metadata" src={links.src} poster={links.still ?? undefined} aria-label={media.caption} />
            : <button type="button" aria-label={`Open ${media.caption}`} onClick={() => setOpen({ src: links.src, name: media.caption })}>
              <img src={links.still ?? links.src} alt={media.caption} loading="lazy" />
            </button>}
          <figcaption>
            {attachment.side && <span className="evidence-side">{attachment.side === 'before' ? 'Before' : 'After'}</span>}
            {media.kind === 'video' && <Play size={12} aria-label="Video" />}
            <span dir="auto">{media.caption}</span>
            {taken && <span className="evidence-taken">taken at <code title={attachment.headSha ?? undefined}>{taken}</code></span>}
          </figcaption>
        </figure>;
      })}
    </div>)}
    <ImageLightbox image={open} onClose={() => setOpen(null)} />
  </section>;
}

function AddEvidence({ onAdd, onCancel }: { onAdd: (file: File, caption: string, side: string) => Promise<void>; onCancel: () => void }) {
  const [file, setFile] = useState<File | null>(null);
  const [caption, setCaption] = useState('');
  const [side, setSide] = useState('');
  const [busy, setBusy] = useState(false);
  const [failure, setFailure] = useState('');
  const failureId = useId();
  const alive = useRef(true);
  useEffect(() => () => { alive.current = false; }, []);
  const refusal = file && !EVIDENCE_TYPES.includes(file.type) ? 'Choose a PNG, JPEG, WebP or GIF image, or an MP4 or WebM video.' : '';
  async function submit() {
    if (!file || refusal || busy || !caption.trim()) return;
    setBusy(true); setFailure('');
    try { await onAdd(file, caption.trim(), side); }
    catch (error) { if (alive.current) setFailure(userMessage(error)); }
    finally { if (alive.current) setBusy(false); }
  }
  return <form aria-label="Add evidence" aria-describedby={failure || refusal ? failureId : undefined} className="evidence-form" onSubmit={event => { event.preventDefault(); void submit(); }}>
    <label className="evidence-field"><span>File</span>
      <Input type="file" accept={EVIDENCE_TYPES.join(',')} required disabled={busy} onChange={event => {
        const chosen = event.target.files?.[0] ?? null;
        setFile(chosen);
        if (chosen && !caption.trim()) setCaption(captionFromFile(chosen.name));
      }} /></label>
    <label className="evidence-field"><span>Caption</span>
      <Input value={caption} required maxLength={200} disabled={busy} placeholder="What the screenshot shows" onChange={event => setCaption(event.target.value)} /></label>
    <div className="evidence-field"><span>Side</span>
      <PillPicker ariaLabel="Before or after" variant="field" disabled={busy} value={side || 'none'} onChange={value => setSide(value === 'none' ? '' : value)}
        options={[{ value: 'none', label: 'Neither' }, { value: 'before', label: 'Before' }, { value: 'after', label: 'After' }]} /></div>
    {(failure || refusal) && <p id={failureId} role="alert" className="text-sm text-destructive">{failure || refusal}</p>}
    <div className="evidence-actions">
      <Button type="submit" size="sm" disabled={busy || !file || !!refusal || !caption.trim()}>{busy ? 'Uploading…' : 'Upload'}</Button>
      <Button type="button" variant="ghost" size="sm" disabled={busy} onClick={onCancel}>Cancel</Button>
    </div>
  </form>;
}
