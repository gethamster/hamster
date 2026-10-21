use std::path::Path;

#[test]
fn helper_build_context_contains_compiled_catalog_inputs() {
    let recipe = include_str!("../../../delivery/containers/delivery-tools/Dockerfile");
    let copies: Vec<_> = recipe
        .lines()
        .filter_map(|line| line.strip_prefix("COPY "))
        .filter(|line| !line.starts_with("--from="))
        .map(|line| line.split_whitespace().collect::<Vec<_>>())
        .collect();
    for input in [
        "distribution/catalogs/component-catalog.v1.json",
        "distribution/catalogs/legacy-bindings.v1.json",
    ] {
        assert!(
            Path::new(env!("SYSTEM_REPOSITORY_ROOT"))
                .join(input)
                .is_file()
        );
        assert!(
            copies.iter().any(|copy| {
                let destination = copy.last().unwrap().trim_start_matches("./");
                copy[..copy.len() - 1].iter().any(|source| {
                    let source = source.trim_start_matches("./");
                    input == source && destination == source
                        || input.starts_with(&format!("{source}/")) && destination == source
                })
            }),
            "compiled input {input} is absent or relocated in the helper build context"
        );
    }
}

#[test]
fn host_delivery_retains_pinned_build_tools_outside_persistent_cargo_cache() {
    let recipe = include_str!("../../../delivery/containers/host-docker/Dockerfile");
    let cli = recipe
        .lines()
        .find_map(|line| line.strip_prefix("ARG DOCKER_CLI_IMAGE="))
        .expect("host Delivery requires an immutable Docker CLI input");
    let (name, digest) = cli.split_once("@sha256:").unwrap();
    assert_eq!(name, "docker:29.4.0-cli");
    assert_eq!(digest.len(), 64);
    assert!(digest.bytes().all(|byte| byte.is_ascii_hexdigit()));
    assert!(recipe.contains("FROM ${DOCKER_CLI_IMAGE} AS docker_cli"));
    assert!(recipe.contains("RUN rustup component add --toolchain 1.98.1 rustfmt clippy"));
    for input in [
        "https://github.com/cli/cli/releases/download/v2.102.0/gh_2.102.0_linux_${TARGETARCH}.tar.gz",
        "bb766f710eef8ede859c18578c72c327597cd4c8a85b06001b1f3843c6019386",
        "7862c86c72f43df3a2d93ddde6f473285b4e2af61b494849846827e513ef6484",
        "sha256sum -c -",
        "/out/gh release verify --help",
        "/out/gh release verify-asset --help",
    ] {
        assert!(
            recipe.contains(input),
            "missing verified GitHub CLI input: {input}"
        );
    }

    // Preserve the owning Delivery runtime rather than replacing it with a builder.
    let runtime = recipe
        .split_once("FROM ${DELIVERY_IMAGE} AS runtime\n")
        .unwrap()
        .1;
    for (stage, source, destination) in [
        ("helper_build", "/usr/local/rustup", "/usr/local/rustup"),
        ("github_cli", "/out/gh", "/usr/local/bin/gh"),
        (
            "helper_build",
            "/usr/local/cargo/bin",
            "/usr/local/cargo/bin",
        ),
        (
            "docker_cli",
            "/usr/local/bin/docker",
            "/usr/local/bin/docker",
        ),
        (
            "docker_cli",
            "/usr/local/libexec/docker/cli-plugins",
            "/usr/local/libexec/docker/cli-plugins",
        ),
    ] {
        assert!(
            runtime.contains(&format!("COPY --from={stage} {source} {destination}")),
            "missing owning runtime tool copy: {source}"
        );
    }
    let runtime = runtime.replace("\\\n", " ");
    for dependency in ["build-essential", "pkg-config", "libssl-dev"] {
        assert!(
            runtime.split_whitespace().any(|word| word == dependency),
            "missing native compilation/collection dependency: {dependency}"
        );
    }
    for binding in [
        "RUSTUP_HOME=/usr/local/rustup",
        "RUSTUP_TOOLCHAIN=1.98.1",
        "CARGO_HOME=/home/horde/.cargo",
        "PATH=/usr/local/lib/system-rust/bin:/usr/local/cargo/bin:",
    ] {
        assert!(
            runtime.contains(binding),
            "missing runtime binding: {binding}"
        );
    }
    let composition = include_str!("../../../delivery/compose/host-docker.json");
    assert!(composition.contains("\"CARGO_HOME\": \"/home/horde/.cargo\""));
    assert!(composition.contains("\"target\": \"/home/horde/.cargo\""));
    assert!(!runtime.contains("COPY --from=helper_build /usr/local/cargo/bin /home/horde/.cargo"));
    assert!(runtime.contains("RUN chmod -R go-w /usr/local/rustup /usr/local/cargo/bin"));
    assert!(runtime.contains("ENTRYPOINT [\"/usr/local/bin/system-delivery\"]"));
    assert!(!runtime.contains("/usr/local/bin/dockerd"));
    assert!(runtime.contains(
        "COPY delivery/containers/host-docker/horde-local.sh /usr/local/bin/horde-local"
    ));
    assert!(
        runtime.contains("chmod 755 /usr/local/bin/system-delivery /usr/local/bin/horde-local")
    );
    assert!(runtime.contains("/usr/local/rustup/toolchains/1.98.1-${rust_arch}-unknown-linux-gnu"));
}

#[test]
fn host_delivery_launcher_preserves_the_existing_cache_configuration_and_argv() {
    let launcher = std::fs::read_to_string(
        Path::new(env!("SYSTEM_REPOSITORY_ROOT"))
            .join("delivery/containers/host-docker/horde-local.sh"),
    )
    .expect("System must retain the launcher required by entrypoint and provision");
    for required in [
        "#!/bin/sh",
        "set -eu",
        "mkdir -p \"$HOME/.cargo\"",
        "if [ ! -e \"$HOME/.cargo/config.toml\" ]; then",
        "target-dir = \"/cache/target\"",
        "exec /usr/local/bin/horde \"$@\"",
    ] {
        assert!(
            launcher.contains(required),
            "missing launcher behavior: {required}"
        );
    }
}
