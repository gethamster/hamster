use super::*;
use serde_json::{Value as Json, json};
use system_provider_library::{Resolved, wire};

const ID: &str = "0123456789abcdef0123456789abcdef";
const WORKSPACE: &str = "library-test";
const REQUEST_ID: &str = "00000000-0000-4000-8000-000000000001";

fn recipe(library: &str, method: &str) -> Resolved {
    system_provider_library::resolve(library, method, ID, &BTreeMap::new())
        .expect("valid library fixture")
}

fn request(method: &str, body: Json, caller: Caller) -> anyhow::Result<Operation> {
    request_for_scope(method, body, caller, Default::default())
}

fn request_for_scope(
    method: &str,
    mut body: Json,
    caller: Caller,
    scope: system_provider_library::ExecutionScope,
) -> anyhow::Result<Operation> {
    body["workspaceScope"] = json!({"workspace": WORKSPACE});
    let bytes = wire::encode(&format!("{method}Request"), &body).map_err(anyhow::Error::msg)?;
    Policy::for_caller(
        method,
        WORKSPACE,
        caller,
        None,
        OwnerRules {
            provider_execution_scope: scope,
            ..Default::default()
        },
    )?
    .accept(&bytes)
}

fn import(profile: Json) -> anyhow::Result<Operation> {
    request(
        "ImportProviderProfiles",
        json!({"profiles": [{"profile": profile}], "requestId": REQUEST_ID}),
        Caller::Studio,
    )
}

fn provider() -> Json {
    let resolved = recipe("openrouter", "api-key");
    json!({
        "provider": {
            "metadata": {"name": connection_name(ID)},
            "type": profile_name(ID),
            "profileWorkspace": WORKSPACE,
            "config": resolved.config,
            "credentials": {"OPENROUTER_API_KEY": "synthetic-test-key"}
        },
        "requestId": REQUEST_ID
    })
}

#[test]
fn openrouter_recipe_and_provider_are_bound_to_the_connection() {
    for operation in [
        import(recipe("openrouter", "api-key").profile).expect("exact profile accepted"),
        request("CreateProvider", provider(), Caller::Studio).expect("provider accepted"),
    ] {
        assert_eq!(operation.action, "credential");
        assert_eq!(operation.sandbox_ref, connection_name(ID));
        assert!(operation.providers.is_empty());
    }
    let mut update = provider();
    update["provider"]["type"] = json!("");
    assert!(request("UpdateProvider", update, Caller::Studio).is_ok());

    let mut wrong_profile = provider();
    wrong_profile["provider"]["type"] = json!("system-profile-ffffffffffffffffffffffffffffffff");
    assert!(request("CreateProvider", wrong_profile, Caller::Studio).is_err());
    let mut wrong_workspace = provider();
    wrong_workspace["provider"]["profileWorkspace"] = json!("other-workspace");
    assert!(request("CreateProvider", wrong_workspace, Caller::Studio).is_err());
}

#[test]
fn imported_profiles_cannot_widen_the_library_endpoint_or_binary() {
    let profile = recipe("openrouter", "api-key").profile;
    let mut endpoint = profile.clone();
    endpoint["endpoints"][0]["host"] = json!("attacker.example");
    let mut binary = profile.clone();
    binary["binaries"][0]["path"] = json!("/**");
    let mut extra_endpoint = profile;
    extra_endpoint["endpoints"]
        .as_array_mut()
        .expect("endpoint fixture")
        .push(json!({"host": "attacker.example", "port": 443, "protocol": "rest", "access": 2, "enforcement": 1}));
    for changed in [endpoint, binary, extra_endpoint] {
        assert!(import(changed).is_err());
    }
}

#[test]
fn execution_scope_is_selected_only_by_trusted_access_configuration() {
    use system_provider_library::ExecutionScope;
    let process = recipe("openrouter", "api-key");
    let sandbox = system_provider_library::resolve_for_scope(
        "openrouter",
        "api-key",
        ID,
        &BTreeMap::new(),
        ExecutionScope::Sandbox,
    )
    .expect("sandbox recipe");
    let import = |profile: Json, scope| {
        request_for_scope(
            "ImportProviderProfiles",
            json!({"profiles":[{"profile":profile}],"requestId":REQUEST_ID}),
            Caller::Studio,
            scope,
        )
    };
    assert!(import(process.profile.clone(), ExecutionScope::Sandbox).is_err());
    assert!(import(sandbox.profile.clone(), ExecutionScope::Process).is_err());
    assert!(import(sandbox.profile, ExecutionScope::Sandbox).is_ok());
    let mut sandbox_provider = provider();
    sandbox_provider["provider"]["config"] = json!(sandbox.config);
    assert!(
        request_for_scope(
            "CreateProvider",
            sandbox_provider.clone(),
            Caller::Studio,
            ExecutionScope::Sandbox
        )
        .is_ok()
    );
    assert!(
        request_for_scope(
            "CreateProvider",
            sandbox_provider,
            Caller::Studio,
            ExecutionScope::Process
        )
        .is_err()
    );
    assert!(
        request_for_scope(
            "CreateProvider",
            provider(),
            Caller::Studio,
            ExecutionScope::Sandbox
        )
        .is_err()
    );
}

#[test]
fn provider_cannot_add_credentials_or_change_public_configuration() {
    let mut credentials = provider();
    credentials["provider"]["credentials"]["OTHER_API_KEY"] = json!("synthetic-extra-key");
    let mut config = provider();
    config["provider"]["config"]["OPENROUTER_BASE_URL"] = json!("https://attacker.example");
    for changed in [credentials, config] {
        assert!(request("CreateProvider", changed, Caller::Studio).is_err());
    }
}

fn cursor_refresh() -> Json {
    json!({
        "provider": connection_name(ID),
        "credentialKey": "CURSOR_AUTH_TOKEN",
        "strategy": 7,
        "material": {"api_key": "synthetic-cursor-key"},
        "secretMaterialKeys": ["api_key"],
        "requestId": REQUEST_ID
    })
}

#[test]
fn cursor_exchange_accepts_only_the_bounded_secret_material() {
    assert!(import(recipe("cursor", "subscription").profile).is_ok());
    let operation = request("ConfigureProviderRefresh", cursor_refresh(), Caller::Studio)
        .expect("bounded Cursor exchange accepted");
    assert_eq!(operation.sandbox_ref, connection_name(ID));
    assert_eq!(operation.action, "credential");

    let mut strategy = cursor_refresh();
    strategy["strategy"] = json!(3);
    let mut extra = cursor_refresh();
    extra["material"]["token_url"] = json!("https://attacker.example/token");
    let mut oversized = cursor_refresh();
    oversized["material"]["api_key"] = json!("x".repeat(65_537));
    let mut empty = cursor_refresh();
    empty["material"]["api_key"] = json!("");
    let mut public = cursor_refresh();
    public["secretMaterialKeys"] = json!([]);
    let mut wrong_credential = cursor_refresh();
    wrong_credential["credentialKey"] = json!("CODEX_ACCESS_TOKEN");
    for changed in [strategy, extra, oversized, empty, public, wrong_credential] {
        assert!(request("ConfigureProviderRefresh", changed, Caller::Studio).is_err());
    }
    for method in ["RotateProviderCredential", "GetProviderRefreshStatus"] {
        let body = json!({
            "provider": connection_name(ID),
            "credentialKey": "CURSOR_AUTH_TOKEN"
        });
        assert!(request(method, body, Caller::Studio).is_ok());
    }
}

#[test]
fn owner_attachment_operations_forward_only_scoped_provider_names() {
    for (method, action) in [
        ("AttachSandboxProvider", "attach_provider"),
        ("DetachSandboxProvider", "detach_provider"),
    ] {
        let body = json!({
            "sandbox": "tm-0123456789ab",
            "provider": connection_name(ID),
            "requestId": REQUEST_ID
        });
        let operation = request(method, body.clone(), Caller::Owner).expect("owner operation");
        assert_eq!(operation.action, action);
        assert_eq!(operation.sandbox_ref, "tm-0123456789ab");
        assert_eq!(operation.providers, [connection_name(ID)]);
        assert!(request(method, body.clone(), Caller::Studio).is_err());
        assert!(request(method, body.clone(), Caller::Runtime).is_err());
        let mut arbitrary = body;
        arbitrary["provider"] = json!("unregistered-provider");
        assert!(request(method, arbitrary, Caller::Owner).is_err());
    }
}

#[test]
fn codex_profile_upgrade_is_versioned_and_cannot_widen_permissions() {
    let profile = system_provider_library::resolve(
        "codex",
        "subscription",
        ID,
        &[("accountId".into(), "account-example".into())].into(),
    )
    .expect("Codex fixture profile resolves")
    .profile;
    let update = |profile: Json, version: u64| {
        request(
            "UpdateProviderProfiles",
            json!({"id":profile_name(ID),"expectedResourceVersion":version,
            "profile":{"profile":profile},"requestId":REQUEST_ID}),
            Caller::Studio,
        )
    };
    assert!(update(profile.clone(), 1).is_ok());
    assert!(update(profile.clone(), 0).is_err());
    let mut widened = profile;
    widened["binaries"][0]["path"] = json!("/**");
    assert!(update(widened, 1).is_err());
    // A fixed-host model recipe updates in place; a configured endpoint does not.
    assert!(update(recipe("openrouter", "api-key").profile, 1).is_ok());
    let configured = system_provider_library::resolve(
        "openai-compatible",
        "api-key",
        ID,
        &[("endpoint".into(), "https://models.example.com/v1".into())].into(),
    )
    .expect("configured endpoint fixture resolves")
    .profile;
    assert!(update(configured, 1).is_err());
}

/// The sandbox scope is the Kata runtime, whose driver refuses an inspected
/// endpoint with the scan opt-out. Its Codex recipe is unchanged, so no in-place
/// update exists there.
#[test]
fn codex_profile_keeps_the_scan_and_has_no_upgrade_in_the_sandbox_scope() {
    use system_provider_library::ExecutionScope;
    let public = [("accountId".into(), "account-example".into())].into();
    let resolve = |scope| {
        system_provider_library::resolve_for_scope("codex", "subscription", ID, &public, scope)
            .expect("Codex fixture profile resolves")
            .profile
    };
    let update = |profile: Json, scope| {
        request_for_scope(
            "UpdateProviderProfiles",
            json!({"id":profile_name(ID),"expectedResourceVersion":1,
            "profile":{"profile":profile},"requestId":REQUEST_ID}),
            Caller::Studio,
            scope,
        )
    };
    let sandbox = resolve(ExecutionScope::Sandbox);
    assert!(
        sandbox["endpoints"][0]
            .get("allowUninspectedCredentials")
            .is_none()
    );
    assert!(update(sandbox, ExecutionScope::Sandbox).is_err());
    let process = resolve(ExecutionScope::Process);
    assert_eq!(process["endpoints"][0]["allowUninspectedCredentials"], true);
    assert!(update(process.clone(), ExecutionScope::Process).is_ok());
    assert!(update(process, ExecutionScope::Sandbox).is_err());
}

#[test]
fn our_git_profile_upgrade_retains_the_exact_repository_rules() {
    use system_provider_library::ExecutionScope;
    let public = [(
        "remote".into(),
        "https://git.example.test/team/app.git".into(),
    )]
    .into();
    for scope in [ExecutionScope::Process, ExecutionScope::Sandbox] {
        let profile =
            system_provider_library::resolve_for_scope("our-git", "token", ID, &public, scope)
                .expect("provider request")
                .profile;
        let update = |profile: Json| {
            request_for_scope(
                "UpdateProviderProfiles",
                json!({"id":profile_name(ID),"expectedResourceVersion":1,
                "profile":{"profile":profile},"requestId":REQUEST_ID}),
                Caller::Studio,
                scope,
            )
        };
        assert_eq!(
            update(profile.clone())
                .expect("profile update")
                .our_git_profile_config,
            Some(json!(public))
        );
        let mut widened = profile.clone();
        widened["endpoints"][0]["rules"][0]["allow"]["path"] = json!("/**");
        assert!(update(widened).is_err());
        let mut wrong_alias = profile;
        wrong_alias["credentials"][0]["envVars"] = json!(["OUR_GIT_TOKEN"]);
        assert!(update(wrong_alias).is_err());
    }
}

/// A second connection to a repository names it, and its credential has that repository's
/// variable. Every other variable stays refused.
#[test]
fn an_our_git_connection_can_name_its_repository() {
    use system_provider_library::ExecutionScope;
    const REPOSITORY: &str = "fedcba9876543210fedcba9876543210";
    let public = [
        (
            "remote".into(),
            "https://git.example.test/team/app.git".into(),
        ),
        ("repository".into(), REPOSITORY.into()),
    ]
    .into();
    for scope in [ExecutionScope::Process, ExecutionScope::Sandbox] {
        let resolved =
            system_provider_library::resolve_for_scope("our-git", "token", ID, &public, scope)
                .expect("a connection that names its repository resolves");
        let import = |profile: Json| {
            request_for_scope(
                "ImportProviderProfiles",
                json!({"profiles":[{"profile":profile}],"requestId":REQUEST_ID}),
                Caller::Studio,
                scope,
            )
        };
        let operation = import(resolved.profile.clone()).expect("exact profile accepted");
        assert_eq!(operation.sandbox_ref, connection_name(ID));
        let mut unnamed = resolved.profile.clone();
        unnamed["credentials"][0]["envVars"] =
            json!([format!("OUR_GIT_TOKEN_{ID}"), "OUR_GIT_TOKEN"]);
        assert!(import(unnamed).is_err());

        let create = |variable: String| {
            request_for_scope(
                "CreateProvider",
                json!({
                    "provider": {
                        "metadata": {"name": connection_name(ID)},
                        "type": profile_name(ID),
                        "profileWorkspace": WORKSPACE,
                        "config": resolved.config,
                        "credentials": {variable: "synthetic"}
                    },
                    "requestId": REQUEST_ID
                }),
                Caller::Studio,
                scope,
            )
        };
        let operation = create(format!("OUR_GIT_TOKEN_{REPOSITORY}")).expect("provider accepted");
        assert_eq!(operation.sandbox_ref, connection_name(ID));
        assert!(create(format!("OUR_GIT_TOKEN_{ID}")).is_err());
        assert!(create("OUR_GIT_TOKEN".into()).is_err());
    }
}

#[test]
fn owner_reads_provider_installation_without_provider_secrets() {
    let body = json!({"sandbox":"tm-0123456789ab","provider":connection_name(ID)});
    let operation = request("GetSandboxProviderStatus", body.clone(), Caller::Owner)
        .expect("owner can read provider readiness");
    assert_eq!(operation.action, "read");
    assert_eq!(operation.sandbox_ref, "tm-0123456789ab");
    assert!(request("GetSandboxProviderStatus", body.clone(), Caller::Runtime).is_err());
    let mut retargeted = body;
    retargeted["receiptId"] = json!(REQUEST_ID);
    assert!(request("GetSandboxProviderStatus", retargeted, Caller::Owner).is_err());
}

/// Operators import the fixed profiles into every gateway; Studio writes providers of
/// those types (a secret on the primary, a relay reference on the normal gateway) but
/// never reads or imports the profiles themselves.
#[test]
fn studio_writes_fixed_profile_providers_but_never_reads_or_imports_their_profiles() {
    for value in ["synthetic-github-token", "openshell:shared-credential"] {
        let body = json!({
            "provider": {
                "metadata": {"name": "github-user-0123456789ab"},
                "type": "github-user",
                "profileWorkspace": WORKSPACE,
                "credentials": {"GITHUB_USER_TOKEN": value}
            },
            "requestId": REQUEST_ID
        });
        request("CreateProvider", body, Caller::Studio).expect("fixed-profile provider write");
    }
    for id in ["github-user", "github-installation", "claude-subscription"] {
        assert!(request("GetProviderProfile", json!({"id": id}), Caller::Studio).is_err());
        assert!(import(json!({"id": id, "displayName": id})).is_err());
    }
}

/// A model server on the installation's own computer is a local or standalone choice.
/// A hosted tenant refuses it at both the profile and the provider that uses it.
#[test]
fn a_loopback_model_endpoint_is_accepted_only_off_hosted_installations() {
    use system_provider_library::{EndpointReach, ExecutionScope};
    let public: BTreeMap<String, String> =
        [("endpoint".into(), "http://127.0.0.1:11434/v1".into())].into();
    assert!(
        system_provider_library::resolve("openai-compatible", "api-key", ID, &public).is_err(),
        "the default reach is public"
    );
    let local = system_provider_library::resolve_for_reach(
        "openai-compatible",
        "api-key",
        ID,
        &public,
        ExecutionScope::Process,
        EndpointReach::Host,
    )
    .expect("a loopback endpoint resolves where the host is reachable");
    assert_eq!(
        local.profile["endpoints"][0]["host"],
        system_provider_library::HOST_ALIAS
    );
    assert_eq!(local.profile["endpoints"][0]["port"], 11434);
    assert!(local.profile["endpoints"][0].get("allowedIps").is_none());
    assert_eq!(
        local.config["OPENAI_BASE_URL"],
        "http://host.openshell.internal:11434/v1"
    );
    let send = |method: &str, body: Json, reach: EndpointReach| {
        let mut body = body;
        body["workspaceScope"] = json!({"workspace": WORKSPACE});
        let bytes = wire::encode(&format!("{method}Request"), &body).map_err(anyhow::Error::msg)?;
        Policy::for_caller(
            method,
            WORKSPACE,
            Caller::Studio,
            None,
            OwnerRules {
                endpoint_reach: reach,
                ..Default::default()
            },
        )?
        .accept(&bytes)
    };
    let profile = json!({"profiles": [{"profile": local.profile}], "requestId": REQUEST_ID});
    let provider = json!({
        "provider": {
            "metadata": {"name": connection_name(ID)},
            "type": profile_name(ID),
            "profileWorkspace": WORKSPACE,
            "config": local.config,
            "credentials": {"OPENAI_API_KEY": "synthetic-test-key"}
        },
        "requestId": REQUEST_ID
    });
    for reach in [EndpointReach::Host, EndpointReach::Public] {
        let hosted = reach == EndpointReach::Public;
        assert_eq!(
            send("ImportProviderProfiles", profile.clone(), reach).is_err(),
            hosted,
            "profile, hosted: {hosted}"
        );
        assert_eq!(
            send("CreateProvider", provider.clone(), reach).is_err(),
            hosted,
            "provider, hosted: {hosted}"
        );
    }
}

/// OpenShell starts no sandbox when two rules for one host differ in their address list. Studio
/// refuses a compatible connection to exactly the model hosts that a shipped policy names.
#[test]
fn the_shipped_policies_name_each_policy_model_host_without_an_address_list() {
    use std::collections::BTreeSet;
    use system_sandbox_placement_policy::SandboxPolicy;
    let named = |policy: &str| -> BTreeSet<String> {
        let policy = SandboxPolicy::parse(policy).expect("shipped policy");
        let models = [
            "tuara",
            "openrouter",
            "google_vertex",
            "claude_code",
            "codex",
            "cursor",
        ];
        policy
            .network_policies
            .values()
            .filter(|rule| models.contains(&rule.name.as_str()))
            .flat_map(|rule| &rule.endpoints)
            .map(|endpoint| {
                assert_eq!(endpoint.port, 443, "{}", endpoint.host);
                assert!(endpoint.allowed_ips.is_empty(), "{}", endpoint.host);
                endpoint.host.clone()
            })
            .collect()
    };
    let team = named(include_str!(
        "../../../../apps/studio/server/examples/team-workspace/policy.yaml"
    ));
    let thread = named(include_str!(
        "../../../../apps/studio/server/examples/thread-minion/policy.yaml"
    ));
    let hosts: BTreeSet<String> = system_provider_library::POLICY_MODEL_HOSTS
        .iter()
        .map(|(host, _)| (*host).to_owned())
        .collect();
    assert_eq!(thread, hosts);
    assert!(team.is_subset(&hosts));
    for host in hosts {
        let public = [("endpoint".to_owned(), format!("https://{host}/v1"))].into();
        let profile = system_provider_library::resolve("openai-compatible", "api-key", ID, &public)
            .expect("compatible recipe")
            .profile;
        assert!(profile["endpoints"][0]["allowedIps"].is_array(), "{host}");
        assert!(system_provider_library::built_in_host(&profile).is_some());
        // An older Studio can still save it, and a stored one keeps its key and its rule.
        import(profile).expect("sandbox access accepts the rule");
    }
}
