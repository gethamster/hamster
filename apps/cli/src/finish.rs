//! What a person sees when `system install` finishes: where Studio is, and
//! Studio opened in their browser on the account-creation page.
use serde_json::Value;
use std::{
    fmt::Write as _,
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
    let setup_code_path = if !opened && code.is_some() {
        state.and_then(setup_code_file)
    } else {
        None
    };
    let ssh_forward_port = (!opened).then(|| remote_port(studio)).flatten();
    eprint!(
        "{}",
        format_installed_summary(
            studio,
            opened,
            copied,
            setup_code_path.as_deref(),
            ssh_forward_port,
        )
    );
}

/// Format the closing summary shown after `system install` succeeds.
/// Takes only the setup code file path (never the secret token value) so the
/// token can never be printed.
fn format_installed_summary(
    studio: &str,
    opened: bool,
    copied: bool,
    setup_code_path: Option<&Path>,
    ssh_forward_port: Option<u16>,
) -> String {
    let base = studio.trim_end_matches('/');
    let mut out = String::new();
    let _ = writeln!(out, "\nSystem is installed and running.");
    let _ = writeln!(out, "Studio: {studio}");
    if opened {
        let _ = writeln!(
            out,
            "Opening Studio in your browser. Create your account to get started."
        );
        if copied {
            let _ = writeln!(
                out,
                "Your one-time setup code is on the clipboard; paste it if Studio asks for it."
            );
        }
    } else {
        let _ = writeln!(
            out,
            "Open that address in your browser and create your account."
        );
        if let Some(path) = setup_code_path {
            let _ = writeln!(
                out,
                "If Hamster asks for a setup code, it is in {} (or open {base}/#setup=<code> with that code).",
                path.display()
            );
        }
        if let Some(port) = ssh_forward_port {
            let _ = writeln!(
                out,
                "On a server without a browser, forward Studio's port from your computer first: ssh -L {port}:127.0.0.1:{port} <you>@<this server>"
            );
        }
    }
    for line in MODEL_STEP {
        let _ = writeln!(out, "{line}");
    }
    let _ = writeln!(out);
    let _ = writeln!(out, "Next steps:");
    let _ = writeln!(
        out,
        "  Coding agent / MCP: Connect your coding agent at {base}/mcp, then ask it to install the Hamster agent kit (keep account creation, model credentials, and MCP sign-in in your browser)."
    );
    let _ = writeln!(
        out,
        "  Manage: `system status`, `system stop`, `system start`, `system update`."
    );
    let _ = writeln!(out, "  Team / custom domain: {TEAM_DOMAIN_DOC_URL}");
    out
}

const TEAM_DOMAIN_DOC_URL: &str = "https://github.com/gethamster/hamster/blob/main/docs/install.md#self-hosting-on-your-own-domain";

/// How Chief gets a model, said the same way Studio's first-run step says it.
const MODEL_STEP: [&str; 3] = [
    "After you sign in, Studio asks for Chief's model: an OpenRouter key, an Anthropic or OpenAI key,",
    "a Claude or ChatGPT subscription, or a local model through an OpenAI-compatible endpoint.",
    "To add a model later, open Settings → Inference under Instance, connect one on Connections, then choose Chief's model on Models.",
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

    #[test]
    fn macos_tty_summary_includes_next_steps_and_preserves_eval_lines() {
        let dir = tempfile::tempdir().unwrap();
        let token_file = dir.path().join(SETUP_CODE_FILES[0]);
        std::fs::create_dir_all(token_file.parent().unwrap()).unwrap();
        let secret = "secret-setup-token-do-not-print";
        std::fs::write(&token_file, format!("{secret}\n")).unwrap();
        assert_eq!(setup_code(dir.path()).as_deref(), Some(secret));

        let output = format_installed_summary("http://127.0.0.1:17410", true, true, None, None);

        assert!(output.contains("System is installed and running.\n"));
        assert!(output.contains("Studio: http://127.0.0.1:17410\n"));
        assert!(output.contains("Opening Studio in your browser."));
        assert!(output.contains("Your one-time setup code is on the clipboard"));
        assert!(output.contains("Studio asks for Chief's model"));
        assert!(!output.contains("#setup=<code>"));
        assert!(!output.contains("ssh -L"));
        assert!(output.contains(
            "Coding agent / MCP: Connect your coding agent at http://127.0.0.1:17410/mcp, then ask it to install the Hamster agent kit (keep account creation, model credentials, and MCP sign-in in your browser)."
        ));
        assert!(
            output.contains(
                "Manage: `system status`, `system stop`, `system start`, `system update`."
            )
        );
        assert!(output.contains(
            "Team / custom domain: https://github.com/gethamster/hamster/blob/main/docs/install.md#self-hosting-on-your-own-domain"
        ));
        assert!(!output.contains(secret));
        assert!(!output.to_lowercase().contains("supabuild"));
    }

    #[test]
    fn non_tty_or_linux_summary_hints_setup_url_and_never_prints_secret() {
        let dir = tempfile::tempdir().unwrap();
        let token_file = dir.path().join(SETUP_CODE_FILES[0]);
        std::fs::create_dir_all(token_file.parent().unwrap()).unwrap();
        let secret = "secret-setup-token-never-shown";
        std::fs::write(&token_file, format!("{secret}\n")).unwrap();
        let code = setup_code(dir.path());
        assert_eq!(code.as_deref(), Some(secret));
        let path = code.as_ref().and_then(|_| setup_code_file(dir.path()));

        let output = format_installed_summary(
            "http://127.0.0.1:17410/",
            false,
            false,
            path.as_deref(),
            Some(17410),
        );

        assert!(output.contains("System is installed and running.\n"));
        assert!(output.contains("Studio: http://127.0.0.1:17410/\n"));
        assert!(output.contains("Open that address in your browser and create your account."));
        assert!(output.contains(&format!(
            "If Hamster asks for a setup code, it is in {} (or open http://127.0.0.1:17410/#setup=<code> with that code).",
            token_file.display()
        )));
        assert!(output.contains("ssh -L 17410:127.0.0.1:17410 <you>@<this server>"));
        assert!(output.contains("Studio asks for Chief's model"));
        assert!(output.contains("Connect your coding agent at http://127.0.0.1:17410/mcp"));
        assert!(
            output.contains(
                "Manage: `system status`, `system stop`, `system start`, `system update`."
            )
        );
        assert!(output.contains(TEAM_DOMAIN_DOC_URL));
        assert!(!output.contains(secret));
        assert!(!output.to_lowercase().contains("supabuild"));
    }
}
