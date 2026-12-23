//! The names under which OpenRouter's public list carries a model that a direct key, a
//! Bedrock region or a router names differently.

/// Claude models whose maker takes less than the list says. A call past the maker's limit is
/// refused, so a direct key and Bedrock use these; a router's own limit is the list's.
/// Source: <https://platform.claude.com/docs/en/models/overview>, "All models", read on
/// 24 December 2026. Every other Claude model in the list agrees with that table.
const MAKERS_LIMITS: [(&str, u64); 1] = [("anthropic/claude-sonnet-4.5", 200_000)];

/// The context limit the model's maker sets, where it differs from the list's.
pub(super) fn makers_limit(provider: &str, model: &str) -> Option<u64> {
    if !matches!(provider, "anthropic" | "bedrock") {
        return None;
    }
    let names = claude(model);
    MAKERS_LIMITS
        .into_iter()
        .find(|(id, _)| names.iter().any(|name| name == id))
        .map(|(_, tokens)| tokens)
}

/// The list's possible ids for an agent provider's model, the most exact first. Empty for a
/// provider the list does not cover: ChatGPT, or a person's own server.
pub(super) fn candidates(provider: &str, model: &str) -> Vec<String> {
    match provider {
        "openrouter" | "tuara" => routed(model),
        "vertex" => vec![format!("google/{model}")],
        "anthropic" | "bedrock" => claude(model),
        "openai" => openai(model),
        _ => Vec::new(),
    }
}

/// A router's own id, then the same model without its route (`:nitro`, `:free`).
fn routed(model: &str) -> Vec<String> {
    let base = model.split(':').next().unwrap_or(model);
    let listed = vec![model.to_owned(), base.to_owned()];
    match base.strip_prefix("anthropic/") {
        Some(name) => [listed, claude(name)].concat(),
        None => listed,
    }
}

/// OpenAI's own id, then the same model without the date of its snapshot (`-2026-08-07`).
fn openai(model: &str) -> Vec<String> {
    let undated = model
        .len()
        .checked_sub("-2026-08-07".len())
        .and_then(|at| model.split_at_checked(at))
        .filter(|(_, date)| is_dashed_date(date))
        .map_or(model, |(name, _)| name);
    vec![format!("openai/{model}"), format!("openai/{undated}")]
}

/// Anthropic writes `claude-sonnet-4-6` and Bedrock `eu.anthropic.claude-sonnet-4-6-v1:0`
/// for the model the list calls `anthropic/claude-sonnet-4.6`. Both can add a release date.
fn claude(model: &str) -> Vec<String> {
    let name = model
        .split_once("anthropic.")
        .map_or(model, |(_, name)| name);
    let base = name.split(':').next().unwrap_or(name);
    let base = without_suffix(base, |suffix| {
        suffix.strip_prefix('v').is_some_and(is_number)
    });
    let base = without_suffix(base, |suffix| {
        suffix == "latest" || (suffix.len() == 8 && is_number(suffix))
    });
    vec![
        format!("anthropic/{name}"),
        format!("anthropic/{}", dotted(base)),
    ]
}

fn without_suffix(name: &str, drop: impl Fn(&str) -> bool) -> &str {
    match name.rsplit_once('-') {
        Some((rest, suffix)) if drop(suffix) => rest,
        _ => name,
    }
}

/// Joins the two numbers of a version with a dot: `claude-sonnet-4-6` to `claude-sonnet-4.6`.
fn dotted(name: &str) -> String {
    let version = |part: &str| part.len() <= 2 && is_number(part);
    let mut previous = "";
    name.split('-').fold(String::new(), |joined, part| {
        let separator = match (joined.is_empty(), version(previous) && version(part)) {
            (true, _) => "",
            (false, true) => ".",
            (false, false) => "-",
        };
        previous = part;
        format!("{joined}{separator}{part}")
    })
}

fn is_number(text: &str) -> bool {
    !text.is_empty() && text.bytes().all(|byte| byte.is_ascii_digit())
}

fn is_dashed_date(text: &str) -> bool {
    text.bytes().enumerate().all(|(at, byte)| match at {
        0 | 5 | 8 => byte == b'-',
        _ => byte.is_ascii_digit(),
    })
}

#[cfg(test)]
#[path = "advertised_names_tests.rs"]
mod tests;
