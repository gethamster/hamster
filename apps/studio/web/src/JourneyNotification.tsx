import { Bell } from "lucide-react";
import type { JourneyNotification as Notification } from "./mcp-apps-index.mjs";

/** An illustrated incoming event, separate from words authored by a person or assistant. */
export function JourneyNotification({ notification }: { notification: Notification }) {
  return <section className="journey-notification" aria-label={`Notification for ${notification.to}`}>
    <header><Bell size={14} aria-hidden /><strong>Incoming update</strong></header>
    <p className="journey-notification-route">{notification.from} → {notification.to}</p>
    <p>{notification.summary}</p>
    <details>
      <summary>Webhook details</summary>
      <dl>
        <div><dt>Event</dt><dd><code>{notification.event}</code></dd></div>
        <div><dt>Outcome</dt><dd>{notification.outcome}</dd></div>
        <div><dt>Transport</dt><dd>Signed webhook; signature verification covered by the linked eval.</dd></div>
        {notification.references.map(reference => <div key={reference.label}><dt>{reference.label}</dt><dd>{reference.value}</dd></div>)}
      </dl>
    </details>
  </section>;
}
