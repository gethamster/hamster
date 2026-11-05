import { useId, type ComponentPropsWithoutRef, type ReactNode } from "react";
import { DividedList } from "./DividedList";
import { StatusRegion } from "./StatusRegion";
import "./compact-controls.css";
import "./settings-section.css";

/** A group on a Settings page: a small muted label naming the group, then its card (`DividedList card`). */
export function SettingsSection({ label, description, actions, className = "", children, ...props }: Omit<ComponentPropsWithoutRef<"section">, "children"> & {
  label?: ReactNode;
  description?: ReactNode;
  actions?: ReactNode;
  children: ReactNode;
}) {
  const id = useId();
  return <section {...props} className={`settings-section ${className}`} aria-labelledby={label ? id : undefined}>
    {(label || actions) && <div className="settings-section-header">
      {label && <h3 id={id} className="settings-section-label">{label}</h3>}
      {actions && <div className="settings-section-actions compact-controls">{actions}</div>}
    </div>}
    {description && <p className="settings-section-description">{description}</p>}
    {children}
  </section>;
}

/** One setting inside a card: label and optional description on the left, its control right-aligned.
 * The control wraps under the label when the row is narrow. `children` spans the row below, for confirmations. */
export function SettingsRow({ label, description, htmlFor, control, children }: {
  label: ReactNode;
  description?: ReactNode;
  /** Id of the control, so the label names it. */
  htmlFor?: string;
  control?: ReactNode;
  children?: ReactNode;
}) {
  return <div className="settings-row">
    <div className="settings-row-main">
      <div className="settings-row-text">
        {htmlFor ? <label className="settings-row-label" htmlFor={htmlFor}>{label}</label> : <div className="settings-row-label">{label}</div>}
        {description && <div className="settings-row-description">{description}</div>}
      </div>
      {control && <div className="settings-row-control compact-controls">{control}</div>}
    </div>
    {children && <div className="settings-row-body">{children}</div>}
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
