use super::*;
use std::path::PathBuf;

fn repository() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../../../..")
}

fn checked(dir: &Path) -> Report {
    let recipe = std::fs::read(dir.join(RECIPE_PATH)).unwrap();
    check(&recipe, Some(&DirTree::open(dir).unwrap()))
}

fn codes(report: &Report, severity: Severity) -> Vec<&'static str> {
    report
        .findings
        .iter()
        .filter(|f| f.severity == severity)
        .map(|f| f.code)
        .collect()
}

fn recipe_only(text: &str) -> Report {
    check(text.as_bytes(), None)
}

#[test]
fn system_recipe_copies_every_manifest_and_lockfile() {
    let report = checked(&repository());
    assert!(report.ok, "{}", human(&report));
    assert_eq!(report.ecosystems, [Ecosystem::Rust, Ecosystem::Node]);
    // The Go probes are not System's toolchain; the check says so without refusing.
    assert!(codes(&report, Severity::Warning).contains(&"ecosystem-not-covered"));
    // Only manifests and lockfiles, so a code-only commit keeps the snapshot.
    assert!(
        report.copied.iter().all(|path| classify(path).is_some()),
        "{:?}",
        report.copied
    );
}

#[test]
fn example_recipes_pass() {
    for name in ["notes", "hello-node", "hello-python", "hello-go"] {
        let report = checked(&repository().join("examples/local-projects").join(name));
        assert!(report.ok, "{name}: {}", human(&report));
        assert!(!report.production_like, "{name}");
    }
    // Projects without a linked repository copy their source too: allowed, with a warning.
    let notes = checked(&repository().join("examples/local-projects/notes"));
    assert!(codes(&notes, Severity::Warning).contains(&"copies-source"));
    for name in ["hello-python", "hello-go"] {
        let report = checked(&repository().join("examples/local-projects").join(name));
        assert!(report.findings.is_empty(), "{name}: {}", human(&report));
    }
}

const GOOD: &str = "ARG BASE\nFROM ${BASE}\nCOPY Cargo.toml Cargo.lock /tmp/deps/\n\
    RUN cargo fetch && chown -R 1000:1000 /sandbox/.cargo \
    && mv /sandbox/.cargo /usr/local/share/system-minion/seed/.cargo\n\
    RUN printf 'CARGO_HOME=/sandbox/.cargo\\n' >> /etc/system/sandbox.env\n\
    RUN touch /etc/system/sandbox.verify\nWORKDIR /sandbox\n";

#[test]
fn a_minimal_recipe_passes_without_findings() {
    let report = recipe_only(GOOD);
    assert!(
        report.ok && report.findings.is_empty(),
        "{}",
        human(&report)
    );
    assert_eq!(report.copied, ["Cargo.lock", "Cargo.toml"]);
    assert_eq!(report.ecosystems, [Ecosystem::Rust]);
}

#[test]
fn refuses_each_contract_violation() {
    for (recipe, code) in [
        (GOOD.replace("ARG BASE\n", ""), "missing-arg-base"),
        (
            GOOD.replace("FROM ${BASE}", "FROM rust:1.98"),
            "not-from-base",
        ),
        (
            GOOD.replace("Cargo.toml Cargo.lock", "."),
            "copies-whole-tree",
        ),
        (GOOD.replace("Cargo.toml Cargo.lock", "*.toml"), "wildcard"),
        (
            GOOD.replace("Cargo.toml Cargo.lock", "../shared"),
            "outside-context",
        ),
        (
            GOOD.replace("Cargo.toml Cargo.lock", ".env"),
            "copies-secret",
        ),
        (
            GOOD.replace(
                "RUN cargo fetch",
                "RUN --mount=type=bind,target=/s cargo fetch",
            ),
            "bind-mount",
        ),
        (GOOD.replace("WORKDIR /sandbox", "WORKDIR /app"), "workdir"),
        (format!("{GOOD}USER 1000\n"), "changes-runtime"),
        (format!("{GOOD}ENV PATH=/x\n"), "changes-runtime"),
        (format!("{GOOD}ARG GITHUB_TOKEN\n"), "secret-arg"),
        (GOOD.replace("CARGO_HOME=", "PATH="), "sandbox-env"),
        (
            GOOD.replace("CARGO_HOME=/sandbox/.cargo", "GITHUB_TOKEN=x"),
            "sandbox-env",
        ),
        (
            format!("# syntax=docker/dockerfile:1\n{GOOD}"),
            "parser-directive",
        ),
        (format!("# escape=`\n{GOOD}"), "parser-directive"),
    ] {
        let report = recipe_only(&recipe);
        assert!(!report.ok, "{code}: {}", human(&report));
        assert!(
            codes(&report, Severity::Error).contains(&code),
            "{code}: {}",
            human(&report)
        );
    }
    assert!(!check(&[0xff, 0xfe], None).ok);
    assert!(!check(&vec![b'#'; MAX_RECIPE_BYTES + 1], None).ok);
}

#[test]
fn reads_sandbox_env_from_echo_printf_and_heredocs() {
    let bad = |write: &str| {
        let report = recipe_only(&GOOD.replace(
            "RUN printf 'CARGO_HOME=/sandbox/.cargo\\n' >> /etc/system/sandbox.env",
            write,
        ));
        codes(&report, Severity::Error).contains(&"sandbox-env")
    };
    assert!(bad("RUN echo LD_PRELOAD=/x.so > /etc/system/sandbox.env"));
    assert!(bad(
        "RUN printf '%s\\n' GOMODCACHE=/go HOME=/x > /etc/system/sandbox.env"
    ));
    assert!(bad(
        "COPY <<EOF /etc/system/sandbox.env\nA=1\nSSL_CERT_FILE=/x\nEOF"
    ));
    assert!(bad(
        "RUN cat > /etc/system/sandbox.env <<'EOF'\nlower=1\nEOF"
    ));
    assert!(!bad(
        "RUN mkdir -p /etc/system && echo GOMODCACHE=/go > /etc/system/sandbox.env"
    ));
    let shell = recipe_only(&GOOD.replace("'CARGO_HOME=/sandbox/.cargo\\n'", "\"A=$HOME\\n\""));
    assert!(shell.ok);
    assert!(codes(&shell, Severity::Warning).contains(&"sandbox-env-unchecked"));
}

#[test]
fn explains_a_production_dockerfile() {
    let report = recipe_only(
        "FROM node:22-slim\nWORKDIR /app\nCOPY . .\nRUN npm ci\nEXPOSE 3000\nCMD [\"node\", \"index.js\"]\n",
    );
    assert!(!report.ok);
    assert!(report.production_like);
    let errors = codes(&report, Severity::Error);
    for code in [
        "missing-arg-base",
        "not-from-base",
        "copies-whole-tree",
        "changes-runtime",
        "workdir",
    ] {
        assert!(errors.contains(&code), "{code}: {}", human(&report));
    }
}

#[test]
fn requires_every_manifest_and_lockfile_of_a_cached_ecosystem() {
    let root = crate::Scratch::new();
    for file in [
        "Cargo.toml",
        "Cargo.lock",
        "crates/a/Cargo.toml",
        "rust-toolchain.toml",
        "web/package.json",
        "src/main.rs",
    ] {
        let path = root.path().join(file);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, "").unwrap();
    }
    let tree = DirTree::open(root.path()).unwrap();
    let report = check(GOOD.as_bytes(), Some(&tree));
    assert!(!report.ok);
    let not_copied: Vec<&str> = report
        .findings
        .iter()
        .filter(|f| f.code == "not-copied")
        .map(|f| f.message.as_str())
        .collect();
    assert_eq!(not_copied.len(), 1, "{}", human(&report));
    assert!(not_copied[0].contains("crates/a/Cargo.toml"));
    let warnings = codes(&report, Severity::Warning);
    assert!(warnings.contains(&"pin-not-copied") && warnings.contains(&"ecosystem-not-covered"));
    // A missing lockfile, and a copied path that does not exist.
    std::fs::remove_file(root.path().join("Cargo.lock")).unwrap();
    let report = check(GOOD.as_bytes(), Some(&DirTree::open(root.path()).unwrap()));
    assert!(codes(&report, Severity::Error).contains(&"missing-path"));
    let with_lock = GOOD.replace("Cargo.toml Cargo.lock", "Cargo.toml crates/a/Cargo.toml");
    std::fs::write(root.path().join("Cargo.lock"), "").unwrap();
    let report = check(
        with_lock.as_bytes(),
        Some(&DirTree::open(root.path()).unwrap()),
    );
    let missing: Vec<&str> = report
        .findings
        .iter()
        .filter(|f| f.code == "not-copied")
        .map(|f| f.message.as_str())
        .collect();
    assert!(
        missing.len() == 1 && missing[0].contains("`Cargo.lock`"),
        "{}",
        human(&report)
    );
}

#[test]
fn context_paths_are_what_the_recipe_copies() {
    let read = |path: &str| std::fs::read_to_string(repository().join(path)).unwrap();
    assert_eq!(
        context_paths(&read(
            "examples/local-projects/notes/.system/sandbox.Containerfile"
        ))
        .unwrap(),
        [
            ".gitignore",
            "Cargo.lock",
            "Cargo.toml",
            "rust-toolchain.toml",
            "src"
        ]
    );
    assert_eq!(
        context_paths(&read(
            "examples/local-projects/hello-node/.system/sandbox.Containerfile"
        ))
        .unwrap(),
        [
            ".gitignore",
            "index.js",
            "package-lock.json",
            "package.json",
            "test"
        ]
    );
    // Flags, the JSON form and continued lines; other stages and heredocs are skipped.
    let recipe = "COPY --chown=1:1 ./Cargo.lock \\\n  web/ /a/\n\
                  ADD [\"x y\", \"/b\"]\nCOPY --from=build /out /c\nCOPY <<EOF /d\n";
    assert_eq!(context_paths(recipe).unwrap(), ["Cargo.lock", "web", "x y"]);
    // Anything that may read the whole context hashes the whole repository.
    for whole in [
        "COPY . /app",
        "COPY src/*.rs /app/",
        "COPY ../shared /x",
        "RUN --mount=type=bind,target=/s make",
    ] {
        assert_eq!(context_paths(whole), None, "{whole}");
    }
}

#[test]
fn a_bind_mount_from_a_named_context_reads_nothing_of_the_repository() {
    assert!(!crate::binds_context(
        "--mount=type=bind,from=gitdeps,target=/gitdeps cargo fetch"
    ));
    assert!(!crate::binds_context(
        "--mount=type=secret,id=github_token cargo fetch"
    ));
    assert!(crate::binds_context("--mount=type=bind,target=/s make"));
    assert!(crate::binds_context("--mount=target=/s make"));
    let recipe = "ARG BASE\nFROM ${BASE}\nCOPY Cargo.toml Cargo.lock /tmp/deps/\nRUN --mount=type=bind,from=gitdeps,target=/gitdeps cargo fetch\n";
    assert_eq!(
        crate::context_paths(recipe),
        Some(vec!["Cargo.lock".to_owned(), "Cargo.toml".to_owned()])
    );
}

#[test]
fn refuses_inputs_other_than_the_repository_and_earlier_stages() {
    let run = |flags: &str| GOOD.replace("RUN cargo fetch", &format!("RUN {flags} cargo fetch"));
    for (recipe, code) in [
        (run("--mount=type=secret,id=npm_token"), "mount"),
        (run("--mount=type=secret,target=/run/secrets/x"), "mount"),
        (run("--mount=type=ssh"), "mount"),
        (run("--mount=type=cache,target=/root/.cargo"), "mount"),
        (run("--mount=type=cache,id=shared,target=/x"), "mount"),
        (run("--mount=type=bind,from=alpine,target=/x"), "mount"),
        (run("--mount=type=BIND,target=/x"), "mount"),
        (run("--mount=source=.,target=/x"), "bind-mount"),
        (
            format!("{GOOD}COPY --from=busybox:latest /bin/sh /x\n"),
            "copy-from-image",
        ),
        (
            format!("{GOOD}ADD https://example.com/tool.tgz /tmp/\n"),
            "add-remote",
        ),
        (
            format!("{GOOD}ADD git@github.com:o/r.git /tmp/r\n"),
            "add-remote",
        ),
    ] {
        let report = recipe_only(&recipe);
        assert!(
            codes(&report, Severity::Error).contains(&code),
            "{code}: {recipe}\n{}",
            human(&report)
        );
    }
    // An earlier stage, by name or index, the operator's GitHub token and a tmpfs.
    let staged = GOOD.replace(
        "ARG BASE\nFROM ${BASE}\n",
        "ARG BASE\nFROM scratch AS gitdeps\nFROM ${BASE}\n",
    );
    for recipe in [
        staged.replace(
            "RUN cargo fetch",
            "RUN --mount=type=bind,from=gitdeps,target=/g --mount=type=secret,id=github_token,required=true --mount=type=tmpfs,target=/t cargo fetch",
        ),
        format!("{staged}COPY --from=gitdeps /x /y\nCOPY --from=0 /x /z\n"),
    ] {
        let report = recipe_only(&recipe);
        assert!(report.ok, "{recipe}\n{}", human(&report));
    }
}

#[test]
fn reads_heredocs_as_buildkit_does_and_refuses_what_it_cannot_read() {
    // Quoted `<<` and shell arithmetic open no heredoc: the next line is an instruction.
    for run in ["RUN echo \"<<EOF\" && echo $((1<<4))", "RUN echo '<<X'"] {
        let report = recipe_only(&format!("{GOOD}{run}\nUSER root\n"));
        assert!(
            codes(&report, Severity::Error).contains(&"changes-runtime"),
            "{run}: {}",
            human(&report)
        );
    }
    for recipe in [
        format!("{GOOD}RUN cat <<EOF\nUSER root\n"),
        format!("{GOOD}RUN cat <<EOF>/x\nhi\nEOF\n"),
    ] {
        let report = recipe_only(&recipe);
        assert!(
            codes(&report, Severity::Error).contains(&"heredoc"),
            "{recipe}: {}",
            human(&report)
        );
    }
}
