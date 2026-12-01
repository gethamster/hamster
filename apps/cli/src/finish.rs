//! What a person sees when `system install` finishes: where Studio is, and
//! Studio opened in their browser on the account-creation page.
use serde_json::Value;
use std::{
    io::IsTerminal,
    path::Path,
    process::{Command, Stdio},
};

/// Native installs keep the identity service's code; container installs the local one.
const SETUP_CODE_FILES: [&str; 2] = [
    "config/studio-identity/setup-token",
    "config/studio-local-setup-token",
];

fn setup_code_file(state: &Path) -> Option<std::path::PathBuf> {
    SETUP_CODE_FILES
        .iter()
        .map(|name| state.join(name))
        .find(|path| path.is_file())
}

/// The one-time code the installer wrote, if it is well formed.
fn setup_code(state: &Path) -> Option<String> {
    let code = std::fs::read_to_string(setup_code_file(state)?).ok()?;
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
    // Studio releases before `#setup=` support ask for the code, so it is also
    // on the clipboard, ready to paste. It is never printed.
    let copied = opened && code.as_deref().is_some_and(copy_to_clipboard);
    if opened {
        eprintln!("Opening Studio in your browser. Create your account to get started.");
        if copied {
            eprintln!(
                "Your one-time setup code is on the clipboard; paste it if Studio asks for it."
            );
        }
    } else {
        eprintln!("Open that address in your browser and create your account.");
        if let Some(state) = state
            && code.is_some()
        {
            eprintln!(
                "If Studio asks for a setup code, it is in {}",
                setup_code_file(state).unwrap_or_default().display()
            );
        }
        if let Some(port) = remote_port(studio) {
            eprintln!(
                "On a server without a browser, forward Studio's port from your computer first: ssh -L {port}:127.0.0.1:{port} <you>@<this server>"
            );
        }
    }
    for line in MODEL_STEP {
        eprintln!("{line}");
    }
}

/// How Chief gets a model, said the same way Studio's first-run step says it.
const MODEL_STEP: [&str; 3] = [
    "After you sign in, Studio asks for Chief's model: an OpenRouter key, an Anthropic or OpenAI key,",
    "a Claude or ChatGPT subscription, or a local model through an OpenAI-compatible endpoint.",
    "To add a model later, open Settings → Providers and connect one, then choose Chief's model in Settings → Models.",
];

/// Studio's loopback port when this is a Linux machine without a desktop session.
fn remote_port(studio: &str) -> Option<u16> {
    let headless = cfg!(target_os = "linux")
        && std::env::var_os("DISPLAY").is_none()
        && std::env::var_os("WAYLAND_DISPLAY").is_none();
    headless.then(|| loopback_port(studio)).flatten()
}

fn loopback_port(studio: &str) -> Option<u16> {
    let url = url::Url::parse(studio).ok()?;
    matches!(url.host_str(), Some("127.0.0.1" | "localhost"))
        .then(|| url.port())
        .flatten()
}

fn copy_to_clipboard(code: &str) -> bool {
    use std::io::Write;
    let Ok(mut child) = Command::new("/usr/bin/pbcopy")
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
    else {
        return false;
    };
    let written = child
        .stdin
        .take()
        .is_some_and(|mut input| input.write_all(code.as_bytes()).is_ok());
    child.wait().is_ok_and(|status| status.success()) && written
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
        let file = dir.path().join(SETUP_CODE_FILES[1]);
        std::fs::write(&file, "good-code_1\n").unwrap();
        assert_eq!(setup_code(dir.path()).as_deref(), Some("good-code_1"));
        std::fs::write(&file, "bad code&x=1").unwrap();
        assert_eq!(setup_code(dir.path()), None);
    }

    #[test]
    fn names_the_loopback_port_to_forward() {
        assert_eq!(loopback_port("http://127.0.0.1:17410"), Some(17410));
        assert_eq!(loopback_port("http://localhost:17410/"), Some(17410));
        assert_eq!(loopback_port("https://studio.example.com"), None);
    }

    #[test]
    fn opens_only_on_a_mac_terminal_without_opt_out() {
        assert!(may_open(true, true, false));
        assert!(!may_open(true, true, true));
        assert!(!may_open(true, false, false));
        assert!(!may_open(false, true, false));
    }
}
