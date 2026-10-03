# System CLI

`system` is the command-line application for installation and component integration. Its main entrypoint, local commands, and help live here. The existing `system-setup` package in `packages/system` builds the executable and owns reusable orchestration; worker and admission binaries belong to Delivery.

From the repository root, run `cargo run --locked --bin system -- --help`. Installed commands retain their existing behavior. `system resources export DIRECTORY` exports the embedded Compose, Helm, and example resources without needing a checkout. Private installation state must remain outside the entire source checkout.
