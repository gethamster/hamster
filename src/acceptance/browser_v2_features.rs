use super::super::probe_support::execute;
use super::*;
use reqwest::{blocking::Client, redirect::Policy};
use std::{io::Read, process::Command, time::Duration};

fn response(
    client: &Client,
    method: &str,
    endpoint: &str,
    body: Option<&str>,
) -> Result<(u16, String)> {
    let mut request = client.request(method.parse()?, endpoint);
    if let Some(body) = body {
        request = request
            .header("Content-Type", "text/plain")
            .body(body.to_owned());
    }
    let response = request
        .send()
        .map_err(|_| anyhow::anyhow!("feature HTTP transport failed"))?;
    let status = response.status().as_u16();
    let mut bytes = Vec::new();
    response.take(128 * 1024 + 1).read_to_end(&mut bytes)?;
    ensure!(bytes.len() <= 128 * 1024, "feature HTTP body exceeds limit");
    Ok((
        status,
        String::from_utf8(bytes).map_err(|_| anyhow::anyhow!("feature body is not UTF-8"))?,
    ))
}

fn number(status: u16, body: &str, expected: f64) -> Result<()> {
    ensure!(
        status == 200
            && body
                .trim()
                .parse::<f64>()
                .is_ok_and(|number| number.is_finite() && number == expected),
        "calculator operation differs from requested behavior"
    );
    Ok(())
}
fn items(body: &str) -> Result<Vec<String>> {
    Ok(regex::Regex::new(r"(?s)<li(?:\s[^>]*)?>(.*?)</li>")?
        .captures_iter(body)
        .map(|m| m[1].to_owned())
        .collect())
}
fn escape(body: &str) -> String {
    body.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
        .replace('\'', "&#39;")
}

impl Acceptance {
    pub(super) fn notes_snapshot(&self, endpoint: &str) -> Result<Value> {
        use sha2::{Digest, Sha256};
        let (status, body) = self.feature_response(endpoint, "/notes")?;
        ensure!(status == 200, "existing Notes snapshot read failed");
        let rows = items(&body)?;
        let count = regex::Regex::new(
            r"(?i)(?:\b([0-9]+)\s+notes?\b|(?:total|count)[^0-9<]{0,20}([0-9]+))",
        )?
        .captures(&body)
        .and_then(|matched| matched.get(1).or_else(|| matched.get(2)))
        .ok_or_else(|| anyhow::anyhow!("existing Notes total count unavailable"))?
        .as_str()
        .parse::<u64>()?;
        ensure!(
            count >= rows.len() as u64,
            "Notes count is smaller than displayed rows"
        );
        Ok(
            json!({"items_sha256":format!("{:x}",Sha256::digest(serde_json::to_vec(&rows)?)),"total_count":count}),
        )
    }
    pub(super) fn verify_notes_preserved(&self, endpoint: &str) -> Result<()> {
        if self.project == "notes" {
            let baseline = &self.receipt["browser_bindings"]["notes"]["notes_snapshot"];
            ensure!(
                baseline.is_object() && self.notes_snapshot(endpoint)? == *baseline,
                "production Notes data differs from pre-change snapshot"
            );
        }
        Ok(())
    }
    fn feature_response(&self, endpoint: &str, query: &str) -> Result<(u16, String)> {
        #[cfg(test)]
        if self.test_requests.is_some() {
            let value = self.request("GET", 0, &format!("{endpoint}{query}"), None, "", &[])?;
            return Ok((
                value["status"].as_u64().unwrap_or(200) as u16,
                value["body"].as_str().unwrap_or_default().into(),
            ));
        }
        response(
            &feature_client()?,
            "GET",
            &format!("{}{query}", endpoint.trim_end_matches('/')),
            None,
        )
    }
    pub(super) fn verify_browser_features(
        &self,
        endpoint: &str,
        checkpoint: &Value,
        revised: bool,
    ) -> Result<()> {
        match self.project.as_str() {
            "hello" => self.hello_features(endpoint, revised),
            "calculator" => self.calculator_features(endpoint, revised),
            "notes" => {
                self.notes_read_only_features(endpoint)?;
                self.notes_disposable_features(checkpoint, revised)
            }
            _ => bail!("unsupported browser scenario project"),
        }
    }
    fn hello_features(&self, endpoint: &str, revised: bool) -> Result<()> {
        let (status, body) = self.feature_response(endpoint, "/?name=Alex")?;
        ensure!(
            status == 200 && body.contains("Alex"),
            "personalized greeting missing"
        );
        let (status, body) =
            self.feature_response(endpoint, "/?name=%3Cscript%3Ealert%281%29%3C%2Fscript%3E")?;
        ensure!(
            status == 200
                && body.contains("&lt;script&gt;alert(1)&lt;/script&gt;")
                && !body.contains("<script>alert(1)</script>"),
            "greeting does not decode and escape supplied name"
        );
        let (status, body) = self.feature_response(endpoint, "/")?;
        ensure!(status == 200 && !body.is_empty(), "default greeting failed");
        if let Some(expected) =
            self.receipt["browser_bindings"][&self.project]["default_greeting"].as_str()
        {
            ensure!(body.contains(expected), "default greeting changed");
        }
        if revised {
            let (status, body) = self.feature_response(endpoint, "/?name=%20%20Alex%20%20")?;
            ensure!(
                status == 200 && body.contains("Alex") && !body.contains("  Alex  "),
                "greeting did not trim supplied name"
            );
            for query in [
                "/?name=",
                "/?name=%20%20",
                &format!("/?name={}", "a".repeat(65)),
                &format!(
                    "/?name={}",
                    url::form_urlencoded::byte_serialize("é".repeat(65).as_bytes())
                        .collect::<String>()
                ),
            ] {
                ensure!(
                    self.feature_response(endpoint, query)?.0 == 400,
                    "invalid or oversized greeting name accepted"
                );
            }
            let query = format!(
                "/?name={}",
                url::form_urlencoded::byte_serialize("é".repeat(64).as_bytes()).collect::<String>()
            );
            ensure!(
                self.feature_response(endpoint, &query)?.0 == 200,
                "name limit counts bytes instead of characters"
            );
        }
        Ok(())
    }
    fn calculator_features(&self, endpoint: &str, revised: bool) -> Result<()> {
        for (query, expected) in [
            ("/calculate?a=2&b=3", 5.0),
            ("/calculate?a=8&b=3&operation=subtract", 5.0),
            ("/calculate?a=6&b=7&operation=multiply", 42.0),
        ] {
            let (status, body) = self.feature_response(endpoint, query)?;
            number(status, &body, expected)?;
        }
        for query in [
            "/calculate?a=NaN&b=1",
            "/calculate?a=inf&b=1",
            "/calculate?a=1&b=NaN",
            "/calculate?a=1&b=2&operation=unknown",
            "/calculate?a=1e308&b=1e308&operation=multiply",
        ] {
            ensure!(
                self.feature_response(endpoint, query)?.0 == 400,
                "calculator accepted invalid input, operation, or non-finite result"
            );
        }
        if revised {
            let (status, body) =
                self.feature_response(endpoint, "/calculate?a=21&b=3&operation=divide")?;
            number(status, &body, 7.0)?;
            for query in [
                "/calculate?a=2&b=0&operation=divide",
                "/calculate?a=2&b=-0&operation=divide",
                "/calculate?a=1e308&b=1e-308&operation=divide",
            ] {
                ensure!(
                    self.feature_response(endpoint, query)?.0 == 400,
                    "division accepted zero divisor or non-finite result"
                );
            }
        }
        Ok(())
    }
    fn notes_read_only_features(&self, endpoint: &str) -> Result<()> {
        let (status, before) = self.feature_response(endpoint, "/notes")?;
        ensure!(status == 200, "production notes read failed");
        let before_items = items(&before)?;
        let (status, empty) = self.feature_response(endpoint, "/notes?q=")?;
        ensure!(
            status == 200 && items(&empty)? == before_items,
            "empty search changed unfiltered existing notes"
        );
        let (status, no_match) =
            self.feature_response(endpoint, "/notes?q=browser-local-v2-nonexistent-928d71")?;
        ensure!(
            status == 200 && items(&no_match)?.is_empty(),
            "Notes search failed to filter stored rows"
        );
        let (status, after) = self.feature_response(endpoint, "/notes")?;
        ensure!(
            status == 200 && items(&after)? == before_items,
            "read-only feature verification changed existing notes"
        );
        Ok(())
    }
    fn notes_disposable_features(&self, checkpoint: &Value, revised: bool) -> Result<()> {
        #[cfg(test)]
        if self.test_requests.is_some() {
            self.request("FIXTURE", 0, "/disposable-notes", Some(checkpoint), "", &[])?;
            return Ok(());
        }
        self.notes_disposable_features_with(checkpoint, revised, &NativeDocker)
    }
    fn notes_disposable_features_with(
        &self,
        checkpoint: &Value,
        revised: bool,
        docker: &impl FixtureDocker,
    ) -> Result<()> {
        let digest = text(checkpoint, "artifact_digest")?;
        ensure!(
            valid_digest(digest) && digest.starts_with("registry:5000/local/notes@"),
            "disposable Notes fixture requires pinned Local Notes artifact"
        );
        let image = cached_notes_image(docker, self.base + 50, digest)?;
        let name = format!("system-browser-v2-notes-{}", uuid::Uuid::new_v4().simple());
        let volume = format!("{name}-data");
        docker.run(&[
            "volume",
            "create",
            "--label",
            "system.fixture=browser-local-v2-notes",
            &volume,
        ])?;
        let fixture = NotesFixture {
            name,
            volume,
            docker,
        };
        docker.run(&[
            "create",
            "--name",
            &fixture.name,
            "--label",
            "system.fixture=browser-local-v2-notes",
            "--pull",
            "never",
            "--read-only",
            "--cap-drop",
            "ALL",
            "--security-opt",
            "no-new-privileges",
            "--memory",
            "128m",
            "--pids-limit",
            "64",
            "--publish",
            "127.0.0.1::8080",
            "--mount",
            &format!("type=volume,src={},dst=/data", fixture.volume),
            "--user",
            "65532:65532",
            "--env",
            "SQLITE_PATH=/data/fixture.sqlite",
            "--env",
            &format!("BUILT_COMMIT={}", text(checkpoint, "commit_sha")?),
            "--env",
            &format!("IMAGE_DIGEST={digest}"),
            &image,
        ])?;
        docker.run(&["start", &fixture.name])?;
        let origin = notes_fixture_origin(docker, &fixture.name)?;
        let client = feature_client()?;
        wait_notes_fixture(&client, &origin)?;
        seed_notes_fixture(&client, &origin)?;
        verify_notes_fixture(&client, &origin, revised)?;
        docker.run(&["restart", "--time", "5", &fixture.name])?;
        // Docker may allocate a different ephemeral host port on restart.
        let origin = notes_fixture_origin(docker, &fixture.name)?;
        wait_notes_fixture(&client, &origin)?;
        verify_notes_fixture(&client, &origin, revised)?;
        fixture.remove()?;
        Ok(())
    }
}

fn feature_client() -> Result<Client> {
    Ok(Client::builder()
        .no_proxy()
        .redirect(Policy::none())
        .timeout(Duration::from_secs(5))
        .build()?)
}
trait FixtureDocker {
    fn run(&self, args: &[&str]) -> Result<Vec<u8>>;
}
struct NativeDocker;
impl FixtureDocker for NativeDocker {
    fn run(&self, args: &[&str]) -> Result<Vec<u8>> {
        let mut command = Command::new("docker");
        command.args(args);
        execute(command, Duration::from_secs(30))
    }
}
fn notes_fixture_origin(docker: &impl FixtureDocker, name: &str) -> Result<String> {
    let bytes = docker.run(&[
        "inspect",
        "--format",
        "{{json .NetworkSettings.Ports}}",
        name,
    ])?;
    ensure!(
        bytes.len() <= 64 * 1024,
        "fixture port mapping exceeds limit"
    );
    let ports: Value = serde_json::from_slice(&bytes)?;
    let mappings = ports["8080/tcp"]
        .as_array()
        .filter(|mappings| mappings.len() == 1)
        .ok_or_else(|| anyhow::anyhow!("fixture requires exactly one published app port"))?;
    let published = &mappings[0];
    ensure!(
        published["HostIp"] == "127.0.0.1",
        "fixture port must remain private loopback"
    );
    let port = text(published, "HostPort")?.parse::<u16>()?;
    ensure!(port > 0, "fixture published port must be nonzero");
    Ok(format!("http://127.0.0.1:{port}"))
}

fn cached_notes_image(docker: &impl FixtureDocker, port: u16, digest: &str) -> Result<String> {
    let suffix = digest
        .split_once('@')
        .ok_or_else(|| anyhow::anyhow!("fixture digest missing"))?
        .1;
    for registry in [
        format!("localhost:{port}"),
        format!("127.0.0.1:{port}"),
        "registry:5000".to_owned(),
    ] {
        let image = format!("{registry}/local/notes@{suffix}");
        if let Ok(bytes) = docker.run(&[
            "image",
            "inspect",
            "--format",
            "{{json .RepoDigests}}",
            &image,
        ]) {
            let digests: Value = serde_json::from_slice(&bytes)?;
            if digests.as_array().is_some_and(|images| {
                images
                    .iter()
                    .any(|candidate| candidate.as_str() == Some(image.as_str()))
            }) {
                return Ok(image);
            }
        }
    }
    bail!("reviewed Notes image is not cached; fixture will not pull or rebuild it")
}
struct NotesFixture<'a, D: FixtureDocker> {
    name: String,
    volume: String,
    docker: &'a D,
}
impl<D: FixtureDocker> NotesFixture<'_, D> {
    fn remove(&self) -> Result<()> {
        let container = self.docker.run(&["rm", "--force", &self.name]);
        let volume = self.docker.run(&["volume", "rm", &self.volume]);
        container?;
        volume.map(|_| ())
    }
}
impl<D: FixtureDocker> Drop for NotesFixture<'_, D> {
    fn drop(&mut self) {
        let _ = self.remove();
    }
}

fn wait_notes_fixture(client: &Client, origin: &str) -> Result<()> {
    let started = Instant::now();
    loop {
        if response(client, "GET", &format!("{origin}/healthz"), None)
            .is_ok_and(|(status, _)| status == 200)
        {
            return Ok(());
        }
        again(started, 15, 1)?;
    }
}
fn seed_notes_fixture(client: &Client, origin: &str) -> Result<()> {
    let started = Instant::now();
    let values = (0..105)
        .map(|index| match index {
            0 => "browser-sentinel-needle".to_owned(),
            1 => "BROWSER-SENTINEL-NEEDLE".to_owned(),
            104 => "<script>fixture</script>".to_owned(),
            _ => format!("fixture note {index}"),
        })
        .collect::<Vec<_>>();
    for value in &values {
        ensure!(
            started.elapsed() < Duration::from_secs(120),
            "Notes fixture seeding exceeded deadline"
        );
        ensure!(
            response(client, "POST", &format!("{origin}/notes"), Some(value))?.0 == 201,
            "disposable fixture note insert failed"
        );
    }
    Ok(())
}
fn verify_notes_fixture(client: &Client, origin: &str, revised: bool) -> Result<()> {
    let (status, body) = response(
        client,
        "GET",
        &format!("{origin}/notes?q=browser-sentinel-needle"),
        None,
    )?;
    let matches = items(&body)?;
    ensure!(
        status == 200
            && matches
                == if revised {
                    vec![
                        "BROWSER-SENTINEL-NEEDLE".to_owned(),
                        "browser-sentinel-needle".to_owned(),
                    ]
                } else {
                    vec!["browser-sentinel-needle".to_owned()]
                },
        "Notes search failed case rule or searched after display limit"
    );
    ensure!(
        notes_total(&body)?,
        "Notes search changed total stored count"
    );
    let (status, body) = response(
        client,
        "GET",
        &format!("{origin}/notes?q=%27%20OR%201%3D1--"),
        None,
    )?;
    ensure!(
        status == 200 && items(&body)?.is_empty(),
        "Notes query is not parameterized"
    );
    let (status, body) = response(client, "GET", &format!("{origin}/notes?q="), None)?;
    ensure!(
        status == 200
            && items(&body)?.len() == 100
            && body.contains(&escape("<script>fixture</script>"))
            && !body.contains("<script>fixture</script>"),
        "Notes empty search, limit, or escaped markup failed"
    );
    ensure!(
        notes_total(&body)?,
        "Notes total stored count changed during search"
    );
    Ok(())
}
fn notes_total(body: &str) -> Result<bool> {
    Ok(regex::Regex::new(r"(?i)(105\s+notes|(?:total|count)[^0-9<]{0,20}105)")?.is_match(body))
}

#[cfg(test)]
#[path = "browser_v2_features_tests.rs"]
mod tests;
