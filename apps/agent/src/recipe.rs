//! `system-agent recipe`: check a repository's sandbox recipe, or print the guide
//! to writing one. Runs inside thread sandboxes (the binary is on the default
//! PATH), so Delivery and its coding sessions use the same check Studio applies to
//! an uploaded recipe. Pure: no Docker, no network.
use std::path::{Path, PathBuf};
use system_sandbox_recipe::{DirTree, MAX_RECIPE_BYTES, RECIPE_PATH, check, human};

/// How to write a recipe: the contract, ecosystems, caches and the offline proof.
pub const GUIDE: &str = include_str!("../delivery/recipe-guide.md");

const USAGE: &str = "\
usage: system-agent recipe check [REPOSITORY] [--recipe FILE]
       system-agent recipe guide

check   Check REPOSITORY's .system/sandbox.Containerfile (or FILE against REPOSITORY,
        default the current directory). Findings go to stderr, one per line; a JSON
        report goes to stdout. Exit 0 when there are no errors (warnings allowed),
        1 when the recipe is refused, 2 on a usage or read error.
guide   Print the recipe guide.
";

#[derive(Debug, PartialEq, Eq)]
enum Command {
    Check {
        repository: PathBuf,
        recipe: Option<PathBuf>,
    },
    Guide,
}

fn parse(arguments: &[String]) -> Result<Command, String> {
    match arguments.first().map(String::as_str) {
        Some("guide") if arguments.len() == 1 => Ok(Command::Guide),
        Some("check") => {
            let mut repository = None;
            let mut recipe = None;
            let mut rest = arguments[1..].iter();
            while let Some(argument) = rest.next() {
                match argument.as_str() {
                    "--recipe" => {
                        let file = rest.next().ok_or("--recipe needs a file")?;
                        recipe = Some(PathBuf::from(file));
                    }
                    flag if flag.starts_with('-') => return Err(format!("unknown option {flag}")),
                    path if repository.is_none() => repository = Some(PathBuf::from(path)),
                    _ => return Err("only one repository may be checked".into()),
                }
            }
            Ok(Command::Check {
                repository: repository.unwrap_or_else(|| PathBuf::from(".")),
                recipe,
            })
        }
        _ => Err("expected `check` or `guide`".into()),
    }
}

fn read_recipe(path: &Path) -> Result<Vec<u8>, String> {
    use std::io::Read;
    let file = std::fs::File::open(path).map_err(|e| format!("{}: {e}", path.display()))?;
    let mut bytes = Vec::new();
    file.take(MAX_RECIPE_BYTES as u64 + 1)
        .read_to_end(&mut bytes)
        .map_err(|e| format!("{}: {e}", path.display()))?;
    Ok(bytes)
}

fn run_check(repository: &Path, recipe: Option<&Path>) -> Result<i32, String> {
    let recipe = recipe.map_or_else(|| repository.join(RECIPE_PATH), Path::to_owned);
    let bytes = read_recipe(&recipe)?;
    let tree = DirTree::open(repository).map_err(|e| format!("{}: {e}", repository.display()))?;
    let report = check(&bytes, Some(&tree));
    eprint!("{}", human(&report));
    println!(
        "{}",
        serde_json::to_string(&report).map_err(|e| e.to_string())?
    );
    Ok(if report.ok { 0 } else { 1 })
}

/// Entry point for `system-agent recipe …`; returns the exit code.
pub fn main(arguments: &[String]) -> i32 {
    let result = parse(arguments).and_then(|command| match command {
        Command::Guide => {
            print!("{GUIDE}");
            Ok(0)
        }
        Command::Check { repository, recipe } => run_check(&repository, recipe.as_deref()),
    });
    result.unwrap_or_else(|error| {
        eprintln!("system-agent recipe: {error}\n\n{USAGE}");
        2
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn args(text: &str) -> Vec<String> {
        text.split_whitespace().map(str::to_owned).collect()
    }

    #[test]
    fn parses_check_and_guide() {
        assert_eq!(parse(&args("guide")), Ok(Command::Guide));
        assert_eq!(
            parse(&args("check")),
            Ok(Command::Check {
                repository: ".".into(),
                recipe: None
            })
        );
        assert_eq!(
            parse(&args("check /sandbox/repos/web --recipe /tmp/r")),
            Ok(Command::Check {
                repository: "/sandbox/repos/web".into(),
                recipe: Some("/tmp/r".into())
            })
        );
        for bad in [
            "",
            "guide x",
            "check a b",
            "check --recipe",
            "check --json",
            "build",
        ] {
            assert!(parse(&args(bad)).is_err(), "{bad}");
        }
    }

    #[test]
    fn checks_a_repository_and_reports_refusals() {
        let repository = tempfile::tempdir().unwrap();
        let write = |path: &str, text: &str| {
            let path = repository.path().join(path);
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(path, text).unwrap();
        };
        write("go.mod", "module x\n");
        write("go.sum", "");
        write(
            RECIPE_PATH,
            "ARG BASE\nFROM ${BASE}\nCOPY go.mod go.sum /tmp/deps/\nWORKDIR /sandbox\n",
        );
        assert_eq!(run_check(repository.path(), None), Ok(0));
        write(
            "production.Dockerfile",
            "FROM golang:1.22\nCOPY . .\nCMD [\"/app\"]\n",
        );
        let production = repository.path().join("production.Dockerfile");
        assert_eq!(run_check(repository.path(), Some(&production)), Ok(1));
        assert!(run_check(&repository.path().join("absent"), None).is_err());
    }

    #[test]
    fn the_guide_states_the_contract() {
        for needle in [
            "ARG BASE",
            "FROM ${BASE}",
            "/etc/system/sandbox.env",
            "/etc/system/sandbox.verify",
            "1000:1000",
            "system-agent recipe check",
            "/sandbox/repos/",
        ] {
            assert!(GUIDE.contains(needle), "{needle}");
        }
    }
}
