//! Which repository files are dependency manifests, lockfiles and version pins, and
//! which files of a repository tree a recipe is responsible for.
use serde::Serialize;
use std::path::Path;

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Ecosystem {
    Rust,
    Node,
    Python,
    Go,
    Jvm,
    Dotnet,
    Ruby,
}

impl Ecosystem {
    pub fn label(self) -> &'static str {
        match self {
            Self::Rust => "Rust",
            Self::Node => "Node",
            Self::Python => "Python",
            Self::Go => "Go",
            Self::Jvm => "JVM (Gradle/Maven)",
            Self::Dotnet => ".NET",
            Self::Ruby => "Ruby",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Kind {
    /// Declares dependencies (`Cargo.toml`, `package.json`, `go.mod`, ...).
    Manifest,
    /// Pins resolved dependency versions (`Cargo.lock`, `uv.lock`, `go.sum`, ...).
    Lockfile,
    /// Pins a toolchain version (`rust-toolchain.toml`, `.nvmrc`, `global.json`, ...).
    Pin,
}

/// The ecosystem and role of a repository path, from its file name (and, for the
/// Gradle wrapper and version catalog, its directory).
pub fn classify(path: &str) -> Option<(Ecosystem, Kind)> {
    use Ecosystem::*;
    use Kind::*;
    let name = path.rsplit('/').next().unwrap_or(path);
    let found = match name {
        "Cargo.toml" => (Rust, Manifest),
        "Cargo.lock" => (Rust, Lockfile),
        "rust-toolchain.toml" | "rust-toolchain" => (Rust, Pin),
        "package.json" | "pnpm-workspace.yaml" => (Node, Manifest),
        "package-lock.json"
        | "npm-shrinkwrap.json"
        | "pnpm-lock.yaml"
        | "yarn.lock"
        | "bun.lock" => (Node, Lockfile),
        ".nvmrc" | ".node-version" => (Node, Pin),
        "pyproject.toml" | "Pipfile" => (Python, Manifest),
        "uv.lock" | "poetry.lock" | "Pipfile.lock" | "pdm.lock" => (Python, Lockfile),
        ".python-version" => (Python, Pin),
        "go.mod" | "go.work" => (Go, Manifest),
        "go.sum" | "go.work.sum" => (Go, Lockfile),
        "build.gradle"
        | "build.gradle.kts"
        | "settings.gradle"
        | "settings.gradle.kts"
        | "pom.xml" => (Jvm, Manifest),
        "gradle.lockfile" => (Jvm, Lockfile),
        "gradle-wrapper.properties"
            if path.ends_with("gradle/wrapper/gradle-wrapper.properties") =>
        {
            (Jvm, Pin)
        }
        "libs.versions.toml" if path.ends_with("gradle/libs.versions.toml") => (Jvm, Manifest),
        "packages.lock.json" => (Dotnet, Lockfile),
        "Directory.Packages.props" | "Directory.Build.props" => (Dotnet, Manifest),
        "global.json" => (Dotnet, Pin),
        "Gemfile" => (Ruby, Manifest),
        "Gemfile.lock" => (Ruby, Lockfile),
        ".ruby-version" => (Ruby, Pin),
        _ if name.starts_with("requirements") && name.ends_with(".txt") => (Python, Lockfile),
        _ if name.ends_with(".csproj") || name.ends_with(".fsproj") => (Dotnet, Manifest),
        _ => return None,
    };
    Some(found)
}

/// Directories that hold build output, installed dependencies, separate example or
/// fixture projects, or tool state rather than this repository's own projects.
/// Hidden directories (`.git`, `.github`, `.venv`, ...) are skipped too.
const SKIPPED_DIRS: &[&str] = &[
    "node_modules",
    "target",
    "vendor",
    "venv",
    "__pycache__",
    "dist",
    "build",
    "bin",
    "obj",
    "examples",
    "testdata",
    "fixtures",
];

/// Whether a repository directory (relative path) is outside the recipe's concern.
pub fn skipped_dir(path: &str) -> bool {
    path.split('/')
        .any(|part| part.starts_with('.') || SKIPPED_DIRS.contains(&part))
}

/// The dependency files of a repository tree at `root` (paths relative to it, with
/// `/` separators), skipping [`skipped_dir`] directories and nested projects that
/// have their own `.system/sandbox.Containerfile`. In a git work tree the candidates
/// are the files git tracks or would track (ignored files are left out, as they
/// are from the build context); elsewhere the directory is walked without
/// following symbolic links.
pub fn project_files(root: &Path) -> std::io::Result<Vec<String>> {
    let listed = match git_files(root) {
        Some(files) => files,
        None => walk(root)?,
    };
    let nested: Vec<&str> = listed
        .iter()
        .filter_map(|path| path.strip_suffix(crate::RECIPE_PATH))
        .filter(|prefix| !prefix.is_empty())
        .collect();
    let mut files: Vec<String> = listed
        .iter()
        .filter(|path| {
            let dir = path.rsplit_once('/').map_or("", |(dir, _)| dir);
            (path.as_str() == crate::RECIPE_PATH || (classify(path).is_some() && !skipped_dir(dir)))
                && !nested.iter().any(|prefix| path.starts_with(prefix))
        })
        .cloned()
        .collect();
    files.sort_unstable();
    files.dedup();
    Ok(files)
}

fn git_files(root: &Path) -> Option<Vec<String>> {
    let output = std::process::Command::new("git")
        .arg("-C")
        .arg(root)
        .args([
            "ls-files",
            "-z",
            "--cached",
            "--others",
            "--exclude-standard",
            "--",
            ".",
        ])
        .stderr(std::process::Stdio::null())
        .output()
        .ok()?;
    if !output.status.success() {
        return None;
    }
    let text = String::from_utf8(output.stdout).ok()?;
    Some(
        text.split('\0')
            .filter(|path| !path.is_empty() && root.join(path).is_file())
            .map(str::to_owned)
            .collect(),
    )
}

fn walk(root: &Path) -> std::io::Result<Vec<String>> {
    let mut files = Vec::new();
    let mut pending = vec![String::new()];
    while let Some(relative) = pending.pop() {
        for entry in std::fs::read_dir(root.join(&relative))? {
            let entry = entry?;
            let Ok(name) = entry.file_name().into_string() else {
                continue;
            };
            let path = if relative.is_empty() {
                name.clone()
            } else {
                format!("{relative}/{name}")
            };
            let kind = entry.file_type()?;
            if kind.is_dir() && (!skipped_dir(&name) || path == ".system" || name == ".system") {
                pending.push(path);
            } else if kind.is_file() {
                files.push(path);
            }
        }
    }
    Ok(files)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn classifies_each_ecosystem() {
        for (path, ecosystem, kind) in [
            ("Cargo.lock", Ecosystem::Rust, Kind::Lockfile),
            ("web/package.json", Ecosystem::Node, Kind::Manifest),
            ("pnpm-lock.yaml", Ecosystem::Node, Kind::Lockfile),
            ("requirements-dev.txt", Ecosystem::Python, Kind::Lockfile),
            ("svc/go.sum", Ecosystem::Go, Kind::Lockfile),
            ("app/build.gradle.kts", Ecosystem::Jvm, Kind::Manifest),
            (
                "gradle/wrapper/gradle-wrapper.properties",
                Ecosystem::Jvm,
                Kind::Pin,
            ),
            ("src/Api/Api.csproj", Ecosystem::Dotnet, Kind::Manifest),
            ("global.json", Ecosystem::Dotnet, Kind::Pin),
            ("Gemfile.lock", Ecosystem::Ruby, Kind::Lockfile),
        ] {
            assert_eq!(classify(path), Some((ecosystem, kind)), "{path}");
        }
        for path in [
            "src/main.rs",
            "README.md",
            "requirements.md",
            "other.properties",
        ] {
            assert_eq!(classify(path), None, "{path}");
        }
    }

    #[test]
    fn walks_only_the_repository_own_projects() {
        let root = crate::Scratch::new();
        for file in [
            "Cargo.toml",
            "Cargo.lock",
            "src/main.rs",
            "web/package.json",
            "web/node_modules/x/package.json",
            "target/debug/Cargo.toml",
            ".github/package.json",
            "examples/demo/go.mod",
            "nested/.system/sandbox.Containerfile",
            "nested/go.mod",
            ".system/sandbox.Containerfile",
        ] {
            let path = root.path().join(file);
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(path, "").unwrap();
        }
        assert_eq!(
            project_files(root.path()).unwrap(),
            [
                ".system/sandbox.Containerfile",
                "Cargo.lock",
                "Cargo.toml",
                "web/package.json"
            ]
        );
    }
}
