// Adapted from Studio packages/ui/src/shadcn/table.tsx.
import * as React from 'react';

import { cn } from 'cn';

/** The table's own box scrolls sideways when it is wider than its column. Inside a scroll region (`data-scroll-region`,
 * as `ListPanel` content is) it does not scroll at all: the region scrolls it, and the header row stays at the
 * region's top while the rows scroll under it. */
const Table: React.FC<React.HTMLAttributes<HTMLTableElement> & { surface?: 'plain' | 'filled' }> = ({
  className,
  surface = 'filled',
  ...props
}) => (
  <div
    data-surface={surface}
    className={cn(
      'relative flex flex-1 flex-col overflow-auto rounded-lg in-data-scroll-region:overflow-visible',
      surface === 'filled' && 'bg-background',
    )}
  >
    <table
      className={cn('w-full caption-bottom text-sm', className)}
      {...props}
    />
  </div>
);

/** Sticky at the top of the nearest scroll region, on the table's own surface. Its bottom rule is drawn by each cell,
 * because a collapsed row border stays behind when the header row sticks. */
const TableHeader: React.FC<React.HTMLAttributes<HTMLTableSectionElement>> = ({
  className,
  ...props
}) => (
  <thead
    // Header rows are TableRow too, so they inherit the body row hover tint —
    // suppress it so the header keeps no highlight on hover.
    className={cn(
      'sticky top-0 z-10 bg-surface-panel in-data-[surface=filled]:bg-background [&_tr]:border-b-0 [&_tr]:hover:bg-transparent [&_th]:shadow-[inset_0_-1px_0_var(--border)]',
      className,
    )}
    {...props}
  />
);

const TableBody: React.FC<React.HTMLAttributes<HTMLTableSectionElement>> = ({
  className,
  ...props
}) => (
  <tbody className={cn('[&_tr:last-child]:border-0', className)} {...props} />
);

const TableFooter: React.FC<React.HTMLAttributes<HTMLTableSectionElement>> = ({
  className,
  ...props
}) => (
  <tfoot
    className={cn(
      'border-t bg-muted/50 font-medium [&>tr]:last:border-b-0',
      className,
    )}
    {...props}
  />
);

const TableRow: React.FC<React.HTMLAttributes<HTMLTableRowElement>> = ({
  className,
  ...props
}) => (
  <tr
    className={cn(
      'group/row border-b transition-colors hover:bg-hover data-[state=selected]:bg-muted',
      className,
    )}
    {...props}
  />
);

const TableHead: React.FC<React.ThHTMLAttributes<HTMLTableCellElement>> = ({
  className,
  ...props
}) => (
  <th
    className={cn(
      'h-8 px-2 text-left align-middle font-medium text-muted-foreground [&:has([role=checkbox])]:pr-0 [&>[role=checkbox]]:translate-y-[2px]',
      className,
    )}
    {...props}
  />
);

const TableCell: React.FC<React.TdHTMLAttributes<HTMLTableCellElement>> = ({
  className,
  ...props
}) => (
  <td
    className={cn(
      'px-2 py-1.5 align-middle [&:has([role=checkbox])]:pr-0 [&>[role=checkbox]]:translate-y-[2px]',
      className,
    )}
    {...props}
  />
);

const TableCaption: React.FC<React.HTMLAttributes<HTMLTableCaptionElement>> = ({
  className,
  ...props
}) => (
  <caption
    className={cn('mt-4 text-sm text-muted-foreground', className)}
    {...props}
  />
);

export {
  Table,
  TableHeader,
  TableBody,
  TableFooter,
  TableHead,
  TableRow,
  TableCell,
  TableCaption,
};
