# Machine setup

One-time configuration for a contributor machine that runs parallel Rust
checkouts. Paths below use macOS defaults; adjust the cache size to the machine's
disk budget and record the chosen value.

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

Write the size cap to the sccache config file
(`~/Library/Application Support/Mozilla.sccache/config` on macOS,
`~/.config/sccache/config` on Linux):

```toml
[cache.disk]
size = 32212254720  # 30 GiB
```

Restart the server so it reads the config, and check the cap:

```sh
sccache --stop-server; sccache --start-server
sccache --show-stats | grep 'Max cache size'
```

The cache does not share Rust dependencies between checkouts: it keys on
absolute paths, and `basedirs` gave no cross-checkout Rust hits on sccache 0.19.
It saves rebuilds of one checkout at the same path.
