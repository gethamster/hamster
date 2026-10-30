# Email confirmation

Email is proposed input. Studio stores the exact message, sender claim, reply metadata,
connection and mapped member; it advances the IMAP cursor in the same transaction.
The member opens **Email requests** in Studio and chooses **Send to my agent** or
**Decline**. Opening the page or a link never confirms a message. Confirmation requires
the member's current Studio session and its CSRF token.

The agent drains confirmed work separately from IMAP polling. Studio rechecks the
original member binding and live permissions before admission, and consumes the
confirmation together with the original ingress event. Revoking or rebinding an email mapping changes its authorization version; older pending work and native contexts never regain authority when the same address is enrolled again. Replies retain the stored
subject and Message-ID correlation. A reply to a successfully sent message resolves
through its outbound receipt to the same confirmed conversation.

The decision deadline is 15 minutes. Once confirmed, queued work survives that deadline and scheduler downtime until dispatch or loss of authorization. There are at most 20 active requests
per member/connection and 100 unresolved requests per connection. Completed, declined, expired and superseded unclaimed receipts do not count toward those budgets; only the latest 1,000 terminal
receipts are retained for at most two days. The IMAP cursor still fences older retries
after receipt pruning and never claims that they were delivered. Claimed or uncertain
dispatch is not automatically sent again: use its existing durable ingress receipt to
reconcile the outcome.

## Upgrade

Quiesce old email pollers before applying migration `0053_email_confirmations.sql`,
then start the matching Studio and agent versions. The migration suppresses previously
queued, leased or uncertain email input and output, preserving existing receipts and
recording `email-confirmation-required`; it never labels them delivered. Existing
unconfirmed email sessions cannot execute tools or send replies. Ask the member to
resubmit any intended old request through the confirmation flow. Keep SMTP Sent-mail
reconciliation available when an earlier provider outcome is uncertain.

The migration number is reserved in this candidate and must be reconciled with any
concurrent Studio migrations before integration. This candidate performs no live mail
send and does not change authentication providers or deployed credentials.
