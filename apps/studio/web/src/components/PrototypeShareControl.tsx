import { useEffect, useId, useState } from "react";
import { Ban, Link2, Share2 } from "lucide-react";
import { request } from "../api";
import { userMessage } from "../api-errors.mjs";
import { runAction } from "../run-action";
import { CopyValue } from "./CopyValue";
import { DividedList } from "./DividedList";
import { LoadingPulse } from "./LoadingPulse";
import { Badge } from "./ui/badge";
import { Button } from "./ui/button";
import {
  Dialog,
  DialogContent,
  DialogDescription,
  DialogHeader,
  DialogTitle,
} from "./ui/dialog";
import { Input } from "./ui/input";
import { toast } from "./ui/sonner";

type ShareLinkItem = {
  id: string;
  mediaId: string;
  url: string;
  createdBy: string;
  createdAt: string;
  expiresAt: string;
  revokedAt: string | null;
  revokedBy: string | null;
  active: boolean;
};

type ShareLinksResponse = {
  mediaId: string;
  orgEnabled: boolean;
  canCreate: boolean;
  canRevoke: boolean;
  defaultTtlDays: number;
  minTtlDays: number;
  maxTtlDays: number;
  links: ShareLinkItem[];
};

const TTL_PRESETS = [7, 14, 30] as const;

function formatDate(iso: string): string {
  const parsed = new Date(iso);
  if (Number.isNaN(parsed.getTime())) return iso;
  return parsed.toLocaleDateString(undefined, {
    month: "short",
    day: "numeric",
    year: "numeric",
  });
}

export function PrototypeShareControl({
  mediaId,
  caption,
}: {
  mediaId: string;
  caption: string;
}) {
  const ttlInputId = useId();
  const [open, setOpen] = useState(false);
  const [loading, setLoading] = useState(false);
  const [busy, setBusy] = useState(false);
  const [revokingId, setRevokingId] = useState<string | null>(null);
  const [error, setError] = useState("");
  const [ttlDays, setTtlDays] = useState(7);
  const [data, setData] = useState<ShareLinksResponse | null>(null);

  const base = `/api/v1/media/${encodeURIComponent(mediaId)}/share-links`;

  async function load(signal?: AbortSignal) {
    setLoading(true);
    setError("");
    try {
      const response = await request<ShareLinksResponse>(base, { signal });
      if (!signal?.aborted) {
        setData(response);
      }
    } catch (failure) {
      if (!signal?.aborted) {
        setError(
          userMessage(
            failure,
            "Share links could not be loaded. Only the prototype creator or an organization admin can manage external links.",
          ),
        );
      }
    } finally {
      if (!signal?.aborted) setLoading(false);
    }
  }

  useEffect(() => {
    if (!open) return;
    const controller = new AbortController();
    void load(controller.signal);
    return () => controller.abort();
  }, [open, mediaId]);

  async function createLink() {
    if (busy) return;
    const bounded = Math.max(1, Math.min(30, Math.round(ttlDays)));
    setBusy(true);
    setError("");
    try {
      const outcome = await runAction(
        async () => {
          const created = await request<ShareLinkItem>(base, {
            method: "POST",
            body: JSON.stringify({ ttlDays: bounded }),
          });
          setData((prev) =>
            prev
              ? { ...prev, links: [created, ...prev.links] }
              : prev,
          );
        },
        {
          toastId: `prototype-share:create:${mediaId}`,
          onFormError: setError,
        },
      );
      if (outcome === "ok") {
        toast.success(
          `External share link created (${bounded} ${bounded === 1 ? "day" : "days"}).`,
          { id: `prototype-share:create:${mediaId}` },
        );
      }
    } finally {
      setBusy(false);
    }
  }

  async function revokeLink(linkId: string) {
    if (revokingId) return;
    setRevokingId(linkId);
    setError("");
    try {
      const outcome = await runAction(
        async () => {
          const updated = await request<ShareLinkItem>(
            `${base}/${encodeURIComponent(linkId)}`,
            { method: "DELETE" },
          );
          setData((prev) =>
            prev
              ? {
                  ...prev,
                  links: prev.links.map((item) =>
                    item.id === linkId ? updated : item,
                  ),
                }
              : prev,
          );
        },
        {
          toastId: `prototype-share:revoke:${linkId}`,
          onFormError: setError,
        },
      );
      if (outcome === "ok") {
        toast.success("External share link revoked.", {
          id: `prototype-share:revoke:${linkId}`,
        });
      }
    } finally {
      setRevokingId(null);
    }
  }

  const activeLinks = (data?.links ?? []).filter((link) => link.active);
  const inactiveLinks = (data?.links ?? []).filter((link) => !link.active);

  return (
    <>
      <Button
        type="button"
        variant="ghost"
        size="xs"
        className="h-6 gap-1 px-1.5 text-muted-foreground hover:text-foreground"
        aria-label={`Share ${caption}`}
        onClick={() => setOpen(true)}
      >
        <Share2 size={12} aria-hidden="true" />
        <span>Share</span>
      </Button>

      <Dialog open={open} onOpenChange={setOpen}>
        <DialogContent className="sm:max-w-lg">
          <DialogHeader>
            <DialogTitle className="flex items-center gap-2 text-base font-semibold">
              <Link2 size={16} aria-hidden="true" />
              <span>Share prototype externally</span>
            </DialogTitle>
            <DialogDescription className="text-xs text-muted-foreground">
              {caption} — Default prototype links stay private to your workspace. External share links open only this isolated prototype with no account required until they expire or are revoked.
            </DialogDescription>
          </DialogHeader>

          <div className="grid gap-4">
            {loading && !data && <LoadingPulse label="Loading share links…" />}
            {error && (
              <p role="alert" className="m-0 text-sm text-destructive">
                {error}
              </p>
            )}

            {data && !data.orgEnabled && (
              <div
                role="status"
                className="rounded-lg border bg-surface-subtle p-3 text-sm text-muted-foreground"
              >
                External prototype share links are disabled for this organization. Ask an organization admin to enable them in{" "}
                <a
                  href="#settings/organization-agents"
                  className="rounded-sm font-medium text-foreground underline underline-offset-2 hover:text-primary focus-visible:outline-none focus-visible:ring-2 focus-visible:ring-ring focus-visible:ring-offset-2"
                  onClick={() => setOpen(false)}
                >
                  Settings → Organization → Agents
                </a>
                .
              </div>
            )}

            {data?.canCreate && (
              <div className="grid gap-3 rounded-lg border bg-surface-subtle p-3">
                <div className="flex flex-wrap items-center justify-between gap-2">
                  <label
                    htmlFor={ttlInputId}
                    className="text-sm font-medium text-foreground"
                  >
                    Link lifetime (1–30 days)
                  </label>
                  <div className="flex items-center gap-1.5">
                    {TTL_PRESETS.map((days) => (
                      <Button
                        key={days}
                        type="button"
                        size="xs"
                        variant={ttlDays === days ? "secondary" : "ghost"}
                        disabled={busy}
                        onClick={() => setTtlDays(days)}
                      >
                        {days}d
                      </Button>
                    ))}
                    <Input
                      id={ttlInputId}
                      type="number"
                      min={1}
                      max={30}
                      value={ttlDays}
                      disabled={busy}
                      onChange={(event) => {
                        const parsed = Number.parseInt(event.target.value, 10);
                        if (!Number.isNaN(parsed)) setTtlDays(parsed);
                      }}
                      className="h-7 w-16 text-center text-xs"
                      aria-label="Custom lifetime in days"
                    />
                  </div>
                </div>
                <div className="flex justify-end">
                  <Button
                    type="button"
                    size="sm"
                    disabled={busy || ttlDays < 1 || ttlDays > 30}
                    onClick={() => void createLink()}
                  >
                    {busy ? "Creating…" : "Create external share link"}
                  </Button>
                </div>
              </div>
            )}

            {data && activeLinks.length > 0 && (
              <div className="grid gap-2">
                <h4 className="m-0 text-xs font-medium text-muted-foreground uppercase tracking-wider">
                  Active links ({activeLinks.length})
                </h4>
                <DividedList as="div" card>
                  {activeLinks.map((link) => (
                    <div
                      key={link.id}
                      className="grid min-w-0 gap-2 px-(--card-inset) py-3 text-sm"
                    >
                      <div className="flex min-w-0 items-center justify-between gap-2">
                        <div className="min-w-0 flex-1">
                          <CopyValue
                            value={link.url}
                            label="External share link"
                            toastId={`prototype-share:copy:${link.id}`}
                          />
                        </div>
                        {data.canRevoke && (
                          <Button
                            type="button"
                            variant="ghost"
                            size="xs"
                            className="shrink-0 gap-1 text-destructive hover:text-destructive"
                            disabled={revokingId === link.id}
                            onClick={() => void revokeLink(link.id)}
                          >
                            <Ban size={12} aria-hidden="true" />
                            <span>
                              {revokingId === link.id ? "Revoking…" : "Revoke"}
                            </span>
                          </Button>
                        )}
                      </div>
                      <span className="text-xs text-muted-foreground">
                        Expires {formatDate(link.expiresAt)}
                      </span>
                    </div>
                  ))}
                </DividedList>
              </div>
            )}

            {data && activeLinks.length === 0 && data.orgEnabled && (
              <p className="m-0 text-xs text-muted-foreground">
                No active external share links for this prototype.
              </p>
            )}

            {data && inactiveLinks.length > 0 && (
              <div className="grid gap-1.5">
                <h4 className="m-0 text-xs font-medium text-muted-foreground uppercase tracking-wider">
                  Revoked or expired
                </h4>
                <DividedList as="div" card>
                  {inactiveLinks.slice(0, 5).map((link) => (
                    <div
                      key={link.id}
                      className="flex items-center justify-between gap-2 px-(--card-inset) py-2 text-xs text-muted-foreground"
                    >
                      <span className="truncate font-mono">{link.id.slice(0, 8)}…</span>
                      <Badge variant="secondary">
                        {link.revokedAt ? "Revoked" : "Expired"}
                      </Badge>
                    </div>
                  ))}
                </DividedList>
              </div>
            )}
          </div>
        </DialogContent>
      </Dialog>
    </>
  );
}
