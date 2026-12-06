//! Explicit, exclusive-owner maintenance. Each external commit has a durable replay identity.
use super::*;
use anyhow::ensure;
use serde::{Deserialize, Serialize};

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct Request {
    pub subject: String,
    pub expected_binding: String,
    pub expected_generation: i64,
    pub sandbox: String,
    pub request_id: String,
}

#[derive(Clone, Copy, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
enum Step {
    Prepared,
    Activated,
    Stopped,
    Started,
    Complete,
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct Intent {
    request: Request,
    step: Step,
    execution_sha256: String,
    execution_scope_sha256: String,
    execution_revision: Option<String>,
}

impl Intent {
    pub(super) fn verify_execution(&self, bytes: &[u8]) -> Result<()> {
        use sha2::Digest;
        ensure!(
            format!("{:x}", sha2::Sha256::digest(bytes)) == self.execution_sha256,
            "execution grant changed; restore this request's original grant before resuming"
        );
        Ok(())
    }
    pub fn complete(&self) -> bool {
        self.step == Step::Complete
    }
}

impl Request {
    fn validate(&self) -> Result<()> {
        let subject = self
            .subject
            .strip_prefix("workspace:")
            .unwrap_or(&self.subject);
        for (value, name) in [
            (subject, "subject"),
            (self.expected_binding.as_str(), "expected binding"),
            (self.request_id.as_str(), "request ID"),
        ] {
            let id =
                uuid::Uuid::parse_str(value).with_context(|| format!("{name} must be a UUID"))?;
            ensure!(!id.is_nil(), "{name} must not be a nil UUID");
        }
        ensure!(
            self.expected_generation > 0 && self.expected_generation < i64::MAX,
            "invalid expected generation"
        );
        ensure!(
            uuid::Uuid::parse_str(&self.request_id)?
                != uuid::Uuid::parse_str(&self.expected_binding)?,
            "request ID must differ from the old binding"
        );
        ensure!(
            !self.sandbox.is_empty()
                && self.sandbox.len() <= 256
                && !self.sandbox.chars().any(char::is_control),
            "invalid sandbox identity"
        );
        Ok(())
    }
    fn canonical(self) -> Result<Self> {
        self.validate()?;
        let subject = if let Some(project) = self.subject.strip_prefix("workspace:") {
            format!("workspace:{}", uuid::Uuid::parse_str(project)?)
        } else {
            uuid::Uuid::parse_str(&self.subject)?.to_string()
        };
        Ok(Self {
            subject,
            expected_binding: uuid::Uuid::parse_str(&self.expected_binding)?.to_string(),
            request_id: uuid::Uuid::parse_str(&self.request_id)?.to_string(),
            ..self
        })
    }

    fn generation(&self) -> i64 {
        self.expected_generation + 1
    }
}

pub(super) struct Command {
    pub request: Request,
    pub abandon: bool,
}

/// No credentials are accepted on argv. The normal owner's OIDC file authenticates RPCs.
pub(super) fn parse(arguments: &[String]) -> Result<(Option<Command>, Vec<String>)> {
    if !matches!(
        arguments.first().map(String::as_str),
        Some("rotate-proof" | "abandon-proof")
    ) {
        return Ok((None, arguments.to_vec()));
    }
    let mut options = std::collections::BTreeMap::new();
    let mut owner = Vec::new();
    let mut items = arguments[1..].iter();
    while let Some(flag) = items.next() {
        if matches!(
            flag.as_str(),
            "--subject"
                | "--expected-binding"
                | "--expected-generation"
                | "--sandbox-id"
                | "--request-id"
        ) {
            let value = items.next().context("rotation option needs a value")?;
            ensure!(
                options.insert(flag.as_str(), value.clone()).is_none(),
                "duplicate rotation option"
            );
        } else {
            owner.push(flag.clone());
        }
    }
    let mut take = |name| {
        options
            .remove(name)
            .with_context(|| format!("{name} is required for rotate-proof"))
    };
    let request = Request {
        subject: take("--subject")?,
        expected_binding: take("--expected-binding")?,
        expected_generation: take("--expected-generation")?.parse()?,
        sandbox: take("--sandbox-id")?,
        request_id: take("--request-id")?,
    };
    Ok((
        Some(Command {
            request: request.canonical()?,
            abandon: arguments[0] == "abandon-proof",
        }),
        owner,
    ))
}

impl Owner {
    /// Release only a never-acknowledged local intent whose original CAS can no
    /// longer commit: Studio has advanced beyond its expected generation.
    pub(super) async fn abandon_proof(&mut self, request: Request) -> Result<Value> {
        let request = request.canonical()?;
        let record = self.store.get(&request.subject)?;
        let intent = record
            .proof_rotation
            .as_ref()
            .context("no proof rotation is pending")?;
        ensure!(
            intent.request == request && intent.step == Step::Prepared,
            "only this request's prepared intent can be abandoned"
        );
        let mut body = self.rotation_body(&request)?;
        body["action"] = json!(if request.subject.starts_with("workspace:") {
            "workspace_proof_rotation_status"
        } else {
            "proof_rotation_status"
        });
        let status = self.api(body).await?;
        ensure!(
            status["requestId"] == request.request_id
                && status["state"] == "superseded"
                && status["currentGeneration"]
                    .as_i64()
                    .is_some_and(|generation| generation > request.expected_generation),
            "Studio has not proved this request superseded; resume the original rotation"
        );
        self.store.update(&request.subject, |record| Record {
            proof_rotation: None,
            ..record
        })?;
        self.store.record(json!({"event":"proof_rotation_abandoned","subject":request.subject,"requestId":request.request_id}));
        Ok(json!({"status":"abandoned","subject":request.subject,"requestId":request.request_id}))
    }

    fn rotation_step(&mut self, key: &str, step: Step) -> Result<()> {
        self.store.update(key, |mut record| {
            record
                .proof_rotation
                .as_mut()
                .expect("recorded intent")
                .step = step;
            record
        })
    }

    pub(super) fn rotation_intent(&mut self, request: &Request) -> Result<Intent> {
        request.validate()?;
        let record = self.store.get(&request.subject)?;
        if let Some(intent) = &record.proof_rotation {
            if intent.request == *request {
                ensure!(
                    record.sandbox_id.as_deref() == Some(&request.sandbox),
                    "sandbox identity changed"
                );
                let expected = if intent.step == Step::Prepared {
                    request.expected_generation
                } else {
                    request.generation()
                };
                let binding = if intent.step == Step::Prepared {
                    &request.expected_binding
                } else {
                    &request.request_id
                };
                ensure!(
                    record.generation == Some(expected)
                        && record.binding_id.as_deref() == Some(binding.as_str()),
                    "rotation binding or generation was superseded"
                );
                return Ok(intent.clone());
            }
            ensure!(intent.complete(), "another proof rotation is pending");
        }
        ensure!(
            record.generation == Some(request.expected_generation)
                && record.binding_id.as_deref() == Some(&request.expected_binding)
                && record.sandbox_id.as_deref() == Some(&request.sandbox),
            "expected binding, generation or sandbox differs"
        );
        ensure!(
            record.promotion.is_none() && record.pending_deletion.is_none(),
            "sandbox has another maintenance operation"
        );
        let grant = boot::Grant::read(&self.config.root)?;
        let intent = Intent {
            request: request.clone(),
            step: Step::Prepared,
            execution_sha256: grant.sha256,
            execution_scope_sha256: grant.scope_sha256,
            execution_revision: grant.revision,
        };
        self.store.update(&request.subject, |record| Record {
            proof_rotation: Some(intent.clone()),
            ..record
        })?;
        Ok(intent)
    }

    fn rotation_body(&self, request: &Request) -> Result<Value> {
        let record = self.store.get(&request.subject)?;
        let workspace = request.subject.starts_with("workspace:");
        let mut body = json!({
            "action": if workspace { "workspace_rotate_proof" } else { "rotate_proof" },
            "generation": request.generation(), "expectedGeneration": request.expected_generation,
            "expectedBindingId": request.expected_binding, "requestId": request.request_id,
            "sandboxId": request.sandbox, "sandboxName": record.name,
            "routeUrl": route::url(&self.config.ingress_url, &record.name)
        });
        if let Some(project) = request.subject.strip_prefix("workspace:") {
            body["projectId"] = json!(project);
            body["applicationRevision"] = json!(
                record
                    .proof_rotation
                    .as_ref()
                    .context("rotation intent")?
                    .execution_revision
            );
        } else {
            body["threadId"] = json!(request.subject);
        }
        if let Some(authority) = &record.authority {
            body["sandbox"] = json!({"size": authority.size, "docker": self.with_docker(&request.subject, authority)});
        }
        Ok(body)
    }

    async fn rotation_presence(&self, request: &Request) -> Result<placement::Sandbox> {
        let record = self.store.get(&request.subject)?;
        let authority = self.authority(&request.subject)?;
        let current = self
            .placement
            .sandbox(&authority, &record.name)
            .await?
            .context("sandbox is missing; proof rotation never creates a replacement")?;
        ensure!(
            current.id == request.sandbox,
            "sandbox identity changed; refusing proof rotation"
        );
        Ok(current)
    }

    /// Runs only while holding Store's exclusive owner lock. Errors retain the last
    /// durable step; rerun the exact request after restoring its dependency.
    pub(super) async fn rotate_proof(&mut self, request: Request) -> Result<Value> {
        let request = request.canonical()?;
        let intent = self.rotation_intent(&request)?;
        if intent.complete() {
            return Ok(rotation_receipt(&request));
        }
        ensure!(
            boot::Grant::read(&self.config.root)?.sha256 == intent.execution_sha256,
            "execution grant changed; restore this request's original grant before resuming"
        );
        self.rotation_presence(&request).await?;
        // Replayed even after activation: Studio must confirm no newer binding won.
        let activation = self.api(self.rotation_body(&request)?).await?;
        ensure!(
            activation["bindingId"] == request.request_id
                && activation["generation"] == request.generation(),
            "Studio returned a different rotation binding"
        );
        let (verify_key, principal) = boot::verifier(&activation)?;
        let record = self.store.get(&request.subject)?;
        if let Some(previous) = &record.system_principal {
            ensure!(
                previous == &principal,
                "System principal changed during proof rotation"
            );
        }
        if intent.step == Step::Prepared {
            self.store.update(&request.subject, |mut record| {
                record.binding_id = Some(request.request_id.clone());
                record.generation = Some(request.generation());
                record.verify_key = Some(verify_key);
                record.system_principal = Some(principal);
                record.execution_sha256 = Some(intent.execution_sha256.clone());
                record.execution_scope_sha256 = Some(intent.execution_scope_sha256.clone());
                record.execution_revision = intent.execution_revision.clone();
                record.proof_rotation.as_mut().expect("intent").step = Step::Activated;
                record
            })?;
        }
        let record = self.store.get(&request.subject)?.clone();
        let authority = self.authority(&request.subject)?;
        let step = record.proof_rotation.as_ref().context("intent")?.step;
        if step == Step::Activated {
            if self.rotation_presence(&request).await?.phase != placement::Phase::Stopped {
                self.placement
                    .stop(&authority, &record.name, &request.sandbox)
                    .await?;
            }
            ensure!(
                self.rotation_presence(&request).await?.phase == placement::Phase::Stopped,
                "sandbox has not stopped"
            );
            self.rotation_step(&request.subject, Step::Stopped)?;
        }
        if self
            .store
            .get(&request.subject)?
            .proof_rotation
            .as_ref()
            .unwrap()
            .step
            == Step::Stopped
        {
            placement::start(
                self.placement.as_ref(),
                &authority,
                &record.name,
                &request.sandbox,
            )
            .await?;
            ensure!(
                self.rotation_presence(&request).await?.phase == placement::Phase::Ready,
                "sandbox has not started"
            );
            self.rotation_step(&request.subject, Step::Started)?;
        }
        self.rotation_boot(&request, activation).await?;
        self.rotation_step(&request.subject, Step::Complete)?;
        self.store.record(json!({"event":"proof_rotated","subject":request.subject,"requestId":request.request_id,"generation":request.generation(),"sandboxId":request.sandbox}));
        Ok(rotation_receipt(&request))
    }

    async fn rotation_boot(&mut self, request: &Request, activation: Value) -> Result<()> {
        let started = Instant::now();
        let record = self.store.get(&request.subject)?.clone();
        let generation = request.generation();
        let (binding, ready) = if let Some(project) = request.subject.strip_prefix("workspace:") {
            (
                boot::Binding::workspace(
                    &activation,
                    project,
                    &request.sandbox,
                    &record.name,
                    generation,
                )?,
                Ready::Workspace {
                    project: project.into(),
                    sandbox: request.sandbox.clone(),
                    generation,
                    binding: request.request_id.clone(),
                    started,
                },
            )
        } else {
            (
                boot::Binding::thread(&activation, &request.sandbox, &record.name, generation)?,
                Ready::Thread {
                    thread: request.subject.clone(),
                    sandbox: request.sandbox.clone(),
                    generation,
                    binding: request.request_id.clone(),
                    started,
                },
            )
        };
        self.forward(&request.subject).await?;
        // A repeated upload is safe: the entry consumes each binding only once.
        self.boot(&request.subject, &binding, &activation).await?;
        self.start_relay(&request.subject, &request.request_id, generation)?;
        boot::healthy(&self.http, record.port, boot::READY_WITHIN).await?;
        let publication = readiness::Publication {
            record: Some(self.store.get(&request.subject)?.clone()),
            ready,
            placement: self.placement.clone(),
            http: self.http.clone(),
            identity: self.config.identity.clone(),
            system_url: self.config.system_url.clone(),
            reservation: Some(self.routes.reserve(&record.name, &request.request_id)),
        };
        match publication.run().await {
            readiness::Outcome::Published(_) => Ok(()),
            readiness::Outcome::CommandFailed(error)
            | readiness::Outcome::Rejected(error)
            | readiness::Outcome::PublishFailed(error) => Err(error),
            readiness::Outcome::StaleBinding(_) => {
                anyhow::bail!("guest does not serve the rotated binding")
            }
        }
    }
}

fn rotation_receipt(request: &Request) -> Value {
    json!({"status":"complete","subject":request.subject,"requestId":request.request_id,
        "generation":request.generation(),"bindingId":request.request_id,"sandboxId":request.sandbox,"algorithm":"ES384"})
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn proof_rotation_cli_separates_owner_options_and_rejects_unsafe_requests() {
        let args = [
            "rotate-proof",
            "--runtime",
            "/private/owner",
            "--subject",
            "workspace:ac2fc6ad-0000-4000-8000-000000000001",
            "--expected-binding",
            "ac2fc6ad-0000-4000-8000-000000000002",
            "--expected-generation",
            "7",
            "--sandbox-id",
            "existing-disk",
            "--request-id",
            "ac2fc6ad-0000-4000-8000-000000000003",
        ]
        .map(str::to_owned);
        let (request, owner) = parse(&args).unwrap();
        assert_eq!(owner, ["--runtime", "/private/owner"]);
        assert_eq!(request.unwrap().request.generation(), 8);
        let mut duplicate = args.to_vec();
        duplicate.extend([
            "--request-id".into(),
            "ac2fc6ad-0000-4000-8000-000000000004".into(),
        ]);
        assert!(parse(&duplicate).is_err());
        let mut invalid = args.to_vec();
        invalid[8] = "9223372036854775807".into();
        assert!(parse(&invalid).is_err());
    }
}
