export function BusyLabel({ busy, children, busyLabel }: { busy: boolean; children: string; busyLabel: string }) {
  if (!busy) return children;
  return <span className="inline-grid place-items-center">
    <span aria-hidden className="invisible col-start-1 row-start-1">{children}</span>
    <span className="col-start-1 row-start-1">{busyLabel}</span>
  </span>;
}
