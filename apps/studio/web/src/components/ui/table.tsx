// Adapted from Studio packages/ui/src/shadcn/table.tsx.
import * as React from 'react';

import { cn } from 'cn';
import { ArrowDown, ArrowUp, ChevronsUpDown } from 'lucide-react';
import { Button } from './button';

const headingTypography = 'font-sans text-sm leading-5 font-medium text-muted-foreground';

const Table: React.FC<React.HTMLAttributes<HTMLTableElement> & { surface?: 'plain' | 'filled'; responsive?: 'stacked' }> = ({
  className,
  surface = 'filled',
  responsive,
  ...props
}) => (
  // The wrapper is the table's size container: columns adapt to the table's own width (`@…/table`), not the window's,
  // so a table beside the side nav or in a pane gives way the same as a narrow window.
  <div
    data-surface={surface}
    className={cn(
      '@container/table relative flex flex-1 flex-col overflow-auto rounded-lg in-data-scroll-region:overflow-visible',
      surface === 'filled' && 'bg-background',
    )}
  >
    <table
      data-responsive={responsive}
      className={cn('group/table w-full border-separate border-spacing-0 caption-bottom text-sm data-[responsive=stacked]:@max-xl/table:block', className)}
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
    className={cn('sticky top-0 z-10 bg-surface-panel in-data-[surface=filled]:bg-background [&_tr]:border-b-0 [&_tr]:hover:bg-transparent [&_th]:shadow-[inset_0_-1px_0_var(--border)] group-data-[responsive=stacked]/table:@max-xl/table:hidden', className)}
    {...props}
  />
);

const TableBody: React.FC<React.HTMLAttributes<HTMLTableSectionElement>> = ({
  className,
  ...props
}) => (
  <tbody className={cn('[&_tr:last-child>td]:border-b-0 [&_tr:last-child]:border-0 group-data-[responsive=stacked]/table:@max-xl/table:block', className)} {...props} />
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
      'group/row transition-colors hover:bg-hover data-[state=selected]:bg-muted [&>th]:border-b [&>td]:border-b',
      'group-data-[responsive=stacked]/table:@max-xl/table:flex group-data-[responsive=stacked]/table:@max-xl/table:flex-wrap group-data-[responsive=stacked]/table:@max-xl/table:items-center group-data-[responsive=stacked]/table:@max-xl/table:gap-x-3 group-data-[responsive=stacked]/table:@max-xl/table:gap-y-1 group-data-[responsive=stacked]/table:@max-xl/table:border-b group-data-[responsive=stacked]/table:@max-xl/table:p-2 group-data-[responsive=stacked]/table:@max-xl/table:[&>td]:border-b-0',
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
      'h-11 p-2 text-left align-middle last:text-right only:text-left [&>[role=checkbox]]:translate-y-[2px]',
      headingTypography,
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
      'h-11 p-2 align-middle last:text-right only:text-left [&>[role=checkbox]]:translate-y-[2px]',
      // Content never spills into the next column: a pill, button or label in a cell is at most as wide as the cell, and what still runs past it is clipped
      // (with a margin that keeps focus rings), not drawn over the next column.
      '[&>*]:max-w-full overflow-clip [overflow-clip-margin:4px]',
      'group-data-[responsive=stacked]/table:@max-xl/table:h-auto group-data-[responsive=stacked]/table:@max-xl/table:p-0 group-data-[responsive=stacked]/table:@max-xl/table:text-xs group-data-[responsive=stacked]/table:@max-xl/table:first:w-full group-data-[responsive=stacked]/table:@max-xl/table:first:text-sm group-data-[responsive=stacked]/table:@max-xl/table:last:ml-auto',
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

/** Sort controls inherit the cell's text edge and alignment; they add no extra inset. */
function TableSortHead({ children, direction, onSort, ...props }: Omit<React.ComponentProps<typeof TableHead>, 'aria-sort'> & {
  direction?: 'asc' | 'desc'; onSort: () => void;
}) {
  const Icon = !direction ? ChevronsUpDown : direction === 'asc' ? ArrowUp : ArrowDown;
  return <TableHead {...props} aria-sort={!direction ? 'none' : direction === 'asc' ? 'ascending' : 'descending'}>
    <Button variant="ghost" size="sm" className={cn('h-6 gap-1 rounded-sm border-0 p-0 hover:bg-transparent', headingTypography)} onClick={onSort}>
      {children}<Icon className="size-3" aria-hidden="true" />
    </Button>
  </TableHead>;
}

/** The same title hit target and baseline in every table; the row may also be clickable. The title wraps to two lines
 * before it truncates (`TableTitleText`), with its icon on the first line. */
function TableTitle({ children, onClick, className, ...props }: React.ComponentProps<typeof Button>) {
  return <Button {...props} variant="ghost" className={cn('h-auto min-h-6 w-full min-w-0 items-start justify-start gap-2 rounded-sm border-0 p-0 text-left whitespace-normal hover:bg-transparent [&>svg]:mt-0.5', className)} onClick={event => { event.stopPropagation(); onClick?.(event); }}>
    {children}
  </Button>;
}

/** A table title's words: up to two lines, then an ellipsis. */
function TableTitleText({ className, ...props }: React.HTMLAttributes<HTMLSpanElement>) {
  return <span className={cn('line-clamp-2 min-w-0 leading-5 break-words', className)} {...props} />;
}

export {
  Table,
  TableHeader,
  TableBody,
  TableFooter,
  TableHead,
  TableRow,
  TableCell,
  TableCaption,
  TableSortHead,
  TableTitle,
  TableTitleText,
};
