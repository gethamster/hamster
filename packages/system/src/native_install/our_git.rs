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
/// Studio has no Our Git; one whose Git configuration has no token list is left as it is.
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
    let config = config_path(&walgit.arguments)?;
    let Some(file) = catalog.files.iter_mut().find(|file| file.path == config) else {
        bail!("native Git service configuration {config} missing from the catalog");
    };
    let Some(content) = with_principals(&file.content) else {
        eprintln!(
            "Our Git is not set up: the Git service configuration has no token list. \
             Studio runs without Our Git."
        );
        return Ok(());
    };
    file.content = content;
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
            "STUDIO_GIT_AUTH_URL".to_owned(),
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

/// The catalog path of the Git service's configuration: its `--config` argument, under
/// the state directory.
fn config_path(arguments: &[String]) -> Result<String> {
    let value = arguments
        .iter()
        .position(|argument| argument == "--config")
        .and_then(|position| arguments.get(position + 1))
        .context("native Git service has no --config argument")?;
    value
        .strip_prefix("{state}/")
        .map(str::to_owned)
        .context("native Git service configuration is outside the state directory")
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
        assert_eq!(studio["STUDIO_OUR_GIT_ENROLL_TOKEN"], credential("delivery"));
        assert_eq!(
            studio["STUDIO_GIT_SERVICE_PRINCIPALS_JSON"],
            "[\"operator-chosen\"]"
        );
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
