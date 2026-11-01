# Work brief: System early marketing website

Status: local implementation complete; public launch deferred at the owner's
request. Reviewed October 3, 2026. The dedicated `system-website` repository
contains the site and its own intake service at local commit `51ca35d`. This brief is coordinated with
[agent integrations](agent-integrations.md); neither the site nor its signup
service has been deployed publicly. Implementation code has not been pushed; public launch remains outside the requested local build.

## Local delivery

Run `npm ci` and `npm start` in the separate `system-website` checkout, then open
`http://127.0.0.1:4173`. The landing page includes the five sections below,
early-access labels, and a privacy page. Its form saves inquiries to an ignored
local SQLite database and explicitly says they have not been sent to the System
team. The repository's intake CLI can list, export, and delete those records.

Local verification passed 17 backend tests and 10 browser tests, including
desktop and mobile accessibility checks at widths of 1440 and 390 pixels, with zero axe violations. Backend line coverage was 96.56%, and the dependency audit found no vulnerabilities. A manual browser submission was
verified in storage and the disposable test record was deleted. Public signup
delivery, domain/hosting selection, the receiving owner, and a public retention
policy remain launch requirements. The remaining acceptance criteria describe
that later public launch, not authorization to publish the local preview.

## Product naming and source scope

Use Studio for the human application. System remains the working platform name;
its final brand, repository visibility, and public marketing launch remain
deferred. Studio and the native agent are developed in this repository, while
Adam, Releases, and Signals remain upstream components. Native System execution runs in OpenShell; retained Run adapters are implementation boundaries, not separate product capabilities. This source
organization does not establish public availability or change the local
website's launch status. The website remains a separate repository and deployment.

## Audience and outcome

Lead with founders and product teams who want to turn conversations into
working, released products. Give engineering organizations enough detail to
understand the delivery architecture, and sovereignty-focused buyers enough
evidence to evaluate ownership, deployment, and model choice.

The primary action is **Request early access**. Success means a visitor
understands the product promise, understands what they control, and can submit
an inquiry that reaches the designated early-access owner. A form that merely
shows a success message without durable receipt is not complete.

## Message and page structure

Use the following opening message:

> **Your agent. Your team. Your software.**
>
> Turn conversations into working products with shared context, collaborative
> review, and continuous delivery. Bring your preferred agent and keep your
> organization's knowledge, code, and workflows in your own System instance.

Follow with five focused sections:

1. **The workflow:** Discuss → refine together → build → preview → approve →
   release → improve. Show one piece of work moving through the cycle, including
   a teammate's contribution and a revision-specific approval.
2. **Bring your agent:** Show Claude, OpenAI agents, and Grok as target ecosystems,
   with availability taken from the integration qualification matrix. Explain
   how people collaborate on the same threads and documents and switch agents
   without losing the organization's System history.
3. **Own your foundation:** Explain that the organization's instance holds its
   knowledge graph, workflows, Git source, build pipeline, artifacts, and release
   history. Compare self-hosted and managed operation in terms of who operates
   the instance, controls access, and manages data and backups.
4. **Open by design:** Explain the intended American-made, open-source,
   open-weight-capable product and organization-owned intellectual property.
   Support each public claim with the evidence checklist below.
5. **Request early access:** Collect email, organization, preferred agent, and
   hosting interest. Include an appropriate privacy notice, submission state,
   confirmation, and a recoverable error state.

Keep the first site small: one focused landing page, privacy information, and
links to public source and setup evidence where actually available. Do not add
pricing, fabricated customer endorsements, or a nonfunctional product login.
Use System's restrained UI principles, accessible controls, and responsive
layouts. Reuse available brand assets and interaction components rather than
inventing decorative dashboards or redundant explanatory panels.

## Claims and proof

The integration brief describes the destination. The public site must make the
current early-access state clear and distinguish available behavior from
planned support at the relevant section or action.

| Claim | Evidence required before stating it as available |
| --- | --- |
| Faster time to market | Describe this as the intended benefit until measured user outcomes support stronger or quantified claims. |
| Works with an agent ecosystem | Link the tested installation path and capability record for the exact host. A provider logo or MCP endpoint alone is insufficient. |
| American-made | Confirm company/product provenance and use wording that does not imply all dependencies, models, hosting, or data processing originate in the United States. |
| Open source | Link publicly accessible source and applicable licenses for the claimed components. Adam's license does not establish the license or public availability of the whole System stack. |
| Open-weight capable | Demonstrate a supported open-weight execution configuration and disclose its requirements. Do not describe frontier-provider models as open weight. |
| Organization-owned intellectual property | Confirm applicable product terms and explain control of organization data, source, and outputs without promising ownership of third-party dependencies or model weights. |
| Self-hosted or managed | Describe only qualified deployment paths as available; label other paths planned or early access. Do not infer production readiness from a local installation. |
| Self-sovereign operation | Explain the boundaries: instance control, access policy, storage, execution, and outside services. Prove the local configuration before claiming fully local operation. |

State plainly that using an external frontier agent sends selected context to
that provider. Self-hosting System and running models entirely locally are
distinct choices. Model switching preserves records stored in System; do not
promise migration of private host chat history or the host agent's memory.

Use actual product views or explicitly labeled prototypes. A staged walkthrough
must not resemble evidence of a completed live build or deployment. The
[integration matrix](agent-integrations.md#client-qualification-matrix) supplies
client support claims. Its latest installed Claude canary completed local delivery continuation through acceptance, verified release, and coherent recovered thread readback after the projection repair. Human decisions used authenticated browser links; production sign-in, embedded host controls, and other hosts require separate qualification. Keep the local website's availability labels tied to those demonstrated capabilities. [Readiness](readiness.md) and component release evidence
supply deployment claims. Marketing publication does not change those gates.

## Repository, interfaces, and delivery ownership

The website's new repository owns page content, assets, form presentation,
signup integration, accessibility checks, and deployment configuration. Keep
website code out of Studio (`apps/studio`) and out of an existing unrelated
marketing repository. Its release must not depend on deploying the product
stack, and it must not duplicate product identity, build, or release APIs.

Provide a dedicated early-access submission boundary with server-side
validation, duplicate-submit handling, abuse protection, durable storage or a
verified receiving service, and actionable errors. Do not collect provider
credentials or place secrets in the client bundle. Keep inquiry records out
of Git and public logs. Show confirmation only after the submission is accepted.

Before publishing, record the repository, deployment/domain owner, submission
destination and access owner, retention/deletion policy, and verified public
source/license links in the website repository's runbook. These are launch
inputs to resolve during website implementation, not reasons to invent a live
URL, silently reuse another site's subscriber list, or publish a dummy form.

Keep the public site separate from authenticated product ingress. The site may
link to a qualified onboarding destination when one exists, but early access
remains the primary action for this release. Publishing must not expose private
System services or change its ingress policy.

## Milestones and acceptance

| Milestone | Completion evidence |
| --- | --- |
| 1. Content and evidence | Final copy addresses all three audiences while leading with founders/product teams. Each ownership, provenance, license, model, and integration claim has evidence or an accurate planned/early-access label. |
| 2. Separate website | Dedicated repository and independently deployable responsive site contain the opening message, five sections, privacy information, and working navigation. Product visuals reflect actual behavior or are labeled prototypes. |
| 3. Real early-access intake | A test inquiry reaches the designated durable destination. Validation, duplicate clicks, service failure, retry, and confirmation are tested. The destination owner can find and delete the test record. |
| 4. Accessibility and release | Keyboard and screen-reader flows, visible focus, contrast, narrow mobile layouts, form errors, links, and production asset loading pass. The public URL serves the reviewed release with no client secrets or personal data in public logs. |
| 5. Maintain accurate availability | Website support claims link to current integration evidence. Newly qualified integrations can update the site without redeploying the System product stack. |

The site may launch while integration work continues, provided early-access
status and capability boundaries are accurate. Do not wait for universal host
UI parity to explain the product direction, and do not present planned
capabilities as shipped to accelerate publication.
