# System threads proof of concept

A monochrome, interactive thread workspace for shaping an idea, reviewing a prototype, and approving an exact revision. All replies, participants, execution, and releases are simulated. No model, deployment service, or assistant connector is called.

## Run

Requires Node.js 22.12+ and npm. From the repository root:

```sh
npm --prefix dashboard ci
npm --prefix dashboard run dev
```

Open http://127.0.0.1:8765. Use the plus button to start an Individual or Team thread. Describe the idea, refine it in the conversation, and choose **Agree & build prototype**. Open the sample, add and complete ideas, submit feedback, then review and simulate a release. Team release review requires switching the demo participant to **Sam · reviewer**. A new feedback message increments the revision and invalidates the prior release review.

**Continue in your assistant** copies only the shared brief, thread ID, revision, current step, and feedback for ChatGPT or Claude. This is a manual handoff concept: there is no synchronized connector and no private chat import. Return useful responses manually through the thread composer.

```sh
npm --prefix dashboard test
npm --prefix dashboard run build
npm --prefix dashboard run preview
```

The preview command serves the production build at the same address; stop the development server first. `scripts/check.sh` includes the dashboard tests and build. Tests cover search, immutable lifecycle transitions, exact-revision review, role restrictions, and malformed persistence.

## Scope and storage

Threads, messages, scope, revisions, and lifecycle state persist in this browser under `system-threads-workflow-v1` in localStorage. Corrupt snapshots fall back to samples with a notice; unavailable storage retains session state with a warning. Clear that localStorage key to reset the demo. Up to 100 threads and 500 messages per thread are supported. Unsaved composer text and interactions within the reusable sample app are transient.

The prototype is an interactive **ideas inbox template**, not generated implementation of the user's arbitrary brief. Feedback is recorded on the new revision, not implemented by an AI. Release evidence and role selection demonstrate the intended UX only. There is no authentication, authorization boundary, tenant sharing, live validation, or production deployment. A real backend must enforce permissions, durable job execution, audit history, revision binding, and verification gates.

## Components

React, TypeScript, Vite, and Tailwind CSS. Button, Input, Badge, and Separator are actual [shadcn/ui](https://ui.shadcn.com/docs/installation/vite) registry components installed with the official CLI. Their generated source is checked into `src/components/ui`; registry configuration is in `components.json`. shadcn/ui is [MIT licensed](https://github.com/shadcn-ui/ui/blob/main/LICENSE.md). Icon artwork comes from Lucide.

Sample source threads and tested filter helpers live in `src/threads.mjs`. The immutable lifecycle and validated snapshot format live in `src/workflow.mjs`.
