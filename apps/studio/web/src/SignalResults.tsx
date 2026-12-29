import { useId, type ReactNode } from "react";
import { EmptyList } from "./components/EmptyList";
import { BusyLabel } from "./components/BusyLabel";
import { LoadingPulse } from "./components/LoadingPulse";
import { Button } from "./components/ui/button";
import { TableTitle, TableTitleText } from "./components/ui/table";

export function SignalResults({ loading, error, refresh, empty, emptyAction, children }: {
  loading: boolean;
  error: string;
  refresh: () => void;
  empty?: ReactNode;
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

export function SignalMore({ hasMore, loadingMore, moreError, next, inlineError }: {
  hasMore: boolean;
  loadingMore: boolean;
  moreError: string;
  next: () => Promise<void>;
  inlineError?: boolean;
}) {
  if (!hasMore) return null;
  return <>
    {inlineError && moreError && <EmptyList role="alert" message={moreError} />}
    <div className="signal-more">
      <Button size="sm" variant="outline" disabled={loadingMore} focusableWhenDisabled={inlineError}
        onClick={() => void next()}>
        <BusyLabel busy={loadingMore} busyLabel="Loading…">{moreError ? "Retry" : "Load more"}</BusyLabel>
      </Button>
    </div>
  </>;
}

export function SignalRowTitle({ title, displayTitle = title, detail, selected, onOpen, mobile }: {
  title: string;
  displayTitle?: string;
  detail?: string;
  selected: boolean;
  onOpen: () => void;
  mobile?: ReactNode;
}) {
  const time = useId();
  return <TableTitle className="signal-row-title h-auto whitespace-normal" onClick={onOpen} title={title}
    aria-label={`Open ${title}`} aria-describedby={mobile ? time : undefined} aria-current={selected ? "true" : undefined}>
    <span>
      <strong><TableTitleText className="wrap-anywhere">{displayTitle}</TableTitleText></strong>
      {detail && <span>{detail}</span>}
      {mobile && <span id={time} className="contents"><span className="signal-mobile-time">{mobile}</span></span>}
    </span>
  </TableTitle>;
}
