# Local Hamster Slack qualification

Use a new organization-owned **System Local** app in Hamster unless an existing,
authorized System app is explicitly selected. The checked-in
[manifest](slack-app-manifest.json) is a draft; replace its `.invalid` URL with an
HTTPS forwarding URL for the local native Adam `/eve/v1/slack` route. Slack
Events cannot deliver to localhost directly. This runbook creates no remote app.

Install the app with an organization administrator. Keep `SLACK_BOT_TOKEN` and
`SLACK_SIGNING_SECRET` in private local configuration, never in chat, Git, or
Studio exports. Set native `SYSTEM_SLACK_CONNECTION_ID` to the owning connection
UUID. Set Foundry `FOUNDRY_CHANNEL_CONNECTIONS_JSON` with that UUID, organization,
Slack workspace ID, authorized resource, and quiet interval. Register verified
Slack human IDs against existing authorized Foundry actors through the owning
`channelbinding.create` operation; a display name or bot mention grants no access.

The manifest includes the scopes used to inspect private destinations, verify
human recipients, open their DMs, post replies, and reconcile uncertain posts.
Slack documents [DM opening](https://docs.slack.dev/reference/methods/conversations.open/)
and [member retrieval](https://docs.slack.dev/reference/methods/conversations.members/).
There are no administrative workspace scopes or public-channel history scopes.

Ordinary conversational Slack threads require a verified private audience of at
most 50 active humans, excluding only the installed bot. Every recipient must
map to a current authorized actor, and the actual destination must exactly match
the work's authorized audience. Public channels fail closed because unjoined
readers are not covered by a membership list. A conversational DM therefore
requires a work resource visible only to that one person.

Proactive teammate questions use a separate, server-issued route for a singleton
IM. Foundry validates that recipient against the original work and every frozen
source before any question body enters the provider. The native question retains
its original session and request ID. Slack replies must use the exact server-
generated `answer <request ID>: <answer>` reference in the confirmed notification
thread. Approvals, connection authorization, and release acceptance remain on
Foundry's authenticated surfaces.

For local qualification, ask an existing authorized teammate a contextual
question from Foundry, observe the actual System DM receipt, stop and restart the
native agent, and answer in the same Slack thread. Confirm the exact original
native question resolves and dependent work resumes once. Replay the callback,
lose a provider receipt, revoke the mapping, and try another thread or person.
No uncertain send may be blindly reposted. Persist operation, notification,
provider-message, original-session, and input-request identities as evidence.

Until the live app is installed and these journeys run, provider fixtures prove
only failure and authorization boundaries. They do not constitute live Slack
continuity. Email setup remains deferred at Andrew's request.
