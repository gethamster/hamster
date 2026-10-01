# System threads proof of concept

A quiet, read-only view of the work itself: searchable threads, their current work, the next step, and a short history. All threads are stable illustrative fixtures, not live service data. Nothing performs approvals, releases, or production actions.

## Run

Requires Node.js 22.12+ and npm. From the repository root:

```sh
npm --prefix dashboard ci
npm --prefix dashboard run dev
```

Open http://127.0.0.1:8765. Search by thread title, project, current work, or ID. Filter by All, Needs you, Working, or Done, and select a thread to inspect it. On narrow screens, swipe the thread list horizontally and read details below it.

```sh
npm --prefix dashboard test
npm --prefix dashboard run build
npm --prefix dashboard run preview
```

The preview command serves the production build at the same address; stop the development server first. `scripts/check.sh` includes the dashboard tests and build.

## Components

React, TypeScript, Vite, and Tailwind CSS. Button, Input, Badge, and Separator are actual [shadcn/ui](https://ui.shadcn.com/docs/installation/vite) registry components, installed with the official CLI. Their generated source is checked into `src/components/ui`; registry configuration is in `components.json`. shadcn/ui is [MIT licensed](https://github.com/shadcn-ui/ui/blob/main/LICENSE.md). Icon artwork comes from Lucide.

The local app has no authentication, persistence, or backend connection. A live integration should supply private, authenticated thread data and preserve unknown or missing state accurately. The demonstration data lives in `src/threads.mjs`; the tested filter and selection functions do not mutate it.
