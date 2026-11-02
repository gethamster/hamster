# Machine setup

One-time configuration for a contributor machine that runs parallel Rust
checkouts. Paths below use macOS defaults; adjust the pool location, slot count,
and cache size to the machine's disk budget and record the chosen values.

## Cargo

Install sccache (`brew install sccache` or `cargo install sccache --locked`) and
merge into `~/.cargo/config.toml`, preserving existing entries:

```toml
[build]
rustc-wrapper = "sccache"
```

The repository's `.cargo/config.toml` supplies the debug-info and incremental
settings. To apply them to other projects too, copy its `[build]` and
`[profile.dev]` entries into this file.

## sccache

Write the size cap and slot pool to the sccache config file
(`~/Library/Application Support/Mozilla.sccache/config` on macOS,
`~/.config/sccache/config` on Linux). Each slot root needs a trailing slash.

```toml
basedirs = [
  "/Users/<you>/dev/slots/1/",
  "/Users/<you>/dev/slots/2/",
  # one entry per slot
]

[cache.disk]
size = 32212254720  # 30 GiB
```

Create the pool directory, then restart the server so it reads the config:

```sh
mkdir -p ~/dev/slots
sccache --stop-server; sccache --start-server
sccache --show-stats | grep -E 'Base directories|Max cache size'
```

## Verify sharing

Build the same project in two slots and compare:

```sh
sccache --zero-stats
(cd ~/dev/slots/2 && cargo build)
sccache --show-stats | grep -E '^Cache (hits|misses) '
```

Most dependency compilations of the second build should be cache hits. A build
whose checkout or `CARGO_TARGET_DIR` lies outside the listed slots misses every
dependency, which is the expected sign of a checkout placed outside the pool.
