use super::*;

const ID: &str = "0123456789abcdef0123456789abcdef";
const OTHER: &str = "fedcba9876543210fedcba9876543210";
const SCOPES: [ExecutionScope; 2] = [ExecutionScope::Process, ExecutionScope::Sandbox];

/// A library, its method and what the connection says about itself.
type Connection<'a> = (&'a str, &'a str, &'a [(&'a str, &'a str)]);

fn recipe((library, method, public): Connection, id: &str, scope: ExecutionScope) -> Value {
    let public = public
        .iter()
        .map(|(key, value)| ((*key).to_owned(), (*value).to_owned()))
        .collect();
    resolve_for_scope(library, method, id, &public, scope)
        .unwrap()
        .profile
}

fn compatible(endpoint: &str, scope: ExecutionScope) -> Value {
    recipe(
        ("openai-compatible", "api-key", &[("endpoint", endpoint)]),
        OTHER,
        scope,
    )
}

const BUILT_IN: [Connection; 12] = [
    ("openrouter", "api-key", &[]),
    ("tuara", "api-key", &[]),
    ("openai", "api-key", &[]),
    ("anthropic", "api-key", &[]),
    ("claude-code", "subscription", &[]),
    ("codex", "subscription", &[("accountId", "account-example")]),
    ("cursor", "subscription", &[]),
    (
        "gcp",
        "adc",
        &[("project", "project-example"), ("location", "global")],
    ),
    (
        "gcp",
        "adc",
        &[("project", "project-example"), ("location", "us-east5")],
    ),
    ("bedrock", "api-key", &[("region", "us-west-2")]),
    ("bedrock", "aws-credentials", &[("region", "us-west-2")]),
    (
        "azure",
        "api-key",
        &[("endpoint", "https://example.openai.azure.com/openai/v1")],
    ),
];

#[test]
fn built_in_connections_never_conflict_with_each_other() {
    for scope in SCOPES {
        for left in BUILT_IN {
            for right in BUILT_IN {
                // One sandbox holds one connection of a library.
                if left.0 == right.0 {
                    continue;
                }
                assert_eq!(
                    conflicting_host(&recipe(left, ID, scope), &recipe(right, OTHER, scope)),
                    None,
                    "{} and {}",
                    left.0,
                    right.0
                );
            }
        }
    }
}

#[test]
fn a_compatible_connection_conflicts_only_with_the_built_in_one_of_its_own_host() {
    let east = ("bedrock", "api-key", &[("region", "us-east-1")][..]);
    let global = BUILT_IN[7];
    let regional = BUILT_IN[8];
    for scope in SCOPES {
        for (endpoint, built_in, host) in [
            (
                "https://bedrock-runtime.us-west-2.amazonaws.com/openai/v1",
                BUILT_IN[9],
                Some("bedrock-runtime.us-west-2.amazonaws.com"),
            ),
            (
                "https://bedrock-runtime.us-west-2.amazonaws.com/openai/v1",
                BUILT_IN[10],
                Some("bedrock-runtime.us-west-2.amazonaws.com"),
            ),
            (
                "https://bedrock-runtime.us-west-2.amazonaws.com/openai/v1",
                east,
                None,
            ),
            (
                "https://us-east5-aiplatform.googleapis.com/v1",
                regional,
                Some("us-east5-aiplatform.googleapis.com"),
            ),
            (
                "https://us-east5-aiplatform.googleapis.com/v1",
                global,
                None,
            ),
            // Azure has the same list as an entered endpoint, so both can be used.
            (
                "https://example.openai.azure.com/openai/v1",
                BUILT_IN[11],
                None,
            ),
            ("https://models.example.com/v1", BUILT_IN[0], None),
        ] {
            let entered = compatible(endpoint, scope);
            let built_in = recipe(built_in, ID, scope);
            assert_eq!(conflicting_host(&entered, &built_in), host, "{endpoint}");
            assert_eq!(conflicting_host(&built_in, &entered), host, "{endpoint}");
        }
    }
}

/// Only the exact hosts on their own port: every other address works alone.
#[test]
fn a_host_that_a_policy_names_belongs_to_its_built_in_library() {
    for scope in SCOPES {
        for (endpoint, library) in [
            ("https://openrouter.ai/api/v1", "openrouter"),
            ("https://OpenRouter.ai:443/api/v1/", "openrouter"),
            ("https://tuara.com/router/v1", "tuara"),
            ("https://api.anthropic.com/v1", "anthropic"),
            ("https://chatgpt.com/v1", "codex"),
            ("https://api2.cursor.sh/v1", "cursor"),
            (
                "https://aiplatform.googleapis.com/v1/endpoints/openapi",
                "gcp",
            ),
        ] {
            let found = built_in_host(&compatible(endpoint, scope));
            assert_eq!(found.map(|(_, name)| name), Some(library), "{endpoint}");
            assert!(entry(library).is_some());
        }
        for endpoint in [
            "https://models.example.com/v1",
            "https://api.openai.com/v1",
            "https://openrouter.ai:8443/api/v1",
            "https://openrouter.ai.example.com/v1",
            "https://eu.openrouter.ai/api/v1",
            "https://us-east5-aiplatform.googleapis.com/v1",
            "https://bedrock-runtime.us-west-2.amazonaws.com/openai/v1",
        ] {
            assert_eq!(built_in_host(&compatible(endpoint, scope)), None);
        }
        for connection in BUILT_IN {
            assert_eq!(built_in_host(&recipe(connection, ID, scope)), None);
        }
    }
}
