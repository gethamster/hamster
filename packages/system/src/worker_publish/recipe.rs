//! Conservative Dockerfile base-image validation for fresh worker publication.
//! This does not attest shell commands, package downloads, or build isolation.
use super::valid_image;
use anyhow::{Result, anyhow, ensure};
use std::{
    collections::HashSet, fs::OpenOptions, io::Read, os::unix::fs::OpenOptionsExt, path::Path,
};

const MAX_BYTES: usize = 64 * 1024;
const MAX_INSTRUCTIONS: usize = 1024;
const UNSUPPORTED: &str = "unsupported publication recipe: use ordinary Dockerfile stages without frontend directives, heredocs, or image-pull flags";
const BASES: &str = "publication recipe must use the policy-pinned builder and runtime images; replace mutable, foreign, or unresolved FROM images";
const SOURCES: &str = "publication recipe image sources must reference an earlier committed build stage, not an external image or dynamic context";

#[derive(Clone)]
struct Stage {
    name: Option<String>,
    base: String,
    uses_builder: bool,
}
struct Parser<'a> {
    builder: &'a str,
    runtime: &'a str,
    arguments: HashSet<String>,
    stages: Vec<Stage>,
}

pub(super) fn validate(root: &Path, dockerfile: &str, builder: &str, runtime: &str) -> Result<()> {
    let path = root.join(dockerfile);
    ensure!(
        path.canonicalize()?.starts_with(root.canonicalize()?),
        "publication recipe must remain inside the committed archive"
    );
    let mut file = OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(path)
        .map_err(|_| anyhow!("publication recipe must be a regular committed file"))?;
    ensure!(
        file.metadata()?.is_file(),
        "publication recipe must be a regular committed file"
    );
    let mut bytes = Vec::new();
    file.by_ref()
        .take((MAX_BYTES + 1) as u64)
        .read_to_end(&mut bytes)?;
    ensure!(
        bytes.len() <= MAX_BYTES,
        "publication recipe exceeds the supported 64 KiB bound"
    );
    let text =
        std::str::from_utf8(&bytes).map_err(|_| anyhow!("publication recipe must be UTF-8"))?;
    validate_text(text, builder, runtime)
}

pub(super) fn validate_text(text: &str, builder: &str, runtime: &str) -> Result<()> {
    ensure!(
        text.len() <= MAX_BYTES
            && !text
                .chars()
                .any(|c| c.is_control() && !matches!(c, '\n' | '\r' | '\t')),
        "publication recipe is outside the supported text bounds"
    );
    let instructions = instructions(text)?;
    let mut parser = Parser {
        builder,
        runtime,
        arguments: HashSet::new(),
        stages: Vec::new(),
    };
    for instruction in instructions {
        parser.instruction(&instruction)?;
    }
    ensure!(
        parser.stages.first().is_some_and(|s| s.base == builder)
            && parser
                .stages
                .last()
                .is_some_and(|s| s.base == runtime && s.uses_builder),
        "publication recipe must start with the policy builder and finish with the policy runtime using a builder-stage artifact"
    );
    Ok(())
}

fn instructions(text: &str) -> Result<Vec<String>> {
    let mut result = Vec::new();
    let mut pending = String::new();
    for physical in text.lines() {
        let line = physical.strip_suffix('\r').unwrap_or(physical).trim();
        ensure!(
            !line.contains('\r'),
            "unsupported publication recipe line ending"
        );
        if line.starts_with('#') {
            directive(line)?;
            continue;
        }
        if line.is_empty() {
            continue;
        }
        let continuation = line.ends_with('\\');
        let content = if continuation {
            &line[..line.len() - 1]
        } else {
            line
        };
        ensure!(
            !content.ends_with('\\'),
            "ambiguous publication recipe continuation"
        );
        if !pending.is_empty() {
            pending.push(' ');
        }
        pending.push_str(content);
        if !continuation {
            ensure!(!pending.contains("<<"), UNSUPPORTED);
            result.push(std::mem::take(&mut pending));
            ensure!(
                result.len() <= MAX_INSTRUCTIONS,
                "publication recipe exceeds the supported instruction bound"
            );
        }
    }
    ensure!(
        pending.is_empty(),
        "publication recipe has an unfinished continuation"
    );
    Ok(result)
}
fn directive(line: &str) -> Result<()> {
    if let Some((key, value)) = line.trim_start_matches('#').trim().split_once('=') {
        let key = key.trim().to_ascii_lowercase();
        ensure!(
            key != "syntax" && (key != "escape" || value.trim() == "\\"),
            UNSUPPORTED
        );
    }
    Ok(())
}
fn identifier(value: &str) -> bool {
    value
        .as_bytes()
        .first()
        .is_some_and(|c| c.is_ascii_alphabetic() || *c == b'_')
        && value
            .bytes()
            .all(|c| c.is_ascii_alphanumeric() || b"_.-".contains(&c))
}
impl Parser<'_> {
    fn instruction(&mut self, line: &str) -> Result<()> {
        let (command, body) = line
            .split_once(char::is_whitespace)
            .ok_or_else(|| anyhow!(UNSUPPORTED))?;
        let body = body.trim();
        ensure!(!body.is_empty(), UNSUPPORTED);
        match command.to_ascii_uppercase().as_str() {
            "ARG" => self.argument(body),
            "FROM" => self.from(body),
            "COPY" | "ADD" => self.copy(body, command.eq_ignore_ascii_case("COPY")),
            "RUN" => self.run(body),
            "WORKDIR" | "ENV" | "LABEL" | "EXPOSE" | "USER" | "VOLUME" | "CMD" | "ENTRYPOINT"
            | "SHELL" | "HEALTHCHECK" | "STOPSIGNAL" | "MAINTAINER" => {
                ensure!(!self.stages.is_empty(), UNSUPPORTED);
                Ok(())
            }
            _ => Err(anyhow!(UNSUPPORTED)),
        }
    }
    fn argument(&mut self, body: &str) -> Result<()> {
        ensure!(!body.contains(char::is_whitespace), UNSUPPORTED);
        let name = body.split_once('=').map_or(body, |(name, _)| name);
        ensure!(identifier(name), UNSUPPORTED);
        if self.stages.is_empty() {
            self.arguments.insert(name.into());
        }
        Ok(())
    }
    fn from(&mut self, body: &str) -> Result<()> {
        let fields: Vec<_> = body.split_whitespace().collect();
        ensure!(
            matches!(fields.len(), 1 | 3) && !fields[0].starts_with('-'),
            UNSUPPORTED
        );
        let name = if fields.len() == 3 {
            ensure!(
                fields[1].eq_ignore_ascii_case("AS") && identifier(fields[2]),
                UNSUPPORTED
            );
            let name = fields[2].to_ascii_lowercase();
            ensure!(
                !self.stages.iter().any(|s| s.name.as_deref() == Some(&name)),
                "publication recipe has duplicate build-stage aliases"
            );
            Some(name)
        } else {
            None
        };
        let mut stage = if let Some(stage) = self
            .stages
            .iter()
            .find(|stage| stage.name.as_deref() == Some(&fields[0].to_ascii_lowercase()))
        {
            stage.clone()
        } else {
            let image = self.image(fields[0])?;
            Stage {
                name: None,
                base: image.into(),
                uses_builder: image == self.builder,
            }
        };
        stage.name = name;
        self.stages.push(stage);
        Ok(())
    }
    fn image<'a>(&'a self, value: &'a str) -> Result<&'a str> {
        let argument = value
            .strip_prefix("${")
            .and_then(|v| v.strip_suffix('}'))
            .or_else(|| value.strip_prefix('$'));
        let image = if let Some(name) = argument {
            ensure!(self.arguments.contains(name), BASES);
            match name {
                "BUILDER_IMAGE" | "GO_IMAGE" => self.builder,
                "RUNTIME_IMAGE" => self.runtime,
                _ => return Err(anyhow!(BASES)),
            }
        } else {
            value
        };
        ensure!(
            valid_image(image) && (image == self.builder || image == self.runtime),
            BASES
        );
        Ok(image)
    }
    fn previous_stage(&self, source: &str) -> Option<&Stage> {
        if let Ok(index) = source.parse::<usize>() {
            return self.stages.get(index);
        }
        let source = source.to_ascii_lowercase();
        self.stages
            .iter()
            .find(|s| s.name.as_deref() == Some(&source))
    }
    fn stage_source(&mut self, source: &str, numeric: bool) -> Result<()> {
        // COPY/RUN sources cannot be the current stage (an ambiguous cycle).
        let current = self
            .stages
            .len()
            .checked_sub(1)
            .ok_or_else(|| anyhow!(UNSUPPORTED))?;
        let resolved = if numeric {
            self.previous_stage(source)
        } else {
            self.stages
                .iter()
                .find(|stage| stage.name.as_deref() == Some(&source.to_ascii_lowercase()))
        };
        let source = resolved
            .filter(|stage| !std::ptr::eq(*stage, &self.stages[current]))
            .ok_or_else(|| anyhow!(SOURCES))?;
        let uses_builder = source.uses_builder;
        self.stages[current].uses_builder |= uses_builder;
        Ok(())
    }
    fn copy(&mut self, body: &str, copy: bool) -> Result<()> {
        ensure!(!self.stages.is_empty(), UNSUPPORTED);
        let mut from = false;
        for flag in body
            .split_whitespace()
            .take_while(|field| field.starts_with("--"))
        {
            if let Some(source) = flag.strip_prefix("--from=") {
                ensure!(copy && !from, UNSUPPORTED);
                self.stage_source(source, true)?;
                from = true;
            } else {
                ensure!(
                    flag == "--link"
                        || flag == "--parents"
                        || [
                            "--chown=",
                            "--chmod=",
                            "--exclude=",
                            "--checksum=",
                            "--keep-git-dir="
                        ]
                        .iter()
                        .any(|prefix| flag.starts_with(prefix)),
                    UNSUPPORTED
                );
            }
        }
        Ok(())
    }
    fn run(&mut self, body: &str) -> Result<()> {
        ensure!(!self.stages.is_empty(), UNSUPPORTED);
        for flag in body
            .split_whitespace()
            .take_while(|field| field.starts_with("--"))
        {
            if let Some(mount) = flag.strip_prefix("--mount=") {
                ensure!(!mount.contains(['\\', '\"', '\'']), UNSUPPORTED);
                let mut keys = HashSet::new();
                for attribute in mount.split(',') {
                    let (key, value) = attribute.split_once('=').unwrap_or((attribute, ""));
                    ensure!(
                        [
                            "type",
                            "from",
                            "source",
                            "src",
                            "target",
                            "dst",
                            "destination",
                            "id",
                            "sharing",
                            "ro",
                            "rw",
                            "readonly",
                            "readwrite",
                            "required",
                            "size",
                            "uid",
                            "gid",
                            "mode",
                            "env"
                        ]
                        .contains(&key)
                            && keys.insert(key),
                        UNSUPPORTED
                    );
                    if key == "from" {
                        self.stage_source(value, false)?;
                    }
                    if key == "type" {
                        ensure!(
                            ["bind", "cache", "tmpfs", "secret", "ssh"].contains(&value),
                            UNSUPPORTED
                        );
                    }
                }
            } else {
                ensure!(
                    ["--network=default", "--network=none"].contains(&flag),
                    UNSUPPORTED
                );
            }
        }
        Ok(())
    }
}
