use super::*;
use anyhow::ensure;
use std::collections::BTreeSet;

pub(super) fn bindings_changed(environment: &Value) -> bool {
    match (
        environment["providerRevision"].as_i64(),
        environment["appliedProviderRevision"].as_i64(),
    ) {
        (Some(desired), Some(applied)) => desired != applied,
        _ => false,
    }
}

/// How long a waking sandbox may wait for its changed connections. Attaching and
/// publishing took about two seconds on 28 December 2026, and a thread's start holds up the
/// owner's loop.
const BEFORE_BOOT: Duration = Duration::from_secs(10);

/// The provider state one environment wants, as a failing refresh is paced on it.
pub(super) fn desired_revision(work: &Value) -> String {
    format!("{}:{:?}", work["providerRevision"], revision(work))
}

/// A provider refresh that keeps failing is tried again this often at most.
const REFRESH_RETRY_CAP: Duration = Duration::from_secs(300);

/// Paces provider refreshes that keep failing, per environment. A refresh spends
/// the owner's access limit (600 calls a minute for all its environments) on
/// every attempt, and one that cannot succeed, such as a provider
/// whose credential expired, would otherwise be tried at every check. A failed
/// refresh waits 5s doubling to five minutes; a new desired revision is tried at once.
pub(super) struct RefreshPacing {
    backoff: backoff::Backoff,
    /// The desired revision each failing environment last failed on.
    failing: HashMap<String, String>,
}

impl Default for RefreshPacing {
    fn default() -> Self {
        Self {
            backoff: backoff::Backoff::capped(REFRESH_RETRY_CAP),
            failing: HashMap::new(),
        }
    }
}

impl RefreshPacing {
    /// Whether the environment's refresh of `revision` may be tried now.
    pub(super) fn due(&mut self, key: &str, revision: &str, now: Instant) -> bool {
        if self
            .failing
            .get(key)
            .is_some_and(|failed| failed != revision)
        {
            self.succeeded(key);
        }
        self.backoff.ready(key, now)
    }

    /// Whether the environment's last refresh of `revision` failed.
    fn failing(&self, key: &str, revision: &str) -> bool {
        self.failing
            .get(key)
            .is_some_and(|failed| failed == revision)
    }

    /// Records a failed refresh of `revision` and returns the delay before the next.
    pub(super) fn failed(&mut self, key: &str, revision: &str, now: Instant) -> Duration {
        self.failing.insert(key.to_owned(), revision.to_owned());
        self.backoff.failed(key, now)
    }

    /// Ends the environment's current delay, as if it had passed.
    #[cfg(test)]
    pub(super) fn elapse(&mut self, key: &str) {
        self.backoff.elapse(key);
    }

    pub(super) fn succeeded(&mut self, key: &str) {
        self.failing.remove(key);
        self.backoff.succeeded(key);
    }
}

impl Owner {
    pub(super) async fn migrate_legacy_providers(&self) -> Result<()> {
        let origin = self.config.system_url.trim_end_matches('/');
        let pending: Value = self
            .http
            .get(format!("{origin}/internal/providers/migrations"))
            .bearer_auth(self.config.identity.bearer().await?)
            .send()
            .await?
            .error_for_status()?
            .json()
            .await?;
        let mut members = pending["members"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(Value::as_str)
            .map(str::to_owned)
            .collect::<BTreeSet<_>>();
        let cache = self.config.root.join("credentials");
        if cache.is_dir() {
            for entry in std::fs::read_dir(&cache)? {
                let entry = entry?;
                if let Some(name) = entry
                    .file_name()
                    .to_str()
                    .filter(|name| uuid::Uuid::parse_str(name).is_ok())
                    && entry.path().join("codex-auth.json").is_file()
                {
                    members.insert(name.to_owned());
                }
            }
        }
        for member in &members {
            uuid::Uuid::parse_str(member)?;
            let directory = self.config.root.join("credentials").join(member);
            let path = directory.join("codex-auth.json");
            let auth = if path.exists() {
                ensure!(
                    std::fs::metadata(&path)?.len() <= 65_536,
                    "legacy credential exceeds limit"
                );
                Some(std::fs::read_to_string(&path)?)
            } else {
                None
            };
            let result: Value = self
                .http
                .post(format!("{origin}/internal/providers/migrate"))
                .bearer_auth(self.config.identity.bearer().await?)
                .json(&json!({"userId":member,"authJson":auth}))
                .send()
                .await?
                .error_for_status()?
                .json()
                .await?;
            if result["migrated"] == true && directory.exists() {
                for name in ["codex-auth.json", "codex-revision"] {
                    let path = directory.join(name);
                    if path.is_file() {
                        std::fs::remove_file(path)?;
                    }
                }
                if std::fs::read_dir(&directory)?.next().is_none() {
                    std::fs::remove_dir(directory)?;
                }
            }
        }
        Ok(())
    }
    pub(super) fn begin_provider_refresh(
        &mut self,
        work: &Value,
        key: &str,
        revision: Option<(i64, i64, Vec<String>)>,
        desired_revision: String,
    ) -> Result<()> {
        let record = self.store.get(key)?.clone();
        let authority = record
            .authority
            .as_ref()
            .context("missing provider placement authority")?;
        let desired = self.environment_providers(work, work["kind"] == "workspace", authority);
        // A replaced sandbox still lists a credential until it is detached, and OpenShell
        // will not delete the credential while it does. This one's refresh does not wait
        // for that: Studio retries the deletion until the last sandbox let go of it.
        self.release_replaced(key, desired.clone());
        let refresh = Refresh {
            connections: Connections {
                work: work.clone(),
                desired,
                installation: self.config.model_provider.clone(),
            },
            record: record.clone(),
            placement: self.placement.clone(),
            http: self.http.clone(),
            identity: self.config.identity.clone(),
            system_url: self.config.system_url.clone(),
        };
        self.provider_updates.insert(
            key.to_owned(),
            Pending {
                record,
                revision,
                desired_revision,
                task: tokio::spawn(refresh.run()),
            },
        );
        Ok(())
    }

    /// The connections to attach before the agent boots in a sandbox that slept while one
    /// changed. The refresh of a serving environment comes too late for it: the message that
    /// woke it is answered first, with the connections from before it slept. Any other start
    /// gets `None` and waits for nothing, and so does one whose last refresh of the same
    /// revision failed: a connection that cannot be attached must not slow every wake.
    pub(super) fn changed_while_asleep(&self, work: &Value, key: &str) -> Option<Connections> {
        if work["phase"] != "suspended"
            || !bindings_changed(work)
            || self
                .provider_refreshes
                .failing(key, &desired_revision(work))
        {
            return None;
        }
        let authority = self.store.records.get(key)?.authority.as_ref()?;
        Some(Connections {
            work: work.clone(),
            desired: self.environment_providers(work, work["kind"] == "workspace", authority),
            installation: self.config.model_provider.clone(),
        })
    }

    /// Keep mutations of this sandbox serialized while other environments converge.
    pub(super) async fn settle_provider_refresh(
        &mut self,
        work: &Value,
        key: &str,
    ) -> Result<bool> {
        let Some(pending) = self.provider_updates.get(key) else {
            return Ok(false);
        };
        if !pending.task.is_finished() {
            return Ok(true);
        }
        let pending = self
            .provider_updates
            .remove(key)
            .context("provider refresh missing")?;
        let result = pending.task.await.context("provider refresh task failed")?;
        let current = self.store.records.get(key).is_some_and(|record| {
            record.generation == pending.record.generation
                && record.sandbox_id == pending.record.sandbox_id
                && record.authority == pending.record.authority
        }) && revision(work) == pending.revision;
        if !current {
            return Ok(false);
        }
        match result {
            Ok(()) => {
                self.provider_refreshes.succeeded(key);
                if let Some(revision) = pending.revision {
                    self.checked_provider_bindings
                        .insert(key.to_owned(), revision);
                }
            }
            Err(error) => {
                self.provider_refreshes
                    .failed(key, &pending.desired_revision, Instant::now());
                return Err(error);
            }
        }
        Ok(false)
    }

    /// Drop managed providers a stopped thread or team workspace no longer wants,
    /// including a sandbox retained from the previous runtime. A stopped supervisor
    /// is not running, so this only detaches. A provider still attached to a stopped
    /// sandbox blocks its deletion, so a revoke in Studio would never finish.
    pub(super) async fn release_stopped_providers(
        &mut self,
        work: &Value,
        key: &str,
    ) -> Result<()> {
        let Some(generation) = work["generation"].as_i64() else {
            return Ok(());
        };
        let Some(revision_n) = work["providerRevision"].as_i64() else {
            return Ok(());
        };
        let revision = (
            generation,
            revision_n,
            thread_providers(None, Vec::new(), None, work),
        );
        if self.released_stopped_providers.get(key) == Some(&revision) {
            return Ok(());
        }
        let Ok(record) = self.store.get(key).cloned() else {
            return Ok(());
        };
        let Some(authority) = record.authority.clone() else {
            return Ok(());
        };
        let workspace = work["kind"] == "workspace";
        let keep = self.environment_providers(work, workspace, &authority);
        if let Some(id) = record.sandbox_id.clone() {
            self.placement
                .release_absent_providers(
                    &authority,
                    &record.name,
                    &id,
                    &keep,
                    self.config.model_provider.as_deref(),
                )
                .await?;
        }
        self.release_replaced(key, keep);
        self.released_stopped_providers
            .insert(key.to_owned(), revision);
        Ok(())
    }
}

pub(super) fn revision(work: &Value) -> Option<(i64, i64, Vec<String>)> {
    Some((
        work["generation"].as_i64()?,
        work["providerRevision"].as_i64()?,
        thread_providers(None, vec![], None, work),
    ))
}

pub(super) struct Pending {
    record: Record,
    revision: Option<(i64, i64, Vec<String>)>,
    desired_revision: String,
    pub task: JoinHandle<Result<()>>,
}

/// The connections one environment's sandbox should have.
pub(super) struct Connections {
    work: Value,
    desired: Vec<String>,
    installation: Option<String>,
}

impl Connections {
    async fn attach(
        &self,
        placement: &dyn Placement,
        authority: &Authority,
        name: &str,
        sandbox: &str,
    ) -> Result<()> {
        // The same set the environment was created with: a narrower one detaches the
        // member's subscription and the source providers (a later git push is denied).
        placement
            .sync_providers(
                authority,
                name,
                sandbox,
                &self.desired,
                self.installation.as_deref(),
            )
            .await?;
        // OpenShell injects updated references into new processes, not the
        // already-running agent. It reads the ones published here.
        publish_references(placement, authority, name, sandbox, &self.work).await
    }

    /// Attaches them to a started sandbox whose agent has not booted yet. The boot goes on
    /// whatever becomes of this: the refresh of the serving environment does it again, and
    /// only that one tells Studio.
    pub(super) async fn attach_before_boot(
        &self,
        placement: &dyn Placement,
        authority: &Authority,
        name: &str,
        sandbox: &str,
    ) {
        let attached = self.attach(placement, authority, name, sandbox);
        let error = match tokio::time::timeout(BEFORE_BOOT, attached).await {
            Ok(Ok(())) => return,
            Ok(Err(error)) => format!("{error:#}"),
            Err(_) => format!("no answer in {} s", BEFORE_BOOT.as_secs()),
        };
        tracing::warn!(
            error = %error,
            sandbox,
            "changed connections were not attached before the boot"
        );
    }
}

struct Refresh {
    connections: Connections,
    record: Record,
    placement: Arc<dyn Placement>,
    http: reqwest::Client,
    identity: system_identity::ServiceClient,
    system_url: String,
}

impl Refresh {
    async fn run(self) -> Result<()> {
        let work = &self.connections.work;
        let workspace = work["kind"] == "workspace";
        let subject = text(work, if workspace { "projectId" } else { "threadId" })?;
        let record = &self.record;
        let authority = record
            .authority
            .as_ref()
            .context("missing provider placement authority")?;
        let sandbox = record
            .sandbox_id
            .as_deref()
            .context("missing provider placement")?;
        self.connections
            .attach(self.placement.as_ref(), authority, &record.name, sandbox)
            .await?;
        let mut result = json!({"action":if workspace{"workspace_providers_refreshed"}else{"providers_refreshed"},"generation":work["generation"],"providerRevision":work["providerRevision"]});
        result[if workspace { "projectId" } else { "threadId" }] = json!(subject);
        readiness::api(&self.http, &self.identity, &self.system_url, result).await?;
        Ok(())
    }
}

/// Publishes to a sandbox's agent the provider references its own OpenShell environment
/// carries now. The agent reads them from a file under `/sandbox`, which a present copy
/// makes authoritative over its process environment, and an OpenShell reference resolves
/// only in the sandbox and provider revision that issued it.
/// The gateway does not project custom profile config, so Studio supplies the member's
/// non-secret Codex account.
pub(super) async fn publish_references(
    placement: &dyn Placement,
    authority: &Authority,
    name: &str,
    sandbox: &str,
    work: &Value,
) -> Result<()> {
    let workspace = work["kind"] == "workspace";
    let codex_account = work["codexAccountId"]
        .as_str()
        .filter(|account| crate::provider_environment::valid_account(account));
    let mut publish: Vec<String> = vec![
        "/usr/local/bin/system-agent".into(),
        "provider-environment".into(),
    ];
    if let Some(account) = codex_account {
        publish.extend(["--codex-account".into(), account.to_owned()]);
    }
    placement
        .exec(authority, name, sandbox, publish, Vec::new())
        .await?;
    // Whether the built-in coding session may start, when this Studio says. Its own
    // call, and a failure only logs: an agent from before the flag refuses it, and
    // then never starts that session anyway.
    if let Some(offered) = work["hostedCoding"].as_bool().filter(|_| !workspace) {
        let command = vec![
            "/usr/local/bin/system-agent".into(),
            "provider-environment".into(),
            "--hosted-coding".into(),
            offered.to_string(),
        ];
        if let Err(error) = placement
            .exec(authority, name, sandbox, command, Vec::new())
            .await
        {
            tracing::warn!(error = %format!("{error:#}"), sandbox, "the hosted coding flag was not published");
        }
    }
    if !workspace && work["providerSlots"]["codex"].is_string() {
        let mut command: Vec<String> =
            vec!["/usr/local/bin/node".into(), "-e".into(), CODEX_FILE.into()];
        command.extend(codex_account.map(str::to_owned));
        placement
            .exec(authority, name, sandbox, command, Vec::new())
            .await?;
    }
    Ok(())
}

// Works in retained images too. The only token written is an identity-bound
// OpenShell reference; gateway policy owns real expiry, refresh and revocation.
// A sandbox whose environment carries no Codex reference keeps no Codex auth file:
// the one a move copied resolves only in the source sandbox, and failing here held
// every move to Docker (Foundry, 2 Dec 2026). The published provider environment
// then has no Codex reference either, so delivery does not offer Codex there.
const CODEX_FILE: &str = r#"const fs=require('fs'); const ref=process.env.SYSTEM_CODEX_ACCESS_TOKEN||''; if(!ref){fs.rmSync('/sandbox/.coding/codex-home/auth.json',{force:true});process.exit(0);} const prefix=['openshell:resolve:env:','sk-OPENSHELL-RESOLVE-ENV-'].find(p=>ref.startsWith(p)); if(!prefix)process.exit(1); const id=ref.slice(prefix.length); if(!/^[A-Za-z0-9_-]+$/.test(id))process.exit(1); const account=process.env.CODEX_ACCOUNT_ID||process.argv[1]; if(!account)process.exit(1); const encode=v=>Buffer.from(JSON.stringify(v)).toString('base64url'); const claims={exp:4102444800,'https://api.openai.com/auth':{chatgpt_account_id:account}}; const token=encode({alg:'none'})+'.'+encode(claims)+'.OPENSHELL-RESOLVE-ENV-'+id; const home='/sandbox/.coding/codex-home'; fs.mkdirSync(home,{recursive:true,mode:448}); fs.writeFileSync(home+'/auth.json',JSON.stringify({auth_mode:'chatgptAuthTokens',OPENAI_API_KEY:null,tokens:{id_token:token,access_token:token,refresh_token:'',account_id:account},last_refresh:new Date().toISOString()}),{mode:384});"#;

#[cfg(test)]
mod pacing_tests {
    use super::*;

    #[test]
    fn a_failing_refresh_waits_longer_each_time_and_a_new_revision_is_tried_at_once() {
        let mut pacing = RefreshPacing::default();
        let now = Instant::now();
        assert!(pacing.due("w", "1", now));
        let first = pacing.failed("w", "1", now);
        assert!(first >= Duration::from_millis(2500) && first <= Duration::from_secs(5));
        assert!(!pacing.due("w", "1", now));
        assert!(pacing.due("w", "1", now + first));
        assert!(
            pacing.due("other", "1", now),
            "environments pace independently"
        );
        let mut last = first;
        for _ in 0..12 {
            last = pacing.failed("w", "1", now);
        }
        assert!(last >= REFRESH_RETRY_CAP / 2 && last <= REFRESH_RETRY_CAP);
        assert!(!pacing.due("w", "1", now + Duration::from_secs(60)));
        assert!(
            pacing.due("w", "2", now),
            "a new desired revision is tried at once"
        );
        let again = pacing.failed("w", "2", now);
        assert!(again <= Duration::from_secs(5), "and paced from the start");
        pacing.succeeded("w");
        assert!(pacing.due("w", "2", now));
    }
}
