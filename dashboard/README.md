# System operations dashboard proof of concept

A dependency-free, single-screen view of Discovery (Adam), Delivery (Horde), sandbox execution, Releases, Signals, and supporting services. AX is explicitly shown as deferred future cloud execution; the Local demo identifies Docker as its sandbox runtime. All health, work, activity, and progress are explicitly synthetic. Nothing connects to production or performs promotions.

From the repository root:

```sh
python3 -m http.server 4173 --bind 127.0.0.1 --directory dashboard
```

Open http://127.0.0.1:4173. Select a work item to follow its current stage, pause or resume the simulation, or switch between independently reset foundry and local demo timelines. The environments use the same illustrative fixture, not environment-specific telemetry. A release item remains blocked on live tenant canary evidence. Other items cycle through the simplified pipeline; completed cycles count illustrative passes rather than unique shipped changes.

Run the state model tests:

```sh
node --test dashboard/model.test.mjs
```

The dashboard uses native HTML, CSS, and JavaScript modules with no third-party assets. It requires HTTP serving because browsers restrict local file module loading. It supports keyboard controls and reduced motion; the narrow-screen layout stacks sections. The proof of concept does not represent actual system health, persist state, authenticate users, or integrate service APIs. A real integration should supply a private authenticated, read-only aggregate feed and distinguish unknown telemetry from healthy services.
