import { useEffect, useRef, useState, type ReactNode } from "react";
import {
  BookOpen,
  CheckCircle2,
  ExternalLink,
  FileText,
  GitBranch,
  ListChecks,
  MessageSquare,
  Scale,
} from "lucide-react";
import { DecisionBuildActions } from "../../components/DecisionBuildActions";
import { SettingsText } from "../../components/SettingsText";
import type { BuildRequest, BuildChoices, DocumentView } from "../../knowledge-types";
import { ApiError, operationId, post, request } from "../../api";
import { userMessage } from "../../api-errors.mjs";
import { Button } from "../../components/ui/button";
import {
  isSafeCardUrl,
  type InlineCard as Descriptor,
  type InlineCardLink,
  type InlineCardStatus,
} from "../../agent-events";
import { LinkCard } from "../InlineCard";

function safeUrl(value: unknown): string | undefined {
  if (typeof value !== "string") return undefined;
  const trimmed = value.trim();
  return isSafeCardUrl(trimmed) ? trimmed : undefined;
}

/** Studio Web Chief runs inside Hamster itself, so generic "Open in Hamster" links back to
 * the same app are omitted while entity-specific links use an in-app label. External MCP
 * Apps and Slack surfaces keep "Open in Hamster" from the shared server descriptor. */
export const STUDIO_WEB_CARD_SURFACE = {
  showOpenInHamster: false,
} as const;

const THREADS_SCROLL_THRESHOLD = 6;

function safeLink(link?: InlineCardLink): InlineCardLink | undefined {
  if (!link) return undefined;
  const url = safeUrl(link.url);
  if (!url) return undefined;
  return { url, label: link.label?.trim() || "Open in Hamster" };
}

function collectionCardLink(link?: InlineCardLink): InlineCardLink | undefined {
  return STUDIO_WEB_CARD_SURFACE.showOpenInHamster ? safeLink(link) : undefined;
}

function entityCardLink(link: InlineCardLink | undefined, inAppLabel: string): InlineCardLink | undefined {
  const safe = safeLink(link);
  if (!safe) return undefined;
  if (!STUDIO_WEB_CARD_SURFACE.showOpenInHamster && safe.label.toLowerCase() === "open in hamster") {
    return { url: safe.url, label: inAppLabel };
  }
  return safe;
}

function textOf(value: unknown): string | undefined {
  return typeof value === "string" && value.trim() ? value.trim() : undefined;
}

function toneClasses(tone?: string): string {
  switch ((tone ?? "").toLowerCase()) {
    case "attention":
    case "proposed":
    case "pending":
    case "waiting":
      return "border-amber-500/30 bg-amber-500/10 text-amber-700 dark:text-amber-300";
    case "success":
    case "accepted":
    case "approved":
    case "done":
    case "completed":
    case "published":
    case "sent":
      return "border-emerald-500/30 bg-emerald-500/10 text-emerald-700 dark:text-emerald-300";
    case "danger":
    case "rejected":
    case "failed":
      return "border-destructive/30 bg-destructive/10 text-destructive";
    case "info":
    case "active":
    case "running":
    case "in_progress":
      return "border-primary/30 bg-primary/10 text-primary";
    default:
      return "border-border bg-muted text-muted-foreground";
  }
}

function StatusBadge({ label, tone }: { label: string; tone?: string }) {
  return (
    <span
      className={`inline-flex shrink-0 items-center rounded-full border px-2 py-0.5 text-xs font-medium leading-4 ${toneClasses(tone ?? label)}`}
    >
      {label}
    </span>
  );
}

function ActionLink({ link, secondary = false }: { link: InlineCardLink; secondary?: boolean }) {
  const isExternal = link.url.startsWith("https://") || link.url.startsWith("http://");
  return (
    <a
      href={link.url}
      target={isExternal ? "_blank" : undefined}
      rel={isExternal ? "noopener noreferrer" : undefined}
      className={
        secondary
          ? "inline-flex shrink-0 cursor-pointer items-center gap-1 rounded-full border border-border bg-background px-2.5 py-1 text-xs font-medium text-foreground transition-colors hover:bg-muted focus-visible:outline-none focus-visible:ring-2 focus-visible:ring-ring"
          : "inline-flex shrink-0 cursor-pointer items-center gap-1.5 rounded-full border border-border bg-secondary px-2.5 py-1 text-xs font-medium text-secondary-foreground transition-colors hover:bg-secondary/80 focus-visible:outline-none focus-visible:ring-2 focus-visible:ring-ring"
      }
    >
      <span>{link.label}</span>
      <ExternalLink className="size-3 shrink-0" aria-hidden />
    </a>
  );
}

function CardShell({
  kind,
  icon,
  title,
  status,
  headerActions,
  link,
  extraLink,
  children,
}: {
  kind: string;
  icon: ReactNode;
  title: string;
  status?: InlineCardStatus;
  headerActions?: ReactNode;
  link?: InlineCardLink;
  extraLink?: InlineCardLink;
  children?: ReactNode;
}) {
  return (
    <div
      data-chief-inline-card={kind}
      className="mt-2 overflow-hidden rounded-xl border border-border bg-card text-sm text-card-foreground"
    >
      <div className="flex flex-wrap items-center justify-between gap-2 px-3.5 py-2.5">
        <div className="flex min-w-0 flex-1 basis-48 items-center gap-2">
          <span className="inline-flex size-6 shrink-0 items-center justify-center rounded-md bg-muted text-muted-foreground">
            {icon}
          </span>
          <span className="truncate font-medium text-foreground">{title}</span>
          {status?.label && <StatusBadge label={status.label} tone={status.tone} />}
        </div>
        {(headerActions || extraLink || link) && (
          <div className="flex flex-wrap items-center gap-1.5">
            {headerActions}
            {extraLink && <ActionLink link={extraLink} secondary />}
            {link && <ActionLink link={link} />}
          </div>
        )}
      </div>
      {children && <div className="border-t border-border/70 px-3.5 py-2.5">{children}</div>}
    </div>
  );
}

function RowLink({
  title,
  subtitle,
  badge,
  badgeTone,
  url,
}: {
  title: string;
  subtitle?: string;
  badge?: string;
  badgeTone?: string;
  url?: string;
}) {
  const isExternal = !!url && (url.startsWith("https://") || url.startsWith("http://"));
  const content = (
    <>
      <div className="min-w-0 flex-1">
        <div className="truncate text-xs font-medium text-foreground">{title}</div>
        {subtitle && <div className="truncate text-xs text-muted-foreground">{subtitle}</div>}
      </div>
      {badge && <StatusBadge label={badge} tone={badgeTone} />}
    </>
  );

  if (url) {
    return (
      <a
        href={url}
        target={isExternal ? "_blank" : undefined}
        rel={isExternal ? "noopener noreferrer" : undefined}
        className="flex cursor-pointer items-center justify-between gap-2 rounded-lg px-2 py-1.5 transition-colors hover:bg-muted/60 focus-visible:outline-none focus-visible:ring-2 focus-visible:ring-ring"
      >
        {content}
      </a>
    );
  }

  return <div className="flex items-center justify-between gap-2 rounded-lg px-2 py-1.5">{content}</div>;
}

export function DecisionsCard({ card }: { card: Descriptor }) {
  const link = collectionCardLink(card.link);
  const rawItems = Array.isArray(card.data?.items) ? card.data.items : null;
  if (!rawItems && !card.summary) return <LinkCard card={card} />;
  const items = (rawItems ?? [])
    .filter((item): item is Record<string, unknown> => !!item && typeof item === "object")
    .slice(0, 6);

  return (
    <CardShell
      kind="decisions"
      icon={<Scale className="size-3.5" aria-hidden />}
      title={card.title?.trim() || "Decisions"}
      status={card.status}
      link={link}
    >
      {items.length > 0 ? (
        <div className="-mx-2 space-y-0.5">
          {items.map((item, idx) => {
            const title = textOf(item.title) ?? "Untitled decision";
            const standing = textOf(item.standing) ?? "proposed";
            const group = textOf(item.group);
            const subtitle =
              group === "mine"
                ? "Waiting on you"
                : group === "waitingOnOthers"
                  ? "Waiting on teammates"
                  : group === "recent"
                    ? "Recent"
                    : undefined;
            return (
              <RowLink
                key={textOf(item.id) ?? `${idx}`}
                title={title}
                subtitle={subtitle}
                badge={standing}
                badgeTone={standing}
                url={safeUrl(item.studioUrl)}
              />
            );
          })}
        </div>
      ) : (
        card.summary && <p className="text-xs text-muted-foreground">{card.summary}</p>
      )}
    </CardShell>
  );
}

type DecisionActionTarget = {
  documentId: string;
  revision: string;
  label: string;
};

function decisionActionTarget(
  card: Descriptor,
  actionName: "accept" | "reject",
): DecisionActionTarget | undefined {
  const match = (card.actions ?? []).find(
    (action) =>
      action.allowed === true &&
      action.operation === "knowledge.decide" &&
      (action.id === actionName || action.arguments?.action === actionName),
  );
  if (!match) return undefined;
  const documentId = textOf(match.arguments?.documentId);
  const revision = textOf(match.arguments?.revision);
  if (!documentId || !revision) return undefined;
  return {
    documentId,
    revision,
    label: match.label?.trim() || (actionName === "accept" ? "Accept" : "Reject"),
  };
}

export function DecisionCard({ card, projectId }: { card: Descriptor; projectId?: string }) {
  const link = entityCardLink(card.link, "Open decision");
  const standing = textOf(card.data?.standing);
  const rationale = textOf(card.data?.rationale) ?? card.summary?.trim();
  const path = textOf(card.data?.path);

  const acceptTarget = decisionActionTarget(card, "accept");
  const rejectTarget = decisionActionTarget(card, "reject");
  const targetKey = `${acceptTarget?.documentId ?? rejectTarget?.documentId ?? ""}:${acceptTarget?.revision ?? rejectTarget?.revision ?? ""}`;

  const [busyAction, setBusyAction] = useState<"accept" | "reject" | null>(null);
  const [settled, setSettled] = useState<"accepted" | "rejected" | null>(null);
  const [stale, setStale] = useState(false);
  const [confirmingReject, setConfirmingReject] = useState(false);
  const [error, setError] = useState("");
  const pendingOp = useRef<{ key: string; id: string } | null>(null);
  const mounted = useRef(true);

  useEffect(() => {
    mounted.current = true;
    return () => {
      mounted.current = false;
    };
  }, []);

  useEffect(() => {
    setBusyAction(null);
    setSettled(null);
    setStale(false);
    setConfirmingReject(false);
    setError("");
    pendingOp.current = null;
  }, [targetKey]);

  const isProposed =
    standing?.toLowerCase() === "proposed" ||
    (!standing && card.status?.label?.toLowerCase() === "proposed");
  const effectiveProjectId = textOf(card.projectId) ?? textOf(card.data?.projectId) ?? textOf(projectId);
  const projectName = textOf(card.data?.projectName);
  const showProjectBadge = !!projectName && (!projectId || effectiveProjectId !== projectId);
  const canAct =
    isProposed &&
    !settled &&
    !stale &&
    !!effectiveProjectId &&
    (!!acceptTarget || !!rejectTarget);

  const [buildStatus, setBuildStatus] = useState("");
  const [choices, setChoices] = useState<BuildChoices | null>(null);
  const documentId = acceptTarget?.documentId;
  useEffect(() => {
    setChoices(null);
    if (!canAct || !documentId || !effectiveProjectId) return;
    setBuildStatus("");
    const controller = new AbortController();
    void request<DocumentView>(
      `/api/v1/projects/${encodeURIComponent(effectiveProjectId)}/knowledge/documents/${encodeURIComponent(documentId)}`,
      { signal: controller.signal },
    ).then(view => {
      if (!controller.signal.aborted && view.document.standing === "proposed" && !view.pending)
        setChoices(view.build ?? null);
    }).catch(() => {});
    return () => controller.abort();
  }, [canAct, documentId, effectiveProjectId, targetKey]);

  if (!card.title && !rationale && !standing) return <LinkCard card={card} />;

  const status: InlineCardStatus | undefined =
    settled === "accepted"
      ? { label: "Accepted", tone: "success" }
      : settled === "rejected"
        ? { label: "Rejected", tone: "danger" }
        : card.status ?? (standing ? { label: standing, tone: standing } : undefined);

  async function submitDecision(action: "accept" | "reject", build?: BuildRequest) {
    const target = action === "accept" ? acceptTarget : rejectTarget;
    if (!effectiveProjectId || !target || busyAction || settled || stale) return;
    const opKey = `${target.documentId}:${target.revision}:${action}:${build?.destination ?? ""}`;
    if (pendingOp.current?.key !== opKey) {
      pendingOp.current = { key: opKey, id: operationId() };
    }
    const opId = pendingOp.current.id;
    setBusyAction(action);
    setError("");
    try {
      const response = await post<{ revision: string | null; action?: string; buildStatus?: string }>(
        `/api/v1/projects/${encodeURIComponent(effectiveProjectId)}/knowledge/decisions`,
        {
          operationId: opId,
          fileId: target.documentId,
          revision: target.revision,
          action,
          rationale: "",
          build,
        },
      );
      if (!mounted.current) return;
      pendingOp.current = null;
      setConfirmingReject(false);
      setBuildStatus(response?.buildStatus ?? "");
      const recorded = response?.action?.toLowerCase();
      setSettled(recorded === "reject" || action === "reject" ? "rejected" : "accepted");
    } catch (failure) {
      if (!mounted.current) return;
      if (failure instanceof ApiError && failure.status === 409) {
        pendingOp.current = null;
        setStale(true);
        setConfirmingReject(false);
        setError(
          "This proposal changed or was already decided. Open it in Hamster to review the latest version.",
        );
      } else {
        if (failure instanceof ApiError && failure.status >= 400 && failure.status < 500) {
          pendingOp.current = null;
        }
        setError(
          userMessage(
            failure,
            "Could not record your decision. Try again or open it in Hamster.",
          ),
        );
      }
    } finally {
      if (mounted.current) setBusyAction(null);
    }
  }

  const headerActions = canAct ? (
    <>
      {acceptTarget && (
        <Button
          type="button"
          size="sm"
          className="h-7 rounded-full px-2.5 text-xs"
          disabled={busyAction !== null}
          onClick={() => void submitDecision("accept")}
        >
          {busyAction === "accept" ? "Accepting…" : acceptTarget.label}
        </Button>
      )}
      {rejectTarget && (
        <Button
          type="button"
          size="sm"
          variant="outline"
          className="h-7 rounded-full px-2.5 text-xs"
          disabled={busyAction !== null}
          onClick={() => {
            setError("");
            setConfirmingReject((open) => !open);
          }}
        >
          {busyAction === "reject" ? "Rejecting…" : rejectTarget.label}
        </Button>
      )}
    </>
  ) : undefined;

  return (
    <CardShell
      kind="decision"
      icon={<Scale className="size-3.5" aria-hidden />}
      title={card.title?.trim() || textOf(card.data?.title) || "Decision"}
      status={status}
      headerActions={headerActions}
      link={link}
    >
      <div className="space-y-2">
        {showProjectBadge && (
          <div className="text-xs font-medium text-muted-foreground">[{projectName}]</div>
        )}
        {rationale && <p className="text-xs leading-relaxed text-muted-foreground">{rationale}</p>}
        {canAct && choices && !confirmingReject &&
          <DecisionBuildActions choices={choices} disabled={busyAction !== null} onBuild={build => void submitDecision("accept", build)} />}
        {buildStatus && <p className="text-xs text-muted-foreground" role="status">{buildStatus}</p>}
        {confirmingReject && canAct && rejectTarget && (
          <form
            className="flex flex-wrap items-center gap-2 rounded-lg border border-border/70 bg-muted/40 p-2"
            onSubmit={(event) => {
              event.preventDefault();
              void submitDecision("reject");
            }}
          >
            <div className="flex shrink-0 items-center gap-1.5">
              <Button
                type="submit"
                size="sm"
                variant="destructive"
                className="h-7 rounded-full px-2.5 text-xs"
                disabled={busyAction !== null}
              >
                {busyAction === "reject" ? "Rejecting…" : "Confirm reject"}
              </Button>
              <Button
                type="button"
                size="sm"
                variant="ghost"
                className="h-7 rounded-full px-2 text-xs"
                disabled={busyAction !== null}
                onClick={() => setConfirmingReject(false)}
              >
                Cancel
              </Button>
            </div>
          </form>
        )}
        {error && (
          <p role="alert" className="text-xs text-destructive">
            {error}
          </p>
        )}
        {settled && (
          <p role="status" className="text-xs text-muted-foreground">
            {settled === "accepted" ? "Decision accepted." : "Decision rejected."}
          </p>
        )}
        {path && (
          <div className="pt-0.5 text-xs text-muted-foreground">
            <span className="block truncate font-mono">{path}</span>
          </div>
        )}
      </div>
    </CardShell>
  );
}

export function ThreadsCard({ card }: { card: Descriptor }) {
  const link = collectionCardLink(card.link);
  const rawItems = Array.isArray(card.data?.items) ? card.data.items : null;
  if (!rawItems && !card.summary) return <LinkCard card={card} />;
  const items = (rawItems ?? []).filter(
    (item): item is Record<string, unknown> => !!item && typeof item === "object",
  );
  const total =
    typeof card.data?.total === "number" && Number.isFinite(card.data.total)
      ? Math.max(card.data.total, items.length)
      : items.length;
  const truncated = card.data?.truncated === true;
  const scrollable = items.length > THREADS_SCROLL_THRESHOLD;
  const footerText =
    total > items.length
      ? scrollable
        ? `Showing ${items.length} of ${total} threads · Scroll to browse`
        : `Showing ${items.length} of ${total} threads`
      : truncated
        ? scrollable
          ? `Showing latest ${items.length} threads · Scroll to browse`
          : `Showing latest ${items.length} threads`
        : scrollable
          ? `${items.length} threads · Scroll to browse`
          : undefined;

  return (
    <CardShell
      kind="threads"
      icon={<ListChecks className="size-3.5" aria-hidden />}
      title={card.title?.trim() || "Threads"}
      status={card.status}
      link={link}
    >
      {items.length > 0 ? (
        <>
          <div
            data-threads-card-list
            data-threads-card-scrollable={scrollable ? "true" : undefined}
            className={
              scrollable
                ? "-mx-2 max-h-72 space-y-0.5 overflow-y-auto overscroll-contain pr-1"
                : "-mx-2 space-y-0.5"
            }
          >
            {items.map((item, idx) => {
              const title = textOf(item.title) ?? "Untitled thread";
              const state = textOf(item.state) ?? "active";
              const phase = textOf(item.phase);
              return (
                <RowLink
                  key={textOf(item.id) ?? `${idx}`}
                  title={title}
                  subtitle={phase && phase !== state ? phase : undefined}
                  badge={state}
                  badgeTone={state}
                  url={safeUrl(item.studioUrl)}
                />
              );
            })}
          </div>
          {footerText && (
            <div
              data-threads-card-footer
              className="mt-2 border-t border-border/60 pt-2 text-xs text-muted-foreground"
            >
              {footerText}
            </div>
          )}
        </>
      ) : (
        card.summary && <p className="text-xs text-muted-foreground">{card.summary}</p>
      )}
    </CardShell>
  );
}

export function ThreadCard({ card }: { card: Descriptor }) {
  const link = entityCardLink(card.link, "Open thread");
  const state = textOf(card.data?.state);
  const progress = textOf(card.data?.progress) ?? card.summary?.trim();
  const phase = textOf(card.data?.phase);
  const changeUrl = safeUrl(card.data?.changeUrl);
  if (!card.title && !progress && !state) return <LinkCard card={card} />;

  const status = card.status ?? (state ? { label: state, tone: state } : undefined);
  const extraLink = changeUrl ? { url: changeUrl, label: "Review change" } : undefined;
  const projectName = textOf(card.data?.projectName);

  return (
    <CardShell
      kind="thread"
      icon={<GitBranch className="size-3.5" aria-hidden />}
      title={card.title?.trim() || textOf(card.data?.title) || "Thread"}
      status={status}
      link={link}
      extraLink={extraLink}
    >
      <div className="space-y-1">
        {projectName && (
          <div className="text-xs font-medium text-muted-foreground">[{projectName}]</div>
        )}
        {progress && <p className="text-xs leading-relaxed text-muted-foreground"><SettingsText text={progress} /></p>}
        {phase && phase !== state && (
          <div className="text-xs text-muted-foreground">Stage: {phase}</div>
        )}
      </div>
    </CardShell>
  );
}

export function GuidanceCard({ card }: { card: Descriptor }) {
  const link = collectionCardLink(card.link);
  const decisions = Array.isArray(card.data?.decisions)
    ? card.data.decisions.filter((d): d is Record<string, unknown> => !!d && typeof d === "object").slice(0, 5)
    : [];
  const methods = Array.isArray(card.data?.methods)
    ? card.data.methods.filter((m): m is Record<string, unknown> => !!m && typeof m === "object").slice(0, 5)
    : [];
  if (decisions.length === 0 && methods.length === 0 && !card.summary) {
    return <LinkCard card={card} />;
  }

  return (
    <CardShell
      kind="guidance"
      icon={<BookOpen className="size-3.5" aria-hidden />}
      title={card.title?.trim() || "Project guidance"}
      status={card.status}
      link={link}
    >
      {decisions.length > 0 || methods.length > 0 ? (
        <div className="-mx-2 space-y-0.5">
          {decisions.map((item, idx) => (
            <RowLink
              key={textOf(item.id) ?? `d-${idx}`}
              title={textOf(item.title) ?? "Decision"}
              subtitle={textOf(item.why)}
              badge="Decision"
              badgeTone="info"
              url={safeUrl(item.studioUrl)}
            />
          ))}
          {methods.map((item, idx) => (
            <RowLink
              key={textOf(item.id) ?? `m-${idx}`}
              title={textOf(item.title) ?? "Method"}
              subtitle={textOf(item.why)}
              badge="Method"
              badgeTone="neutral"
              url={safeUrl(item.studioUrl)}
            />
          ))}
        </div>
      ) : (
        card.summary && <p className="text-xs text-muted-foreground">{card.summary}</p>
      )}
    </CardShell>
  );
}

export function CaptureCard({ card }: { card: Descriptor }) {
  const changed = Array.isArray(card.data?.changed)
    ? card.data.changed.filter((c): c is Record<string, unknown> => !!c && typeof c === "object").slice(0, 5)
    : [];
  const link = changed.length > 0 ? collectionCardLink(card.link) : entityCardLink(card.link, "Open document");
  if (changed.length === 0 && !card.summary) return <LinkCard card={card} />;

  return (
    <CardShell
      kind="capture"
      icon={<CheckCircle2 className="size-3.5" aria-hidden />}
      title={card.title?.trim() || "Captured in Knowledge"}
      status={card.status}
      link={link}
    >
      {changed.length > 0 ? (
        <div className="-mx-2 space-y-0.5">
          {changed.map((item, idx) => (
            <RowLink
              key={textOf(item.id) ?? `c-${idx}`}
              title={textOf(item.title) ?? textOf(item.path) ?? "Document"}
              subtitle={textOf(item.path) && textOf(item.title) !== textOf(item.path) ? textOf(item.path) : undefined}
              url={safeUrl(item.studioUrl)}
            />
          ))}
        </div>
      ) : (
        card.summary && <p className="text-xs text-muted-foreground">{card.summary}</p>
      )}
    </CardShell>
  );
}

export function MessageCard({ card }: { card: Descriptor }) {
  const rawLink = safeLink(card.link);
  const isGenericMessagesLink = !!rawLink && rawLink.url.endsWith("/#messages");
  const link = isGenericMessagesLink
    ? collectionCardLink(card.link)
    : entityCardLink(card.link, "Open thread");
  const body = textOf(card.data?.body) ?? card.summary?.trim();
  const recipient = textOf(card.data?.recipient);
  if (!body && !recipient) return <LinkCard card={card} />;

  return (
    <CardShell
      kind="message"
      icon={recipient ? <MessageSquare className="size-3.5" aria-hidden /> : <FileText className="size-3.5" aria-hidden />}
      title={card.title?.trim() || "Teammate message"}
      status={card.status}
      link={link}
    >
      <div className="space-y-1">
        {recipient && <div className="text-xs font-medium text-foreground">{recipient}</div>}
        {body && <p className="text-xs leading-relaxed text-muted-foreground">{body}</p>}
      </div>
    </CardShell>
  );
}
