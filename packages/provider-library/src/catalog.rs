use serde::Serialize;

#[derive(Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Field {
    pub id: &'static str,
    pub label: &'static str,
    pub secret: bool,
    pub multiline: bool,
    pub required: bool,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub choices: Vec<Choice>,
    pub default_value: &'static str,
}
#[derive(Clone, Serialize)]
pub struct Choice {
    pub value: &'static str,
    pub label: &'static str,
}
#[derive(Clone, Serialize)]
pub struct Method {
    pub id: &'static str,
    pub name: &'static str,
    pub instruction: &'static str,
    pub fields: Vec<Field>,
    pub flow: &'static str,
}
#[derive(Clone, Serialize)]
pub struct Entry {
    pub id: &'static str,
    pub name: &'static str,
    pub category: &'static str,
    pub capability: &'static str,
    pub slot: &'static str,
    pub methods: Vec<Method>,
}
fn field(id: &'static str, label: &'static str, secret: bool) -> Field {
    Field {
        id,
        label,
        secret,
        multiline: false,
        required: true,
        default_value: "",
        choices: vec![],
    }
}
fn json(id: &'static str, label: &'static str) -> Field {
    Field {
        multiline: true,
        ..field(id, label, true)
    }
}
fn region() -> Field {
    Field {
        default_value: "us-east-1",
        ..field("region", "Region", false)
    }
}
fn method(
    id: &'static str,
    name: &'static str,
    instruction: &'static str,
    fields: Vec<Field>,
) -> Method {
    Method {
        id,
        name,
        instruction,
        fields,
        flow: "credentials",
    }
}
fn sign_in(id: &'static str, fields: Vec<Field>) -> Method {
    Method {
        flow: "oauth",
        ..method(id, "Sign in", "", fields)
    }
}
fn api(id: &'static str, name: &'static str, slot: &'static str) -> Entry {
    Entry {
        id,
        name,
        category: "API",
        capability: "inference",
        slot,
        methods: vec![method(
            "api-key",
            "API key",
            "",
            vec![field("apiKey", "API key", true)],
        )],
    }
}
pub fn catalog() -> Vec<Entry> {
    let mut entries = vec![
        Entry {
            id: "claude-code",
            name: "Claude",
            category: "Subscription",
            capability: "inference",
            slot: "claude-code",
            methods: vec![sign_in("subscription", vec![field("token", "Token", true)])],
        },
        Entry {
            id: "codex",
            name: "Codex",
            category: "Subscription",
            capability: "inference",
            slot: "codex",
            methods: vec![sign_in(
                "subscription",
                vec![json("authJson", "Codex auth.json")],
            )],
        },
        Entry {
            id: "cursor",
            name: "Cursor",
            category: "Subscription",
            capability: "inference",
            slot: "cursor",
            methods: vec![sign_in(
                "subscription",
                vec![field("apiKey", "API key", true)],
            )],
        },
        api("openrouter", "OpenRouter", "openrouter"),
        api("tuara", "Tuara", "tuara"),
        api("openai", "OpenAI API Platform", "openai"),
        api("anthropic", "Claude API Platform", "anthropic"),
    ];
    if let Some(openrouter) = entries.iter_mut().find(|entry| entry.id == "openrouter") {
        openrouter
            .methods
            .insert(0, sign_in("oauth", vec![field("apiKey", "API key", true)]));
    }
    entries.extend([
        Entry { id: "bedrock", name: "Amazon Bedrock", category: "Cloud", capability: "inference", slot: "bedrock", methods: vec![
            method("api-key", "API key", "", vec![field("apiKey", "API key", true), region()]),
            method("aws-credentials", "AWS credentials", "", vec![field("accessKeyId", "Access key ID", true), field("secretAccessKey", "Secret access key", true), Field { required: false, ..field("sessionToken", "Session token", true) }, region()]),
        ] },
        Entry { id: "gcp", name: "GCP Agent Platform", category: "Cloud", capability: "inference", slot: "gcp", methods: vec![
            method("service-account", "Service account", "", vec![json("credentialsJson", "Service account JSON"), Field { default_value: "global", ..field("location", "Location", false) }]),
            method("adc", "Application default credentials", "Use the application_default_credentials.json created by gcloud auth application-default login.", vec![json("credentialsJson", "Credentials JSON"), field("project", "Project", false), Field { default_value: "global", ..field("location", "Location", false) }]),
        ] },
        Entry { id: "azure", name: "Azure AI Foundry", category: "Cloud", capability: "inference", slot: "azure", methods: vec![method("api-key", "API key", "", vec![field("endpoint", "Endpoint", false), field("apiKey", "API key", true)])] },
        Entry { id: "openai-compatible", name: "OpenAI-compatible", category: "API", capability: "inference", slot: "openai", methods: vec![method("api-key", "API key", "Choose the API your server supports. Leave Models empty to discover them from the endpoint.", vec![field("endpoint", "Base URL", false), field("apiKey", "API key", true), Field { default_value: "chat", choices: vec![Choice { value: "chat", label: "Chat Completions" }, Choice { value: "responses", label: "Responses" }], ..field("transport", "API", false) }, Field { required: false, ..field("models", "Models (comma-separated)", false) }])] },
    ]);
    entries
}
pub fn entry(id: &str) -> Option<Entry> {
    catalog().into_iter().find(|entry| entry.id == id)
}
