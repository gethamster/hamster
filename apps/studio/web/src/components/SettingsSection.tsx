import { isValidElement, useId, type ComponentPropsWithoutRef, type ReactNode } from "react";
import { cn } from "cn";
import { DividedList } from "./DividedList";
import { PillPicker } from "./PillPicker";
import { StatusRegion } from "./StatusRegion";
import { Button } from "./ui/button";

/** A group on a Settings page: a label aligned with the outer edge of its card (`DividedList card` or a
 * `settingsFormClass` form). Consecutive sections keep a gap between them. A `step` is one numbered step of a
 * setup page: its heading reads above the groups inside it, and its description is body text. */
export function SettingsSection({ label, description, actions, variant = "group", className, children, ...props }: Omit<ComponentPropsWithoutRef<"section">, "children"> & {
  label?: ReactNode;
  description?: ReactNode;
  actions?: ReactNode;
  variant?: "group" | "step";
  children?: ReactNode;
}) {
  const id = useId();
  const step = variant === "step";
  const Heading = step ? "h2" : "h3";
  return <section {...props} data-slot="settings-section" aria-labelledby={label ? id : undefined}
    className={cn("grid min-w-0 grid-cols-1", step ? "gap-1" : "gap-2", className)}>
    {(label || actions) && <div data-slot="settings-section-heading" className="flex min-h-(--height-control) min-w-0 items-center justify-between gap-3">
      {label && <Heading id={id} className={cn("m-0 min-w-0 font-semibold text-foreground", step ? "text-base" : "text-sm")}>{label}</Heading>}
      {actions && <div className="ml-auto flex max-w-full flex-wrap items-center justify-end gap-2 [&>.panel-add-action]:m-0">{actions}</div>}
    </div>}
    {description && <SettingsNote className={step ? "mb-2" : "mb-1 text-xs"}>{description}</SettingsNote>}
    {children}
  </section>;
}

/** Supporting text outside a Settings card, aligned with its edge and section heading. */
export function SettingsNote({ className, ...props }: ComponentPropsWithoutRef<"p">) {
  return <p {...props} data-slot="settings-note" className={cn("m-0 text-sm text-muted-foreground", className)} />;
}

/** One setting inside a card: label and optional description on the left, its control at the end. The control drops
 * under the label when the card is narrow. `children` spans the row below, for confirmations. */
export function SettingsRow({ label, description, htmlFor, control, controlLayout = "responsive", children }: {
  label: ReactNode;
  description?: ReactNode;
  /** Id of the control, so the label names it. */
  htmlFor?: string;
  control?: ReactNode;
  /** Compact controls such as switches can stay beside a wrapping label at every width. */
  controlLayout?: "responsive" | "inline";
  children?: ReactNode;
}) {
  const labelClass = "wrap-anywhere text-foreground";
  return <div data-slot="settings-row" data-settings-row="" className="@container grid min-h-(--card-row-min) min-w-0 content-center gap-3 px-(--card-inset) py-3 text-sm">
    <div className={cn("flex min-w-0 items-center justify-between gap-x-4 gap-y-2", controlLayout === "responsive" && "flex-wrap")}>
      <div className={cn("grid min-w-0 flex-1 gap-0.5", controlLayout === "responsive" && "basis-48")}>
        {htmlFor ? <label className={labelClass} htmlFor={htmlFor}>{label}</label> : <div className={labelClass}>{label}</div>}
        {description && <div className="min-w-0 overflow-hidden text-xs text-muted-foreground wrap-anywhere">{description}</div>}
      </div>
      {control && <div className={cn("ml-auto flex max-w-full min-w-0 flex-wrap items-center justify-end gap-2", controlLayout === "responsive" ? "@max-md:ml-0 @max-md:basis-full @max-md:justify-start" : "shrink-0")}>{control}</div>}
    </div>
    {children && <div className="grid min-w-0 gap-3 [&_p]:m-0">{children}</div>}
  </div>;
}

/** An editable setting inside a form card: its label in the first column, the control filling the second. One column
 * when the card is narrow. A picker row is a `<div>`: a `<label>` forwards every click beside the picker to it. */
export function SettingsField({ label, children }: { label: string; children: ReactNode }) {
  const Row = isValidElement(children) && children.type === PillPicker ? "div" : "label";
  return <Row data-settings-row="" className="settings-field @container block min-w-0 px-(--card-inset) py-3 text-sm">
    <span className="grid min-h-(--height-control) min-w-0 grid-cols-1 items-center gap-2 @md:grid-cols-2 @md:gap-4">
      <span className="settings-field-label min-w-0 wrap-anywhere">{label}</span>
      <span className="grid w-full min-w-0 justify-items-end gap-2 [&>*]:w-full [&>*]:min-w-0">{children}</span>
    </span>
  </Row>;
}

/** A form's buttons, at the end of its card. */
export function SettingsActions({ className, children, busy = false, disabled = false, submitLabel = "Save", busyLabel = "Saving…", submitDescribedBy, onCancel, ...props }: ComponentPropsWithoutRef<"div"> & {
  busy?: boolean;
  disabled?: boolean;
  submitLabel?: string;
  busyLabel?: string;
  /** The id of the text that says why the form can't be sent, while it shows. */
  submitDescribedBy?: string;
  onCancel?: () => void;
}) {
  return <div {...props} data-slot="settings-actions" className={cn("flex flex-wrap items-center justify-end gap-2", className)}>
    {children ?? <>
      {onCancel && <Button type="button" variant="ghost" size="sm" disabled={busy} onClick={onCancel}>Cancel</Button>}
      <Button type="submit" size="sm" disabled={busy || disabled} aria-describedby={submitDescribedBy}>{busy ? busyLabel : submitLabel}</Button>
    </>}
  </div>;
}

/** A form card on a Settings page: rows (`SettingsField`, `SettingsRow`) on hairlines, other content (notes, alerts,
 * `SettingsActions`) inset to the rows' edge. A `<fieldset>` inside groups rows without a box of its own. */
export const settingsFormClass = cn(
  "grid min-w-0 overflow-hidden rounded-panel border bg-surface-subtle text-sm",
  "[&>fieldset]:m-0 [&>fieldset]:grid [&>fieldset]:gap-0 [&>fieldset]:min-w-0 [&>fieldset]:border-0 [&>fieldset]:p-0",
  "[&>[data-settings-row]+[data-settings-row]]:border-t [&>fieldset>[data-settings-row]+[data-settings-row]]:border-t",
  "[&>:not([data-settings-row]):not(fieldset):not(button)]:m-0 [&>:not([data-settings-row]):not(fieldset):not(button)]:min-w-0 [&>:not([data-settings-row]):not(fieldset):not(button)]:px-(--card-inset) [&>:not([data-settings-row]):not(fieldset):not(button)]:py-3",
  "[&>fieldset>:not([data-settings-row]):not(button)]:m-0 [&>fieldset>:not([data-settings-row]):not(button)]:min-w-0 [&>fieldset>:not([data-settings-row]):not(button)]:px-(--card-inset) [&>fieldset>:not([data-settings-row]):not(button)]:py-3",
  "[&>button]:mx-(--card-inset) [&>button]:my-3 [&>button]:justify-self-end [&>fieldset>button]:mx-(--card-inset) [&>fieldset>button]:my-3 [&>fieldset>button]:justify-self-end",
);

/** Settings content that didn't load: why, and a way to try again when that can help. */
export function SettingsLoadError({ message, onRetry }: { message: string; onRetry?: () => void }) {
  return <div className="grid gap-2">
    <p role="alert" className="text-sm text-destructive">{message}</p>
    {onRetry && <Button variant="secondary" size="sm" className="justify-self-start" onClick={onRetry}>Try again</Button>}
  </div>;
}

/** Empty or unavailable Settings content, with a real next action when one exists. */
export function SettingsStatus({ label, description, action }: {
  label: ReactNode;
  description?: ReactNode;
  action?: ReactNode;
}) {
  return <StatusRegion><DividedList as="div" card><SettingsRow label={label} description={description} control={action} /></DividedList></StatusRegion>;
}
