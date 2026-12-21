import { useEffect, useId, useRef, useState } from 'react';
import { ImagePlus, Play } from 'lucide-react';
import { ApiError, request } from './api';
import { userMessage } from './api-errors.mjs';
import { Button } from './components/ui/button';
import { Input } from './components/ui/input';
import { PillPicker } from './components/PillPicker';
import { ImageLightbox } from './components/ImageLightbox';
import { HtmlFrame } from './components/HtmlFrame';
import { toast } from './components/ui/sonner';
import { EVIDENCE_TYPES, captionFromFile, evidenceRows, mediaLinks, takenAt, type Evidence } from './evidence.mjs';
import { videoPreviewSrc } from './media-card.mjs';
import { SectionTitle } from './release-parts';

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
export function EvidenceSection({ orgId, projectId, target, headSha, of = 'change', onAdded, onScreenshots, asScreenshots = false }: { asScreenshots?: boolean; orgId: string; projectId: string; target: string; headSha?: string; of?: 'change' | 'build'; onAdded?: () => void; onScreenshots?: (count: number) => void }) {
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
  useEffect(() => {
    onScreenshots?.(listing?.media?.filter(item => item.media.kind === 'image' && headSha && item.attachment.headSha && !takenAt(item.attachment, headSha)).length ?? 0);
    return () => onScreenshots?.(0);
  }, [listing, onScreenshots, headSha]);
  if (!listing && !error) return null;
  const framed = asScreenshots || !!onScreenshots;
  return <EvidenceView framed={framed} screenshots={framed && !!listing?.media?.length && listing.media.every(item => item.media.kind === 'image')} listing={listing ?? { media: [], canAdd: false }} error={error} headSha={headSha} of={of} onAdd={async (file, caption, side) => {
    await addEvidence(orgId, projectId, target, file, caption, side);
    setCycle(value => value + 1);
    onAdded?.();
    toast.success('Evidence added.', { id: 'evidence:add' });
  }} />;
}

/**
 * The Evidence section as loaded: its images and videos, a before and an after side by side, each labelled "taken
 * at" when it was attached at an older head than `headSha`, and Add evidence for a member who may add.
 * `linksFor` names each item's file and still (the session routes by default).
 */
export function EvidenceView({ listing, error = '', headSha, of = 'change', onAdd, screenshots, framed = false, adding: startAdding = false, linksFor = mediaLinks }: {
  listing: Listing; error?: string; headSha?: string; of?: 'change' | 'build'; onAdd: (file: File, caption: string, side: string) => Promise<void>;
  screenshots?: boolean; framed?: boolean; adding?: boolean; linksFor?: (media: Evidence['media']) => { src: string; still: string | null };
}) {
  const [adding, setAdding] = useState(startAdding);
  const [open, setOpen] = useState<{ src: string; name: string; kind?: 'image' | 'html' } | null>(null);
  if (!listing.media.length && !listing.canAdd && !error) return null;
  const rows = evidenceRows(listing.media);
  const older = screenshots && listing.media.find(item => takenAt(item.attachment, headSha));
  const previous = older && takenAt(older.attachment, headSha);
  const current = screenshots && headSha && !previous && listing.media.every(item => item.attachment.headSha);
  const strip = framed && screenshots && listing.media.length === 3;
  return <section aria-label="Evidence"
    className={framed ? '@container grid min-w-0 gap-3 rounded-xl border p-3' : 'grid min-w-0 gap-3'}>
    <header className="flex flex-wrap items-center justify-between gap-3">
      <SectionTitle>{screenshots ? 'Screenshots' : 'Evidence'}</SectionTitle>
      {current && <span className="text-xs text-muted-foreground">Attached to this revision</span>}
      {screenshots && previous && <span className="text-xs text-warning">Out of date</span>}
      {listing.canAdd && !adding && <Button variant="outline" size="sm" onClick={() => setAdding(true)}><ImagePlus />Add evidence</Button>}
    </header>
    {previous && headSha && <p className="text-xs text-muted-foreground">Result is for {previous}. Latest is {headSha.slice(0, 7)}.</p>}
    {error && <p role="alert" className="text-sm text-destructive">{error}</p>}
    {adding && <AddEvidence onCancel={() => setAdding(false)} onAdd={async (file, caption, side) => { await onAdd(file, caption, side); setAdding(false); }} />}
    {!listing.media.length && !adding && !error && <p className="m-0 text-sm text-muted-foreground">{of === 'build' ? 'No evidence yet. Add a screenshot or a short recording of this build working.' : 'No evidence yet. Add a screenshot or a short recording of the change working.'}</p>}
    <div className={strip ? 'grid grid-cols-2 items-start gap-3 @md:grid-cols-3' : 'contents'}>
    {rows.map(row => <div key={row[0].attachment.id} data-pair={row.length > 1 || undefined} className={strip ? 'contents' : `grid items-start gap-3 ${screenshots ? 'grid-cols-2' : row.length > 1 ? 'grid-cols-2 sm:grid-cols-[repeat(2,minmax(0,--spacing(80)))]' : 'grid-cols-[minmax(0,--spacing(163))]'}`}>
      {row.map(({ media, attachment }) => {
        const links = linksFor(media);
        const taken = takenAt(attachment, headSha);
        const side = attachment.side === 'before' ? 'Before' : attachment.side === 'after' ? 'After' : '';
        const imageName = screenshots && side ? `${side} · ${media.caption}` : media.caption;
        return <figure key={attachment.id} className="m-0 flex min-w-0 flex-col gap-1.5">
          {media.kind === 'html'
            ? <HtmlFrame src={links.src} title={media.caption} onExpand={() => setOpen({ src: links.src, name: media.caption, kind: 'html' })} />
            : media.kind === 'video'
            ? <video controls preload="metadata" playsInline src={videoPreviewSrc(links.src, links.still)} poster={links.still ?? undefined} aria-label={media.caption} className="block max-h-100 w-full rounded-md border bg-muted" />
            : <button type="button" aria-label={`Open ${imageName}`} onClick={() => setOpen({ src: links.src, name: imageName })}
              onKeyDown={event => {
                // The phone drawer can still have focus while the viewer opens.
                if (event.key === 'Escape' && open) {
                  event.stopPropagation();
                  setOpen(null);
                }
              }}
              className="block w-full cursor-zoom-in overflow-hidden rounded-md border bg-muted p-0 focus-visible:outline-2 focus-visible:outline-offset-2 focus-visible:outline-stroke-strong">
              <img src={links.still ?? links.src} alt={media.caption} loading="lazy" className={screenshots ? `block aspect-8/5 w-full object-contain ${taken ? 'opacity-60' : ''}` : 'block h-auto max-h-100 w-full object-cover object-top'} />
            </button>}
          <figcaption className="flex flex-wrap items-center gap-x-2 gap-y-1.5 text-xs text-muted-foreground wrap-anywhere">
            {side && <span className="font-medium text-foreground">{side}</span>}
            {media.kind === 'video' && <Play size={12} aria-label="Video" />}
            <span dir="auto">{media.caption}</span>
            {media.kind === 'image' && !current && <span>{!attachment.headSha || !headSha ? 'Unbound' : taken ? 'Previous' : 'Current'}</span>}
            {taken && (!screenshots || taken !== previous) && <span>taken at <code title={attachment.headSha ?? undefined}>{taken}</code></span>}
          </figcaption>
        </figure>;
      })}
    </div>)}
    </div>
    <ImageLightbox image={open} onClose={() => setOpen(null)} />
  </section>;
}

const fieldClass = 'grid gap-1.5 text-sm';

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
  return <form aria-label="Add evidence" aria-describedby={failure || refusal ? failureId : undefined} className="grid max-w-160 gap-3 rounded-lg border bg-surface-panel p-3" onSubmit={event => { event.preventDefault(); void submit(); }}>
    <label className={fieldClass}><span className="text-muted-foreground">File</span>
      <Input type="file" accept={EVIDENCE_TYPES.join(',')} required disabled={busy} onChange={event => {
        const chosen = event.target.files?.[0] ?? null;
        setFile(chosen);
        if (chosen && !caption.trim()) setCaption(captionFromFile(chosen.name));
      }} /></label>
    <label className={fieldClass}><span className="text-muted-foreground">Caption</span>
      <Input value={caption} required maxLength={200} disabled={busy} placeholder="What the screenshot shows" onChange={event => setCaption(event.target.value)} /></label>
    <div className={fieldClass}><span className="text-muted-foreground">Side</span>
      <PillPicker ariaLabel="Before or after" variant="field" disabled={busy} value={side || 'none'} onChange={value => setSide(value === 'none' ? '' : value)}
        options={[{ value: 'none', label: 'Neither' }, { value: 'before', label: 'Before' }, { value: 'after', label: 'After' }]} /></div>
    {(failure || refusal) && <p id={failureId} role="alert" className="text-sm text-destructive">{failure || refusal}</p>}
    <div className="flex gap-2">
      <Button type="submit" size="sm" disabled={busy || !file || !!refusal || !caption.trim()}>{busy ? 'Uploading…' : 'Upload'}</Button>
      <Button type="button" variant="ghost" size="sm" disabled={busy} onClick={onCancel}>Cancel</Button>
    </div>
  </form>;
}
