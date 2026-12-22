//! Where an application runs, read from its repository files, so the Slack setup reply can
//! give one step on that host's own page instead of generic instructions.
use std::collections::BTreeMap;

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum Host {
    Vercel,
    Fly { app: Option<String> },
    Render,
    Ecs,
    Kubernetes,
    GitHubActions,
}

impl Host {
    pub(crate) fn name(&self) -> &'static str {
        match self {
            Self::Vercel => "Vercel",
            Self::Fly { .. } => "Fly.io",
            Self::Render => "Render",
            Self::Ecs => "Amazon ECS",
            Self::Kubernetes => "Kubernetes",
            Self::GitHubActions => "GitHub Actions",
        }
    }

    /// The host page where the key goes, and its link label. `repo` is `owner/name`; `github`
    /// says whether it lives on GitHub (an Our Git repository has no GitHub settings page).
    pub(crate) fn page(&self, repo: &str, github: bool) -> Option<(String, String)> {
        let name = repo.rsplit('/').next().unwrap_or(repo);
        Some(match self {
            Self::Vercel => (
                format!("Vercel → {name} → Environment Variables"),
                format!(
                    "https://vercel.com/d?to=%2F%5Bteam%5D%2F{}%2Fsettings%2Fenvironment-variables",
                    url_part(name)
                ),
            ),
            Self::Fly { app } => match app {
                Some(app) => (
                    format!("Fly.io → {app} → Secrets"),
                    format!("https://fly.io/apps/{}/secrets", url_part(app)),
                ),
                None => ("Fly.io → Secrets".into(), "https://fly.io/dashboard".into()),
            },
            Self::Render => (
                "Render → your service → Environment".into(),
                "https://dashboard.render.com/".into(),
            ),
            Self::Ecs => (
                "Amazon ECS → Task definitions".into(),
                "https://console.aws.amazon.com/ecs/v2/task-definitions".into(),
            ),
            Self::Kubernetes => (
                "the Kubernetes Secret your Deployment reads".into(),
                "https://kubernetes.io/docs/concepts/configuration/secret/".into(),
            ),
            Self::GitHubActions if github => (
                format!("GitHub → {name} → Actions secrets"),
                format!("https://github.com/{repo}/settings/secrets/actions"),
            ),
            Self::GitHubActions => return None,
        })
    }
}

fn url_part(text: &str) -> String {
    url::form_urlencoded::byte_serialize(text.as_bytes()).collect()
}

/// The first host the files show, in order of how specific the evidence is.
pub(crate) fn detect(files: &BTreeMap<String, Vec<u8>>) -> Option<Host> {
    let has = |name: &str| files.keys().any(|path| path == name);
    let text = |path: &String| String::from_utf8_lossy(&files[path]).into_owned();
    if has("vercel.json") || has(".vercel/project.json") {
        return Some(Host::Vercel);
    }
    if has("fly.toml") {
        let app = text(&"fly.toml".to_owned())
            .lines()
            .find_map(|line| {
                let (key, value) = line.split_once('=')?;
                (key.trim() == "app").then(|| value.trim().trim_matches(['"', '\'']).to_owned())
            })
            .filter(|app| {
                !app.is_empty() && app.chars().all(|c| c.is_ascii_alphanumeric() || c == '-')
            });
        return Some(Host::Fly { app });
    }
    if has("render.yaml") || has("render.yml") {
        return Some(Host::Render);
    }
    if files
        .keys()
        .any(|path| path.ends_with(".tf") && text(path).contains("aws_ecs_"))
    {
        return Some(Host::Ecs);
    }
    let yaml = |path: &String| path.ends_with(".yaml") || path.ends_with(".yml");
    if files.keys().any(|path| {
        path.ends_with("Chart.yaml")
            || path.ends_with("kustomization.yaml")
            || (yaml(path)
                && !path.starts_with(".github/")
                && text(path).contains("apiVersion:")
                && text(path).contains("kind: Deployment"))
    }) {
        return Some(Host::Kubernetes);
    }
    if files
        .keys()
        .any(|path| path.starts_with(".github/workflows/") && yaml(path))
    {
        return Some(Host::GitHubActions);
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tree(files: &[(&str, &str)]) -> BTreeMap<String, Vec<u8>> {
        files
            .iter()
            .map(|(path, body)| ((*path).to_owned(), body.as_bytes().to_vec()))
            .collect()
    }

    #[test]
    fn detects_each_host_from_its_files() {
        type Case<'a> = (Vec<(&'a str, &'a str)>, Option<Host>);
        let cases: Vec<Case> = vec![
            (vec![("vercel.json", "{}")], Some(Host::Vercel)),
            (
                vec![("fly.toml", "app = \"card-check\"\nprimary_region = \"syd\"")],
                Some(Host::Fly {
                    app: Some("card-check".into()),
                }),
            ),
            (vec![("render.yaml", "services: []")], Some(Host::Render)),
            (
                vec![("infra/main.tf", "resource \"aws_ecs_service\" \"app\" {}")],
                Some(Host::Ecs),
            ),
            (
                vec![("deploy/app.yaml", "apiVersion: apps/v1\nkind: Deployment")],
                Some(Host::Kubernetes),
            ),
            (
                vec![("charts/app/Chart.yaml", "name: app")],
                Some(Host::Kubernetes),
            ),
            (
                vec![(".github/workflows/deploy.yml", "on: push")],
                Some(Host::GitHubActions),
            ),
            (vec![("src/main.rs", "fn main() {}")], None),
            (
                vec![("infra/main.tf", "resource \"aws_s3_bucket\" \"b\" {}")],
                None,
            ),
        ];
        for (files, want) in cases {
            assert_eq!(detect(&tree(&files)), want, "{files:?}");
        }
    }

    #[test]
    fn the_more_specific_host_wins_over_a_workflow() {
        let files = tree(&[
            (".github/workflows/deploy.yml", "on: push"),
            ("vercel.json", "{}"),
        ]);
        assert_eq!(detect(&files), Some(Host::Vercel));
    }

    #[test]
    fn host_pages_are_links_and_an_unsafe_fly_app_name_is_dropped() {
        let (label, url) = Host::Vercel.page("acme/card-check", true).unwrap();
        assert_eq!(label, "Vercel → card-check → Environment Variables");
        assert!(url.starts_with("https://vercel.com/d?to="), "{url}");
        let fly = detect(&tree(&[("fly.toml", "app = \"x/../y\"")])).unwrap();
        assert_eq!(fly, Host::Fly { app: None });
        let (_, url) = Host::GitHubActions.page("acme/card-check", true).unwrap();
        assert_eq!(
            url,
            "https://github.com/acme/card-check/settings/secrets/actions"
        );
        assert!(Host::GitHubActions.page("org/card-check", false).is_none());
    }
}
