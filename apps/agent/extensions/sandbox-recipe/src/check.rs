//! The recipe check: the contract a repository's `.system/sandbox.Dockerfile` must
//! meet before a snapshot is built from it. Pure: it reads the recipe and, when
//! given, the repository tree; it runs nothing and opens no network connection.
use crate::dockerfile::{self, Instruction, Token};
use crate::ecosystem::{Ecosystem, Kind, classify};
use crate::{MAX_RECIPE_BYTES, env};
use serde::Serialize;
use std::collections::BTreeSet;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Severity {
    Error,
    Warning,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Finding {
    pub severity: Severity,
    /// Stable identifier, e.g. `copies-whole-tree`.
    pub code: &'static str,
    /// 1-based recipe line, when the finding is about one instruction.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub line: Option<usize>,
    pub message: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Report {
    /// No errors (warnings allowed).
    pub ok: bool,
    pub findings: Vec<Finding>,
    /// Repository paths the recipe copies, sorted.
    pub copied: Vec<String>,
    /// Ecosystems whose dependencies the recipe caches.
    pub ecosystems: Vec<Ecosystem>,
    /// The file looks like a Dockerfile that builds and runs the application, not a
    /// sandbox recipe.
    pub production_like: bool,
    /// Whether the repository tree was checked (manifests and lockfiles copied).
    pub tree_checked: bool,
}

/// The repository a recipe belongs to: its dependency files (see
/// [`crate::project_files`]) and whether a path exists.
pub trait Tree {
    fn dependency_files(&self) -> &[String];
    fn exists(&self, path: &str) -> bool;
}

/// Names that hold credentials; a recipe must never copy them into an image.
fn secret_path(path: &str) -> bool {
    let name = path.rsplit('/').next().unwrap_or(path);
    name.starts_with(".env")
        || matches!(
            name,
            ".npmrc"
                | ".pypirc"
                | ".netrc"
                | ".git-credentials"
                | "credentials"
                | "credentials.json"
        )
        || name.starts_with("id_rsa")
        || name.starts_with("id_ed25519")
        || name.ends_with(".pem")
        || name.ends_with(".key")
        || name.ends_with(".p12")
        || path.ends_with(".docker/config.json")
}

fn secret_name(name: &str) -> bool {
    let upper = name.to_ascii_uppercase();
    [
        "TOKEN",
        "SECRET",
        "PASSWORD",
        "PASSWD",
        "API_KEY",
        "PRIVATE_KEY",
        "CREDENTIAL",
    ]
    .iter()
    .any(|word| upper.contains(word))
}

struct Checker {
    findings: Vec<Finding>,
}

impl Checker {
    fn error(&mut self, code: &'static str, line: Option<usize>, message: impl Into<String>) {
        self.push(Severity::Error, code, line, message);
    }
    fn warn(&mut self, code: &'static str, line: Option<usize>, message: impl Into<String>) {
        self.push(Severity::Warning, code, line, message);
    }
    fn push(
        &mut self,
        severity: Severity,
        code: &'static str,
        line: Option<usize>,
        message: impl Into<String>,
    ) {
        self.findings.push(Finding {
            severity,
            code,
            line,
            message: message.into(),
        });
    }
}

/// Check `recipe` (the bytes of `.system/sandbox.Dockerfile`) and, when `tree` is
/// given, that it copies every manifest and lockfile of the ecosystems it caches.
pub fn check(recipe: &[u8], tree: Option<&dyn Tree>) -> Report {
    let mut checker = Checker {
        findings: Vec::new(),
    };
    let mut report = Report {
        ok: false,
        findings: Vec::new(),
        copied: Vec::new(),
        ecosystems: Vec::new(),
        production_like: false,
        tree_checked: tree.is_some(),
    };
    if recipe.len() > MAX_RECIPE_BYTES {
        checker.error("too-large", None, "The recipe is larger than 64 KiB.");
    } else if let Ok(text) = std::str::from_utf8(recipe) {
        check_text(&mut checker, &mut report, text, tree);
    } else {
        checker.error("not-utf8", None, "The recipe is not UTF-8 text.");
    }
    report.ok = !checker
        .findings
        .iter()
        .any(|f| f.severity == Severity::Error);
    report.findings = checker.findings;
    report
}

fn check_text(checker: &mut Checker, report: &mut Report, text: &str, tree: Option<&dyn Tree>) {
    let all = dockerfile::instructions(text);
    if all.is_empty() {
        checker.error("empty", None, "The recipe has no instructions.");
        return;
    }
    let froms: Vec<&Instruction> = all.iter().filter(|i| i.keyword == "FROM").collect();
    let base_declared = all
        .iter()
        .take_while(|i| i.keyword != "FROM")
        .any(|i| i.keyword == "ARG" && i.args.split(['=', ' ']).next() == Some("BASE"));
    if !base_declared {
        checker.error(
            "missing-arg-base",
            Some(all[0].line),
            "Start the recipe with `ARG BASE`: the builder passes the thread image as BASE.",
        );
    }
    let final_from = froms.last().copied();
    let from_base = final_from.is_some_and(|from| {
        matches!(
            from.args.split_whitespace().next(),
            Some("${BASE}" | "$BASE")
        )
    });
    if !from_base {
        checker.error(
            "not-from-base",
            final_from.map(|f| f.line),
            "The last stage must be `FROM ${BASE}`: a snapshot extends the thread image; it does \
             not start from another image.",
        );
    }
    for extra in &froms[..froms.len().saturating_sub(1)] {
        checker.warn(
            "extra-stage",
            Some(extra.line),
            "Earlier stages are allowed only to prepare files the last stage copies with --from.",
        );
    }
    let final_start = final_from.map_or(0, |from| from.line);
    let final_stage: Vec<&Instruction> = all.iter().filter(|i| i.line >= final_start).collect();
    let mut runtime_change = false;
    for instruction in &final_stage {
        match instruction.keyword.as_str() {
            "USER" | "ENTRYPOINT" | "CMD" | "ENV" | "SHELL" => {
                runtime_change = true;
                checker.error(
                    "changes-runtime",
                    Some(instruction.line),
                    format!(
                        "Remove `{}`: a snapshot must start exactly like the thread image. Put \
                         tools in /usr/local/bin and variables in /etc/system/sandbox.env.",
                        instruction.keyword
                    ),
                );
            }
            "EXPOSE" | "HEALTHCHECK" | "VOLUME" | "STOPSIGNAL" => {
                runtime_change = true;
                checker.warn(
                    "runs-an-application",
                    Some(instruction.line),
                    format!(
                        "`{}` is for running an application; a sandbox recipe only prepares tools \
                         and dependency caches.",
                        instruction.keyword
                    ),
                );
            }
            _ => {}
        }
    }
    if let Some(workdir) = final_stage.iter().rev().find(|i| i.keyword == "WORKDIR")
        && workdir.args.trim() != "/sandbox"
    {
        checker.error(
            "workdir",
            Some(workdir.line),
            "End with `WORKDIR /sandbox`: the sandbox policy makes the image's working directory \
             writable, so any other makes /sandbox read-only.",
        );
    }
    for instruction in &all {
        if matches!(instruction.keyword.as_str(), "ARG" | "ENV") {
            let name = instruction
                .args
                .split(['=', ' '])
                .next()
                .unwrap_or_default();
            if secret_name(name) {
                checker.error(
                    "secret-arg",
                    Some(instruction.line),
                    format!(
                        "`{name}` looks like a credential. Never pass secrets as ARG or ENV: they \
                         stay in the image history."
                    ),
                );
            }
        }
    }
    let whole_tree = check_copies(checker, report, &all);
    check_sandbox_env(checker, &all);
    if !text.contains("/etc/system/sandbox.verify") {
        checker.warn(
            "no-verify",
            None,
            "Add /etc/system/sandbox.verify: an executable the builder runs offline in the \
             repository checkout to prove the caches are complete.",
        );
    }
    if text.contains("/sandbox/") && !text.contains("1000:1000") {
        checker.warn(
            "ownership",
            None,
            "Files under /sandbox must belong to the sandbox user: `chown -R 1000:1000` the \
             caches you fill.",
        );
    }
    report.production_like = !from_base && (whole_tree || runtime_change);
    if let Some(tree) = tree {
        check_tree(checker, report, tree);
    }
}

/// Check every build-context source; returns whether the recipe reads the whole tree.
fn check_copies(checker: &mut Checker, report: &mut Report, all: &[Instruction]) -> bool {
    let mut copied = BTreeSet::new();
    let mut whole_tree = false;
    for instruction in all {
        let line = Some(instruction.line);
        if instruction.keyword == "RUN"
            && instruction.args.contains("--mount")
            && instruction.args.contains("type=bind")
        {
            whole_tree = true;
            checker.error(
                "bind-mount",
                line,
                "Do not bind-mount the build context: copy the manifests and lockfiles you need.",
            );
        }
        if !matches!(instruction.keyword.as_str(), "COPY" | "ADD") {
            continue;
        }
        let Some(copy) = dockerfile::copy(instruction) else {
            continue;
        };
        for source in copy.sources {
            if source.starts_with("<<") || source.contains("://") {
                continue; // A heredoc is in the recipe; a URL is outside the repository.
            }
            let path = source.trim_start_matches("./").trim_end_matches('/');
            if path.is_empty() || path == "." {
                whole_tree = true;
                checker.error(
                    "copies-whole-tree",
                    line,
                    "Do not copy the whole repository (`COPY . …`): threads clone the source. Copy \
                     only the manifests and lockfiles the dependency step reads, so a code-only \
                     commit keeps the snapshot.",
                );
            } else if path.contains(['*', '?', '[']) {
                whole_tree = true;
                checker.error(
                    "wildcard",
                    line,
                    format!(
                        "`{source}` is a wildcard: name each manifest and lockfile explicitly."
                    ),
                );
            } else if path.starts_with('/') || path.split('/').any(|part| part == "..") {
                checker.error(
                    "outside-context",
                    line,
                    format!("`{source}` is outside the repository."),
                );
            } else if secret_path(path) {
                checker.error(
                    "copies-secret",
                    line,
                    format!(
                        "`{source}` may hold credentials; never copy secrets into a snapshot. Use \
                         a BuildKit secret mount for a token a download needs."
                    ),
                );
            } else {
                if classify(path).is_none() {
                    checker.warn(
                        "copies-source",
                        line,
                        format!(
                            "`{path}` is not a manifest, lockfile or version pin, so every change \
                             to it rebuilds the snapshot. Only a project without a linked \
                             repository puts its source in the image."
                        ),
                    );
                }
                copied.insert(path.to_owned());
            }
        }
    }
    report.copied = copied.into_iter().collect();
    report.ecosystems = report
        .copied
        .iter()
        .filter_map(|path| classify(path))
        .filter(|(_, kind)| *kind != Kind::Pin)
        .map(|(ecosystem, _)| ecosystem)
        .collect::<BTreeSet<_>>()
        .into_iter()
        .collect();
    whole_tree
}

fn is_copied(copied: &[String], path: &str) -> bool {
    copied.iter().any(|c| {
        c == path
            || path
                .strip_prefix(c.as_str())
                .is_some_and(|rest| rest.starts_with('/'))
    })
}

fn check_tree(checker: &mut Checker, report: &mut Report, tree: &dyn Tree) {
    for path in &report.copied {
        if !tree.exists(path) {
            checker.error(
                "missing-path",
                None,
                format!("`{path}` is copied but is not in the repository."),
            );
        }
    }
    let mut covered: BTreeSet<Ecosystem> = report.ecosystems.iter().copied().collect();
    for path in tree.dependency_files() {
        if let Some((ecosystem, kind)) = classify(path)
            && kind != Kind::Pin
            && is_copied(&report.copied, path)
        {
            covered.insert(ecosystem);
        }
    }
    let mut uncovered: BTreeSet<Ecosystem> = BTreeSet::new();
    for path in tree.dependency_files() {
        let Some((ecosystem, kind)) = classify(path) else {
            continue;
        };
        if is_copied(&report.copied, path) {
            continue;
        }
        if !covered.contains(&ecosystem) {
            uncovered.insert(ecosystem);
            continue;
        }
        match kind {
            Kind::Pin => checker.warn(
                "pin-not-copied",
                None,
                format!("`{path}` pins a toolchain version; install that version in the recipe."),
            ),
            Kind::Manifest | Kind::Lockfile => checker.error(
                "not-copied",
                None,
                format!(
                    "`{path}` is not copied, so its dependencies are not cached and threads \
                     download them. Copy it to the same relative path before the dependency step."
                ),
            ),
        }
    }
    for ecosystem in uncovered {
        checker.warn(
            "ecosystem-not-covered",
            None,
            format!(
                "The repository has {} files the recipe does not cache; threads cannot download \
                 those dependencies.",
                ecosystem.label()
            ),
        );
    }
    report.ecosystems = covered.into_iter().collect();
}

/// Text written to `/etc/system/sandbox.env` that can be read without running the
/// recipe: `printf`, `echo` or `cat <<EOF` redirected to it, or a `COPY` heredoc.
/// `None` for a write whose content depends on the shell.
fn sandbox_env_writes(instruction: &Instruction) -> Vec<Option<String>> {
    let mut writes = Vec::new();
    if matches!(instruction.keyword.as_str(), "COPY" | "ADD") {
        if let Some(copy) = dockerfile::copy(instruction)
            && copy.destination == env::FILE
        {
            for source in &copy.sources {
                let word = source
                    .trim_start_matches("<<")
                    .trim_start_matches('-')
                    .trim_matches(['\'', '"']);
                writes.push(
                    instruction
                        .heredocs
                        .iter()
                        .find(|(w, _)| w == word)
                        .map(|(_, body)| body.clone()),
                );
            }
        }
        return writes;
    }
    if instruction.keyword != "RUN" || !instruction.args.contains(env::FILE) {
        return writes;
    }
    let tokens = dockerfile::tokens(&instruction.args);
    for command in dockerfile::commands(&tokens) {
        let redirect = command.windows(2).position(|pair| {
            matches!(&pair[0], Token::Op(op) if op == ">" || op == ">>")
                && matches!(&pair[1], Token::Word { text, .. } if text == env::FILE)
        });
        let Some(redirect) = redirect else {
            if command
                .iter()
                .any(|t| matches!(t, Token::Word { text, .. } if text.contains(env::FILE)))
            {
                writes.push(None); // tee, sed -i, cp …: not read statically.
            }
            continue;
        };
        let mut words = command.to_vec();
        words.drain(redirect..redirect + 2);
        writes.push(static_output(&words, instruction));
    }
    writes
}

fn static_output(command: &[Token], instruction: &Instruction) -> Option<String> {
    let mut words = Vec::new();
    for token in command {
        match token {
            Token::Word { expands: true, .. } | Token::Op(_) => return None,
            Token::Word { text, .. } => words.push(text.as_str()),
        }
    }
    let (program, args) = words.split_first()?;
    match *program {
        "printf" => {
            let (format, args) = args.split_first()?;
            if args.is_empty() {
                (!format.replace("%%", "").contains('%')).then(|| unescape(format))
            } else if *format == r"%s\n" {
                Some(args.iter().map(|a| format!("{a}\n")).collect())
            } else {
                None
            }
        }
        "echo" => {
            let (escapes, args) = match args.first() {
                Some(&"-e") => (true, &args[1..]),
                Some(&"-n") => return None,
                _ => (false, args),
            };
            let text = format!("{}\n", args.join(" "));
            Some(if escapes { unescape(&text) } else { text })
        }
        "cat" => {
            let marker = args.iter().find(|a| a.starts_with("<<"))?;
            let word = marker
                .trim_start_matches("<<")
                .trim_start_matches('-')
                .trim_matches(['\'', '"']);
            instruction
                .heredocs
                .iter()
                .find(|(w, _)| w == word)
                .map(|(_, body)| body.clone())
        }
        _ => None,
    }
}

fn unescape(text: &str) -> String {
    text.replace(r"\n", "\n")
        .replace(r"\t", "\t")
        .replace("%%", "%")
        .replace(r"\\", "\\")
}

fn check_sandbox_env(checker: &mut Checker, all: &[Instruction]) {
    for instruction in all {
        for write in sandbox_env_writes(instruction) {
            let line = Some(instruction.line);
            let Some(content) = write else {
                checker.warn(
                    "sandbox-env-unchecked",
                    line,
                    "This write to /etc/system/sandbox.env depends on the shell, so it was not \
                     checked. Prefer printf with literal KEY=VALUE lines.",
                );
                continue;
            };
            match env::parse(content.as_bytes()) {
                Err(reason) => checker.error(
                    "sandbox-env",
                    line,
                    format!("/etc/system/sandbox.env would be ignored: {reason}."),
                ),
                Ok(parsed) => {
                    let lines: Vec<&str> = content.lines().collect();
                    for skipped in parsed.skipped {
                        let entry = lines.get(skipped.line - 1).copied().unwrap_or_default();
                        checker.error(
                            "sandbox-env",
                            line,
                            format!(
                                "/etc/system/sandbox.env entry `{}` would be skipped: {}.",
                                entry.trim(),
                                skipped.reason
                            ),
                        );
                    }
                }
            }
        }
    }
}

/// One line per finding, for people: `error[code] line N: message`.
pub fn human(report: &Report) -> String {
    let mut out = String::new();
    for finding in &report.findings {
        let severity = match finding.severity {
            Severity::Error => "error",
            Severity::Warning => "warning",
        };
        let line = finding
            .line
            .map(|l| format!(" line {l}"))
            .unwrap_or_default();
        out.push_str(&format!(
            "{severity}[{}]{line}: {}\n",
            finding.code, finding.message
        ));
    }
    let errors = report
        .findings
        .iter()
        .filter(|f| f.severity == Severity::Error)
        .count();
    let warnings = report.findings.len() - errors;
    out.push_str(&format!(
        "{}: {errors} error(s), {warnings} warning(s){}\n",
        if report.ok {
            "recipe ok"
        } else {
            "recipe refused"
        },
        if report.tree_checked {
            ""
        } else {
            " (repository files not checked)"
        }
    ));
    out
}
