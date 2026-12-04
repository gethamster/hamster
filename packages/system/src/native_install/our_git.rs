//! Our Git on a native installation. The installation runs the Git service (WALGIT) as
//! its own process on loopback; Studio serves `/git/` on its origin and forwards each
//! request there, as on any other installation. This gives the Git service Studio's
//! principals (`source`, `delivery`, `read` and `member`, as Studio's own child would
//! have) and gives Studio the matching credentials and the loopback address that checks
//! them. It runs on every render, so a fresh install, a refresh and an update all get it.
use super::*;

/// Studio's principals on the Git service, each with the credential and the Studio
/// setting that carries it. The tokens live in `credentials.json` under `git_studio`.
const PRINCIPALS: [(&str, &str, bool, bool); 4] = [
    ("source", "STUDIO_OUR_GIT_MERGE_TOKEN", true, true),
    ("delivery", "STUDIO_OUR_GIT_DELIVERY_TOKEN", true, false),
    ("read", "STUDIO_OUR_GIT_READ_TOKEN", false, false),
    ("member", "STUDIO_OUR_GIT_MEMBER_TOKEN", true, false),
];

fn credential(key: &str) -> String {
    format!("{{credential:git_studio.{key}}}")
}

fn token_env(principal: &str) -> String {
    format!("WALGIT_TOKEN_STUDIO_{}", principal.to_uppercase())
}

/// Wire Studio to the installation's Git service. A catalog without the Git service or
/// Studio has no Our Git; one whose Git configuration has an unexpected form is left as it is.
pub(super) fn wire(catalog: &mut Catalog) -> Result<()> {
    let (Some(walgit), true) = (
        catalog.profile.services.get("walgit"),
        catalog.profile.services.contains_key("studio"),
    ) else {
        return Ok(());
    };
    let port = *walgit
        .ports
        .get("http")
        .context("native Git service HTTP port missing")?;
    let content = config_path(&walgit.arguments).and_then(|config| {
        catalog
            .files
            .iter()
            .position(|file| file.path == config)
            .and_then(|index| Some((index, with_principals(&catalog.files[index].content)?)))
    });
    let Some((index, content)) = content else {
        eprintln!(
            "Our Git is not set up: this release's Git service configuration has an \
             unexpected form. Studio runs without Our Git."
        );
        return Ok(());
    };
    catalog.files[index].content = content;
    let walgit = catalog
        .profile
        .services
        .get_mut("walgit")
        .context("native Git service missing")?;
    for (principal, ..) in PRINCIPALS {
        walgit
            .environment
            .insert(token_env(principal), credential(principal));
    }
    let studio = catalog
        .profile
        .services
        .get_mut("studio")
        .context("Studio service missing")?;
    let mut settings = vec![
        (
            WIRED.to_owned(),
            format!("http://127.0.0.1:{port}/_auth/me"),
        ),
        // Enrollment stores the delivery credential for threads.
        ("STUDIO_OUR_GIT_ENROLL_TOKEN".into(), credential("delivery")),
        (
            "STUDIO_GIT_SERVICE_PRINCIPALS_JSON".into(),
            r#"["source","delivery","read"]"#.into(),
        ),
        (
            "STUDIO_GIT_MERGE_SERVICE_PRINCIPALS_JSON".into(),
            r#"["source"]"#.into(),
        ),
    ];
    settings.extend(
        PRINCIPALS
            .iter()
            .map(|(principal, setting, ..)| ((*setting).to_owned(), credential(principal))),
    );
    // An operator's own Our Git settings win over the installation's.
    for (name, value) in settings {
        studio.environment.entry(name).or_insert(value);
    }
    Ok(())
}

/// The services an update must restart because it wires Our Git for the first time:
/// Studio and the Git service start together with the new settings, or neither changes.
pub(super) fn introduced(previous: &Catalog, next: &Catalog) -> &'static [&'static str] {
    let wired = |catalog: &Catalog| {
        catalog
            .profile
            .services
            .get("studio")
            .is_some_and(|studio| studio.environment.contains_key(WIRED))
    };
    if wired(next) && !wired(previous) {
        &["walgit", "studio"]
    } else {
        &[]
    }
}

/// The Studio setting whose presence says this installation's Studio has Our Git.
const WIRED: &str = "STUDIO_GIT_AUTH_URL";

/// The catalog path of the Git service's configuration: its `--config` argument, under
/// the state directory.
fn config_path(arguments: &[String]) -> Option<String> {
    arguments
        .iter()
        .position(|argument| argument == "--config")
        .and_then(|position| arguments.get(position + 1))?
        .strip_prefix("{state}/")
        .map(str::to_owned)
}

/// The configuration with Studio's principals added to its one-line `tokens` list, or
/// `None` without such a list. Principals already there are kept as they are.
fn with_principals(content: &str) -> Option<String> {
    let mut found = false;
    let lines: Vec<String> = content
        .lines()
        .map(|line| {
            let list = line
                .trim_start()
                .strip_prefix("tokens = [")
                .and_then(|rest| rest.trim_end().strip_suffix(']'));
            let Some(list) = list.filter(|_| !found) else {
                return line.to_owned();
            };
            found = true;
            let mut entries: Vec<String> = (!list.trim().is_empty())
                .then(|| list.trim().to_owned())
                .into_iter()
                .collect();
            for (principal, _, write, admin) in PRINCIPALS {
                if !list.contains(&format!("principal = \"{principal}\"")) {
                    entries.push(format!(
                        "{{ principal = \"{principal}\", token_env = \"{}\", write = {write}, admin = {admin} }}",
                        token_env(principal)
                    ));
                }
            }
            let indent = &line[..line.len() - line.trim_start().len()];
            format!("{indent}tokens = [{}]", entries.join(", "))
        })
        .collect();
    found.then(|| {
        let mut joined = lines.join("\n");
        if content.ends_with('\n') {
            joined.push('\n');
        }
        joined
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    const CONFIG: &str = "[server]\nlisten = \"127.0.0.1:{port:walgit/http}\"\n[server.auth]\nmode = \"token\"\ntokens = [{ principal = \"operator\", token_env = \"WALGIT_TOKEN_OPERATOR\", write = true, admin = true }]\n[store]\nbackend = \"s3\"\n";

    fn catalog() -> Result<Catalog> {
        let service = |artifact: &str, arguments: Value, environment: Value| {
            json!({"artifact":artifact,"role":"service","executable":"bin/x","arguments":arguments,
                "ports":{"http":17405},"stateDirectories":[],"environment":environment,"inheritEnvironment":[]})
        };
        Ok(serde_json::from_value(json!({
            "schemaVersion":1,
            "profile":{"schemaVersion":1,"name":"our-git-fixture","artifacts":{},"services":{
                "walgit":service("walgit",json!(["--config","{state}/config/native-walgit.toml"]),json!({})),
                "studio":service("studio",json!([]),json!({"STUDIO_GIT_SERVICE_PRINCIPALS_JSON":"[\"operator-chosen\"]"})),
            }},
            "order":["walgit","studio"],
            "files":[{"path":"config/native-walgit.toml","content":CONFIG}],
        }))?)
    }

    #[test]
    fn studio_and_the_git_service_share_studio_principals() -> Result<()> {
        let mut catalog = catalog()?;
        wire(&mut catalog)?;
        let config = &catalog.files[0].content;
        assert!(config.contains("principal = \"operator\""));
        for (principal, setting, ..) in PRINCIPALS {
            let env = token_env(principal);
            assert!(config.contains(&format!(
                "principal = \"{principal}\", token_env = \"{env}\""
            )));
            assert_eq!(
                catalog.profile.services["walgit"].environment[&env],
                credential(principal)
            );
            assert_eq!(
                catalog.profile.services["studio"].environment[setting],
                credential(principal)
            );
        }
        assert!(config.contains(
            "{ principal = \"read\", token_env = \"WALGIT_TOKEN_STUDIO_READ\", write = false, admin = false }"
        ));
        assert!(config.ends_with("backend = \"s3\"\n"));
        let studio = &catalog.profile.services["studio"].environment;
        assert_eq!(
            studio["STUDIO_GIT_AUTH_URL"],
            "http://127.0.0.1:17405/_auth/me"
        );
        assert_eq!(
            studio["STUDIO_OUR_GIT_ENROLL_TOKEN"],
            credential("delivery")
        );
        assert_eq!(
            studio["STUDIO_GIT_SERVICE_PRINCIPALS_JSON"],
            "[\"operator-chosen\"]"
        );
        Ok(())
    }

    /// A published Linux catalog: its Git service configuration takes Studio's principals.
    #[test]
    fn a_published_linux_catalog_gets_our_git() -> Result<()> {
        let mut catalog: Catalog = serde_json::from_str(include_str!(
            "../host_update/plan/fixtures/2026-12-03-catalog.json"
        ))?;
        wire(&mut catalog)?;
        let config = catalog
            .files
            .iter()
            .find(|file| file.path == "config/native-walgit.toml")
            .context("Git service configuration")?;
        let list = config
            .content
            .lines()
            .find(|line| line.starts_with("tokens = ["))
            .context("token list")?;
        assert!(list.contains("principal = \"worker:notes\""));
        assert!(
            list.contains("principal = \"member\", token_env = \"WALGIT_TOKEN_STUDIO_MEMBER\"")
        );
        let studio = &catalog.profile.services["studio"].environment;
        assert_eq!(
            studio["STUDIO_GIT_AUTH_URL"],
            "http://127.0.0.1:17405/_auth/me"
        );
        Ok(())
    }

    #[test]
    fn only_the_first_wiring_restarts_studio_and_the_git_service() -> Result<()> {
        let before = catalog()?;
        let mut after = catalog()?;
        wire(&mut after)?;
        assert_eq!(introduced(&before, &after), ["walgit", "studio"]);
        assert!(introduced(&after, &after).is_empty());
        assert!(introduced(&before, &before).is_empty());
        Ok(())
    }

    #[test]
    fn wiring_twice_adds_each_principal_once() -> Result<()> {
        let mut catalog = catalog()?;
        wire(&mut catalog)?;
        let once = catalog.files[0].content.clone();
        wire(&mut catalog)?;
        assert_eq!(catalog.files[0].content, once);
        assert_eq!(once.matches("principal = \"member\"").count(), 1);
        Ok(())
    }

    #[test]
    fn a_configuration_without_a_token_list_leaves_studio_without_our_git() -> Result<()> {
        let mut catalog = catalog()?;
        catalog.files[0].content = "[server]\n".into();
        wire(&mut catalog)?;
        assert_eq!(catalog.files[0].content, "[server]\n");
        assert!(
            !catalog.profile.services["studio"]
                .environment
                .contains_key("STUDIO_GIT_AUTH_URL")
        );
        Ok(())
    }

    #[test]
    fn a_catalog_without_the_git_service_is_unchanged() -> Result<()> {
        let mut catalog = catalog()?;
        catalog.profile.services.remove("walgit");
        wire(&mut catalog)?;
        assert!(
            !catalog.profile.services["studio"]
                .environment
                .contains_key("STUDIO_GIT_AUTH_URL")
        );
        Ok(())
    }
}
