//! What a person sees when `system install` finishes: where Studio is, and
//! Studio opened in their browser on the account-creation page.
use serde_json::Value;
use std::{
    io::IsTerminal,
    path::Path,
    process::{Command, Stdio},
};

const SETUP_CODE_FILE: &str = "config/studio-local-setup-token";

/// The one-time code the installer wrote, if it is well formed.
fn setup_code(state: &Path) -> Option<String> {
    let code = std::fs::read_to_string(state.join(SETUP_CODE_FILE)).ok()?;
    let code = code.trim();
    (!code.is_empty()
        && code.len() <= 512
        && code
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"._~-".contains(&b)))
    .then(|| code.to_owned())
}

/// The code travels in the URL fragment so it never reaches a server log.
fn landing_url(studio: &str, code: Option<&str>) -> String {
    match code {
        Some(code) => format!("{}/#setup={code}", studio.trim_end_matches('/')),
        None => studio.to_owned(),
    }
}

fn may_open(macos: bool, tty: bool, no_open: bool) -> bool {
    macos && tty && !no_open
}

/// Print the closing summary on stderr (stdout keeps the machine-readable report).
pub fn installed(report: &Value) {
    let Some(studio) = report.get("studioUrl").and_then(Value::as_str) else {
        return;
    };
    let state = report.get("state").and_then(Value::as_str).map(Path::new);
    let code = state.and_then(setup_code);
    eprintln!("\nSystem is installed and running.");
    eprintln!("Studio: {studio}");
    let opened = may_open(
        cfg!(target_os = "macos"),
        std::io::stdout().is_terminal(),
        std::env::var_os("SYSTEM_NO_OPEN").is_some_and(|value| !value.is_empty() && value != "0"),
    ) && Command::new("open")
        .arg(landing_url(studio, code.as_deref()))
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .is_ok_and(|status| status.success());
    if opened {
        eprintln!("Opening Studio in your browser. Create your account to get started.");
    } else {
        eprintln!("Open that address in your browser and create your account.");
        if let Some(state) = state
            && code.is_some()
        {
            eprintln!(
                "If Studio asks for a setup code, it is in {}",
                state.join(SETUP_CODE_FILE).display()
            );
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn code_goes_in_the_fragment_never_the_query() {
        assert_eq!(
            landing_url("http://127.0.0.1:18410/", Some("abc_1-2")),
            "http://127.0.0.1:18410/#setup=abc_1-2"
        );
        assert_eq!(landing_url("http://x:1", None), "http://x:1");
    }

    #[test]
    fn only_well_formed_private_codes_are_used() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(dir.path().join("config")).unwrap();
        let file = dir.path().join(SETUP_CODE_FILE);
        std::fs::write(&file, "good-code_1\n").unwrap();
        assert_eq!(setup_code(dir.path()).as_deref(), Some("good-code_1"));
        std::fs::write(&file, "bad code&x=1").unwrap();
        assert_eq!(setup_code(dir.path()), None);
    }

    #[test]
    fn opens_only_on_a_mac_terminal_without_opt_out() {
        assert!(may_open(true, true, false));
        assert!(!may_open(true, true, true));
        assert!(!may_open(true, false, false));
        assert!(!may_open(false, true, false));
    }
}
