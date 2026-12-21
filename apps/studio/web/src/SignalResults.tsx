import type { ReactNode } from "react";
import { EmptyList } from "./components/EmptyList";
import { BusyLabel } from "./components/BusyLabel";
import { LoadingPulse } from "./components/LoadingPulse";
import { Button } from "./components/ui/button";
import { TableTitle, TableTitleText } from "./components/ui/table";

export function SignalResults({ loading, error, refresh, empty, emptyAction, children }: {
  loading: boolean;
  error: string;
  refresh: () => void;
  empty?: string;
  emptyAction?: { label: string; onClick: () => void };
  children?: ReactNode;
}) {
  return <div className="signals-results" aria-busy={loading}>
    {error && <EmptyList role="alert" message={error} action={{ label: "Retry", onClick: refresh }} />}
    {loading && <LoadingPulse label="Loading…" />}
    {empty && !loading && !error && <EmptyList message={empty} action={emptyAction} />}
    {children}
  </div>;
}

export function SignalMore({ hasMore, loadingMore, moreError, next }: {
  hasMore: boolean;
  loadingMore: boolean;
  moreError: string;
  next: () => Promise<void>;
}) {
  if (!hasMore) return null;
  return <div className="signal-more">
    <Button size="sm" variant="outline" disabled={loadingMore} onClick={() => void next()}>
      <BusyLabel busy={loadingMore} busyLabel="Loading…">{moreError ? "Retry" : "Load more"}</BusyLabel>
    </Button>
  </div>;
}

export function SignalRowTitle({ title, displayTitle = title, detail, selected, onOpen, mobile }: {
  title: string;
  displayTitle?: string;
  detail?: string;
  selected: boolean;
  onOpen: () => void;
  mobile?: ReactNode;
}) {
  return <TableTitle className="signal-row-title h-auto whitespace-normal" onClick={onOpen} title={title}
    aria-label={`Open ${title}`} aria-current={selected ? "true" : undefined}>
    <span>
      <strong><TableTitleText className="wrap-anywhere">{displayTitle}</TableTitleText></strong>
      {detail && <span>{detail}</span>}
      {mobile && <span className="signal-mobile-time">{mobile}</span>}
    </span>
  </TableTitle>;
}
