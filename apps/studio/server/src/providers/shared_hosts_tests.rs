use super::*;

const WEST: &str = "bedrock-runtime.us-west-2.amazonaws.com";
const VERTEX: &str = "us-east5-aiplatform.googleapis.com";
const LABEL: &str = "Saved first";

fn profile(library: &str, public: &[(&str, &str)]) -> Value {
    let method = match library {
        "claude-code" => "subscription",
        "gcp" => "adc",
        _ => "api-key",
    };
    let public = public
        .iter()
        .map(|(key, value)| ((*key).to_owned(), (*value).to_owned()))
        .collect();
    let id = Uuid::new_v4().simple().to_string();
    system_provider_library::resolve(library, method, &id, &public)
        .unwrap()
        .profile
}

fn compatible(host: &str) -> Value {
    let endpoint = format!("https://{host}/v1");
    profile("openai-compatible", &[("endpoint", &endpoint)])
}

fn bedrock() -> Value {
    profile("bedrock", &[("region", "us-west-2")])
}

fn vertex() -> Value {
    let public = [("project", "project-example"), ("location", "us-east5")];
    profile("gcp", &public)
}

fn slot(library: &str) -> &'static str {
    entry(library).unwrap().slot
}

fn library(profile: &Value) -> &str {
    profile["annotations"]["system.library"].as_str().unwrap()
}

fn held(owner: Option<Uuid>, profile: Value) -> Held {
    Held {
        owner,
        slot: slot(library(&profile)).to_owned(),
        library: library(&profile).to_owned(),
        label: LABEL.to_owned(),
        profile,
    }
}

/// What a person reads when `actor` saves `profile` for `scope`, or `None` when it is saved.
fn answer(profile: &Value, scope: &str, held: &[Held], actor: Uuid) -> Option<String> {
    let candidate = Candidate {
        library: library(profile),
        slot: slot(library(profile)),
        scope,
        profile,
    };
    conflict(&candidate, held, actor).map(|refusal| message(&refusal, &candidate, true))
}

#[test]
fn a_host_of_the_shipped_policies_is_refused_alone_and_names_its_provider() {
    let me = Uuid::new_v4();
    for (host, provider) in [
        ("openrouter.ai", "OpenRouter"),
        ("tuara.com", "Tuara"),
        ("api.anthropic.com", "Claude API Platform"),
        ("chatgpt.com", "Codex"),
        ("api2.cursor.sh", "Cursor"),
        ("aiplatform.googleapis.com", "GCP Agent Platform"),
    ] {
        for scope in ["personal", "instance"] {
            assert_eq!(
                answer(&compatible(host), scope, &[], me).unwrap(),
                format!(
                    "{host} has its own provider. Choose {provider} in the provider library instead."
                )
            );
        }
    }
    for host in [WEST, VERTEX, "models.example.com", "api.openai.com"] {
        assert_eq!(answer(&compatible(host), "instance", &[], me), None);
    }
}

#[test]
fn bedrock_and_vertex_are_refused_only_beside_a_rule_for_the_same_host() {
    let me = Uuid::new_v4();
    for (built_in, host, provider) in [
        (bedrock as fn() -> Value, WEST, "Amazon Bedrock"),
        (vertex as fn() -> Value, VERTEX, "GCP Agent Platform"),
    ] {
        for owner in [None, Some(me)] {
            for scope in ["personal", "instance"] {
                let saved = [held(owner, built_in())];
                assert_eq!(
                    answer(&compatible(host), scope, &saved, me).unwrap(),
                    format!(
                        "\u{201c}{LABEL}\u{201d} ({provider}) in your provider list already uses {host}. Use that connection instead."
                    )
                );
                assert_eq!(
                    answer(&compatible("models.example.com"), scope, &saved, me),
                    None
                );
                // The other order.
                let saved = [held(owner, compatible(host))];
                assert_eq!(
                    answer(&built_in(), scope, &saved, me).unwrap(),
                    format!(
                        "\u{201c}{LABEL}\u{201d} in your provider list already uses {host}. Disconnect it, then connect {provider}."
                    )
                );
            }
        }
    }
    let east = [held(
        None,
        compatible("bedrock-runtime.us-east-1.amazonaws.com"),
    )];
    assert_eq!(answer(&bedrock(), "instance", &east, me), None);
}

#[test]
fn a_member_who_cannot_disconnect_is_sent_to_an_administrator() {
    let profile = bedrock();
    let candidate = Candidate {
        library: "bedrock",
        slot: "bedrock",
        scope: "personal",
        profile: &profile,
    };
    let saved = [held(None, compatible(WEST))];
    let refusal = conflict(&candidate, &saved, Uuid::new_v4()).unwrap();
    assert!(
        message(&refusal, &candidate, false)
            .ends_with("Ask an administrator to disconnect it, then connect Amazon Bedrock.")
    );
}

#[test]
fn another_persons_connection_counts_only_for_the_whole_instance_and_is_not_named() {
    let (me, other) = (Uuid::new_v4(), Uuid::new_v4());
    let saved = [held(Some(other), compatible(WEST))];
    // My own connection never enters another person's sandbox.
    assert_eq!(answer(&bedrock(), "personal", &saved, me), None);
    let text = answer(&bedrock(), "instance", &saved, me).unwrap();
    assert!(text.contains(WEST) && !text.contains(LABEL), "{text}");

    // That person's threads do not start today, so the instance's save changes nothing.
    let saved = [held(Some(other), compatible("openrouter.ai"))];
    let openrouter = profile("openrouter", &[]);
    assert_eq!(answer(&openrouter, "instance", &saved, me), None);
    let saved = [held(Some(me), compatible("openrouter.ai"))];
    assert!(answer(&openrouter, "instance", &saved, me).is_some());
}

#[test]
fn a_persons_own_connection_replaces_the_instances_of_the_same_kind() {
    let me = Uuid::new_v4();
    // My threads hold my server and not the instance's, so my Bedrock meets no rule of it.
    let saved = [
        held(None, compatible(WEST)),
        held(Some(me), compatible("models.example.com")),
    ];
    assert_eq!(answer(&bedrock(), "personal", &saved, me), None);
    // Chief and shared threads hold the instance's.
    assert!(answer(&bedrock(), "instance", &saved, me).is_some());

    // The instance's new server is not in my sandboxes, because I have my own.
    let saved = [
        held(Some(me), bedrock()),
        held(Some(me), compatible("models.example.com")),
    ];
    assert_eq!(answer(&compatible(WEST), "instance", &saved, me), None);
    // Saving it as my own replaces my server and meets my Bedrock.
    assert!(answer(&compatible(WEST), "personal", &saved, me).is_some());
}

#[test]
fn connections_of_the_built_in_providers_are_never_refused() {
    let me = Uuid::new_v4();
    let all = || {
        [
            profile("openrouter", &[]),
            profile("tuara", &[]),
            profile("openai", &[]),
            profile("anthropic", &[]),
            profile("claude-code", &[]),
            bedrock(),
            vertex(),
        ]
    };
    let saved: Vec<Held> = all().map(|item| held(None, item)).into();
    for candidate in all() {
        assert_eq!(answer(&candidate, "instance", &saved, me), None);
    }
}
