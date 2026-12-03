# Telemetry and Signals

Signals owns the observability bundle and its Go service. System imports the
bundle from an immutable Signals image with
`scripts/sync-signals-bundle.py --image <image@sha256:digest>`. The image must be
available locally and carry its source-revision label. The importer checks every
resource against the bundled SHA256 manifest. `--source <checkout>` imports a
committed development candidate before release publication. Generated files under
`signals/` must be changed in the owning Signals repository.

## Data flow and ownership

Applications send OTLP HTTP or gRPC to the Studio origin. Studio forwards producer
authentication to Signals. The producer credential fixes tenant, project, scope
(`system`, `inference`, or `product`), and environment. Payload attributes cannot
change that binding. The private collector batches exports, persists its bounded
queue, retries ClickHouse outages, and reports rejected/dropped exports. Accepted
ingestion means collector acceptance, not confirmed ClickHouse persistence.

ClickHouse retains OTLP data for 30 days. Signals' SQLite store retains issues,
occurrences, incident periods, investigation results, and existing release
verification history. Each ClickStack source uses a reader that can select only
its fixed, scoped ClickHouse views. Database filtering enforces isolation even
when a query contains a different filter.

Keep collector, database, ClickStack, and administrative listeners private.
Production ingress must preserve HTTP/2 for gRPC. If browser and gRPC ingress use separate origins, set `STUDIO_OTLP_GRPC_ORIGIN` to the HTTPS gRPC origin (HTTP loopback is also accepted). `system dev` forwards HTTP ingestion through Vite and advertises the direct Studio listener for gRPC. The local bundle binds its
operator listeners to loopback and does not configure production ingress.

## Studio setup

A project connected to a backend tenant/project uses that connection's Signals
operator grant. A project with no connection uses this instance's own Signals
connection, the `system-operations` entry of `STUDIO_BACKEND_CREDENTIALS_JSON`, when
that entry belongs to the project's organization: its Signals project is the Studio
project's UUID under the entry's tenant, so each project reads only its own telemetry.
Once such a project issues its first application credential, Studio keeps that scope
(`project_telemetry_scopes`), so a repository connected later does not move its
telemetry away from the credentials already writing there. Telemetry, Incidents and
the incident hand-off stay on that kept scope, but a Delivery thread's findings and
their resolutions still use the connected repository's own Signals project, so such
a project's Signals data can sit in two Signals projects. Nothing moves the project
off its kept scope.
Trace, metric and error rows name no project, so isolation between projects that
share this instance's tenant depends on Signals answering each read with the
requested project's own reader.
In Settings, pick the project in the **Project** section's switcher, open
Telemetry, add an application with its environment, and save the configuration
immediately. Tokens are shown once. Both HTTP and gRPC configurations use
standard `OTEL_EXPORTER_OTLP_*` variables.
**Last received** shows when the collector accepted a batch, with updates at
most once a minute. It does not confirm that Signals opened an incident.
Revocation rejects later exports and leaves historical telemetry in place.

Signals needs its private `CLICKSTACK_PROVISIONING_JSON` configuration and
ClickHouse administration connection. Studio creates an idempotent project
Thread for investigations, then provisions the restricted reader and ClickStack
sources before it issues a credential. An unavailable dependency leaves the
credential unissued and reports an error. Existing producers remain usable.

### What your app needs to send

By default, Signals opens an HTTP incident for a service and route when three
qualifying one-minute buckets end within five minutes of one another.
A bucket qualifies when, of its server spans with an HTTP status code, at
least 5% and at least two report 5xx, or all of them do. Signals waits at least
five minutes after each minute ends to give slow requests time to finish and export.
An app that catches an error and returns HTTP 200 does not count as an HTTP
failure. Signals reads qualifying error logs separately; a trace exporter
alone does not send those logs.

Set `http.route` to a stable route template, such as `/orders/{id}`, so requests
to different orders count toward the same route. To give the error a name,
record an exception event on the server span with `exception.type`. On the
OpenTelemetry resource, set `service.version` to label the release and
`source.revision` to the full commit hash so Studio can match the revision to a
recorded merge. If `source.revision` is missing or invalid, Signals uses a full
lowercase commit hash from `service.version`.

Signals has Traces, Metrics, and Incidents tabs. Traces searches retained spans
and opens the waterfall, including inference timing attributes. Metrics charts
OpenTelemetry series and distributions from the project's registered sources.
Incidents links to evidence and the later Discovery thread for that issue.

Incidents shows the merge that shipped the failing revision only when Studio
can verify an exact, authorized Our Git match. It can show the merge thread and
its brief. The match does not establish who authored the change, why it shipped,
or what caused the failure. Separately,
linked work can show its own recorded Our Git or GitHub merge. A merge does not
prove deployment; verified publication and deployment stay with the work they
belong to. Signals records recovery from later healthy observations. An operator
can close the incident with a reason without marking it recovered.

A member who manages a project's access, and may create its Threads and run its
agents, turns native Discovery on in Settings > Telemetry > **Incident hand-off**.
Chief then works as that member, through a connection Studio holds for them and
lists in Settings > Agents as **Incident hand-off**, as it does for a member who
asks from Slack. A connection lasts 30 days and never renews, so Studio makes the
next one once the current one has less than 15 days left, and only while the
member is active and may still read the project, create its Threads and run its
agents. A member who is deactivated or can no longer read the project, create its
Threads or run its agents stops the hand-off on the next pass. Turning it off drops
the project's event cursor, ends incidents still waiting for analysis and ends
the connection, unless Thread work was started under it. A replaced or turned-off
connection that Thread work was started under stays listed until it lapses, so
that work's retries and previews keep working. Once it is on, any member who
presses **Investigate** runs Chief as the member who turned it on. An operator
can also set it with private
`STUDIO_SIGNALS_DISCOVERY_GRANTS_JSON`, an array of exact
`{"project_id":"<Studio UUID>","grant_id":"<agent grant UUID>"}` bindings, which
wins for the projects it names and cannot be changed in Settings. Studio reads both
on every pass, so neither needs a restart. The card says **Stopped**, and why, when
the member no longer has the access the hand-off needs, when its connection was
revoked or has ended, or when Signals does not answer the project's event head
within 3 seconds; its new incidents are then not analyzed. An operator's hand-off
reports its own connection and Signals the same way.
Studio begins at the project's committed Signals event cursor. An incident joins
its issue's thread (with Start work on, until that thread's change merges;
below). With no thread to join, an incident opens one only when Chief's analysis
recommends work; an incident with insufficient evidence, or whose analysis could
not complete, keeps its outcome on the incident alone. Joining does not change the thread's opening text. Studio keeps the
outcome of each analysis, including when it could not complete one. The incident
page shows that saved outcome: work recommended, insufficient evidence, could
not complete, or not recorded. The Discovery thread opens with the analysis,
not the brief attached to an earlier recorded merge. Chief's analysis of an
incident gets the error groups Signals stored when it opened (for an application
incident, its route, error types, releases, source revisions, and trace IDs) and
the same shipping verdict as the incident page: the verified merge, or unknown.
Releases and revisions are the application's own claims. The hand-off starts no
work unless **Start work** is on.

**Start work** is off by default. The member who turned the hand-off on turns it
on or off on the same card, since work starts as them. Turning the
hand-off off and on again, or another member taking it over, leaves it off. An
operator's hand-off has no Start work. Start work changes code, so it turns on only while the
project has a repository selected in Source, the selection a delivery sandbox binds to; until one
is, the card says work won't start, linking to Source for those who can open it. With it on, an incident starts work on its issue's thread when Chief's
analysis recommends work, Signals still has the incident open, and the thread has
no work yet: a thread holds one piece of work. The start uses the steps Chief's
delegation uses: a scope drafted from the incident, accepted as the hand-off
member with their approve permission and recorded as the system's
acceptance, the knowledge bound to it, then the work. The member also needs edit.
An incident that reports Discovery's own failure starts nothing: Studio's
platform telemetry under the `discovery` service on `analysis.complete` or
`signals.advance`, the two operations Signals Discovery reports its failures under.
Other `discovery` incidents, such as a failed Chief turn, start work like any
other. Who approves and merges the change does not change.

With Start work on, later incidents of an issue join its newest thread until that
thread's own change is merged; then the next incident whose analysis recommends
work opens the issue's next thread, since a thread holds one piece of work. The incident joins the merged
thread instead if the sample that opened it wasn't truncated, every error group
has a source revision, and every revision matches a merge commit recorded before
the fix on the same repository and branch. Later failures on the same incident do
not update that evidence.
The hold lasts at most 24 hours from the merge. After 24 hours, if a new incident
still matches those revisions and its analysis recommends work, Studio opens the
next thread and tells the hand-off member. Without Start work, every incident of an issue joins its newest
thread, merged or not.

The member is also told when a start is refused
because they lack edit or approve, because the project already has three incidents' work
open, or when it cannot start within 2 hours of the incident arriving; the incident keeps its
thread without work. Studio tells them through their agent connections' webhooks in the
project's organization (`setup.updated`, step `signalsHandoff`). A new start also needs a
repository selected in Source; without one nothing starts and nobody is told.
When a next action is available, the incident shows it below the failure.
If Start work records that it could not start, the incident shows **Work did not
start**; details and links depend on the reader's access. Removing the repository
later does not turn Start work off or touch a thread that already has work.

The hand-off also queues suggestions for project feedback, opt-in metric
rules, and trace or metric selections sent
through **Investigate**.
Members with project create permission can start a suggested Thread. Revoking
the connection pauses its jobs. A replacement grant consumes new events under
its own identity.

The System MCP `create` path `feedback?key=...` records feedback for the caller's
project. An optional `traceId` links to evidence verified in that project.
Set `STUDIO_FEEDBACK_MAINTENANCE_PROJECT_ID` to an active, restricted Studio project
UUID to show new tool and product reports under **Feedback** in that project's **Suggested Threads**.
It does not need a Signals binding or a model. A member with project create permission
can start a Thread from a report. Set `STUDIO_HOSTED_FEEDBACK_SENDERS_JSON` as well
to receive tool and product feedback relayed from other installations by those tenant managers.
See [the MCP feedback contract](../apps/studio/docs/agent-workflow-protocol.md).

Each report in that project, including one relayed from another installation, is also
queued for the project's Discovery, like project feedback. When the project has Discovery
on (a member's **Incident hand-off**, or an entry in
`STUDIO_SIGNALS_DISCOVERY_GRANTS_JSON`), Discovery analyzes it and proposes a suggested
Thread; otherwise the queued report waits and **Feedback** still lists it. Neither starts
work: a member starts the Thread. A report can then be started twice, once from
**Feedback** and once from its suggestion; both carry the same `feedbackId`.

## Platform Operations in Foundry

The platform receives aggregate reports from Hamster installations and stores
them in its own Signals backend. Each installation keeps its own ClickHouse
and raw traces. System traces describe the installed Hamster services.
Inference traces describe model execution and timing. Product traces describe
applications customers build in their projects. Each trace scope uses its own
producer credential. Customer project reads and Discovery investigations are restricted to
`product` within the authorized tenant and project. Internal scopes are available
through the explicitly configured private Platform Operations connection.

Bind the internal Foundry project to platform Signals through private Studio
configuration.

1. Configure the intended backend repository key in
   `STUDIO_BACKEND_CREDENTIALS_JSON` with its existing `organizationId`,
   `tenantId`, and `repo`. In the Foundry organization's project settings,
   create **Platform Operations** and choose that repository connection.
   The authenticated equivalent is
   `POST /api/v1/admin/organizations/{org}/projects` with
   `{"name":"Platform Operations","repositoryId":"<backend project key>"}`.
2. Set `signalsConnection` on that backend entry to
   `{"studioProjectId":"<created Studio project UUID>","url":"https://<private Signals origin>","token":"<Signals operator token>"}`.
   Use the backend repository key as the Signals project ID and the entry's
   `tenantId` as its Signals tenant ID. The separate optional
   `signalsConnection.diagnosisToken` applies only if this backend uses the
   dedicated investigation callbacks. Keep these credentials in installation
   secrets. The project UUID also distinguishes other projects that share the
   repository key. They use the installation's local Signals URL and token.
3. In the Platform Operations project, create an agent connection as a member
   who can create project Threads and run Discovery. The authenticated
   equivalent is `POST /api/v1/agent-connections` with
   `{"projectId":"<Studio project UUID>","clientId":"other","label":"Platform Signals Discovery"}`.
   Add the returned `connection.id` as `grant_id` beside
   the Platform Operations `project_id` in
   `STUDIO_SIGNALS_DISCOVERY_GRANTS_JSON`. Apply the Studio configuration,
   then verify live metrics and incidents created after the Discovery cursor
   was enrolled. Use the platform Signals environment that matches the release
   evidence for the affected deployment.

The public OTLP route and customer application credentials belong to the local
Signals backend. Manage platform reporting credentials through platform
provisioning. Keep qualification reports in the separate test environment.

When investigating a platform incident, use Foundry as the repair workspace
and the reporting installations as the source of the measurements. Identify
the release target from the affected track and the approved release evidence.
The Discovery Thread includes the aggregate window's affected and reporting
installation counts and the reported releases. Follow its incident link for
the underlying Signals evidence. Confirm deployment and recovery through
verified release receipts and fresh observations from the affected fleet.

## Built-in producers

Run the bundled `signals/runtime/configure-telemetry.py` with a private operator
configuration containing `signals_url`, `token`, `tenant_id`, `project_id`, and
`environment`. Set `--output` to `<installation-state>/telemetry`. It creates
separate producer credentials for System, Studio, Adam, the model broker,
OpenShell, Delivery, Releases, and Signals, retaining existing credentials on
retries. Keep this directory and its token files private.

Native service launchers and `system dev` load only the permitted telemetry
variables from those files. `system dev` also writes OpenShell's OTLP trace
configuration. OpenShell security-event bodies are not enabled by this setup.
`signals/runtime/observe-openshell.py` can sample sandbox health every 60 seconds with a separate producer token; it performs no repairs. For individually managed processes, apply their producer environment through
their ordinary service manager.

Studio records Discovery and Delivery operation timing, eligible-queue delay,
terminal outcomes, and structured service failures. Each Studio replica persists
its own contribution before the installation reporter freezes a completed minute.
The reporter retains the exact payload across retries and records delivery before
retiring its pending state. Platform Operations receives grouped diagnostics with
normalized error fingerprints and available source locations through the existing
platform report, alongside operation counts and latency distributions.

Discovery, Delivery, Releases, and the other installation services export
operational traces to `system`, with service and operation attributes identifying
the component. Model execution traces use `inference`. Existing Delivery producer
credentials continue to authenticate and write into `system`; retained historical
Delivery traces keep their original storage identity.

Studio, the System agent, and the model broker each have a sibling inference
producer directory. The launcher maps the sibling token file to
`SYSTEM_INFERENCE_TELEMETRY_TOKEN_FILE` and verifies that both producers use
the same installation-local OTLP endpoint. Individually managed services can
set the variable directly to a private mode-0600 inference token file.
`SYSTEM_TELEMETRY_TOKEN_FILE` continues to authorize System spans.

When the OTLP endpoint is a private HTTPS origin, set
`OTEL_EXPORTER_OTLP_CERTIFICATE` to the PEM bundle of its CA. Studio, the System
agent (its spans, inference timings and sandbox owner alerts) and the model
broker trust it for their telemetry client alone, in addition to the public
roots; their other connections keep their own trust. These exporters merge up to
256 queued requests into one and keep up to 4 exports in flight, so a receiver a
round trip away keeps up with a busy service. The queue stays bounded at 1024
requests, and a full queue drops the newest sample instead of waiting. Each exporter
counts requests exported, failed (refused, unanswered within 5 s, or unreachable)
and dropped, and logs `telemetry requests failed or were dropped` with those counts
once per 10 s in which any failed or dropped.

To upgrade a configured installation, install the Signals release that supports
the inference scope and rerun `configure-telemetry.py` against the same private
configuration and output directory. It retains existing credentials and issues
the new inference credentials. Restart the affected services to load them.
Until the inference credential is configured, inference continues to export
with the existing System credential. Historical traces remain queryable in
their original scope.

The broker records admission, credential retrieval, upstream headers, first byte,
first visible content, stream gaps, downstream waits, bytes/tokens, and terminal
outcome. The upstream-header interval currently includes network connection
setup. Correlation uses existing conversation, session, and model-call IDs. Studio also exports committed operation and model-accounting metadata.
Built-in producers exclude prompts, completions, tool bodies, and credentials.
Telemetry export failures do not stop application requests.
Sandboxed native inference exports through its existing signed Studio callback,
`telemetry.inference`, with a bounded asynchronous queue. Studio accepts only
fixed timing fields and supplies authenticated correlation identities; no
producer token enters the sandbox.
Native admission timing starts before the policy lookup; rejected admission is
also exported as a failed span, without a model-call identity or request payload.


## Diagnosis authority

A dedicated Signals service grant with `allowed_operations` equal to
`["investigations:execute"]` is separate from the project's operator/read token.
Configure it as `signalsDiagnosisToken` in the existing backend binding.
The investigator can claim its assigned job, query its fixed sources/time window,
and record bounded evidence and conclusions. It has no shell, repair, or release
authority. Queries are limited to 12 per investigation.

Native Discovery uses bounded evidence and the existing model budget under the
configured project grant. Its background job can record a diagnosis or suggest
work. Incident recovery requires successful observations after the latest
failure in the same affected scope, regardless of the diagnosis.

## Qualification status

Local qualification covers standard SDK HTTP/gRPC ingestion through Studio,
forged scope replacement, revoked tokens, restricted ClickHouse reads, collector
restart during a ClickHouse outage, and controlled detection/recovery/recurrence
through actual ClickStack MCP. These are separate from an actual provider-latency
capture or a live model-driven investigation.

Do not promote the System candidate until the required repository checks pass,
the Signals release image is published and pinned, and the target development
installation completes its runtime checks. Production installation requires its
own authorization.

`system dev` records the built workspace image ID with each workspace. A changed
image requests a successor through the normal lifecycle owner. The previous
workspace is stopped and retained, including its filesystem, after the successor
serves; the development owner does not delete it during qualification.
