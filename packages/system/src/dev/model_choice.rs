//! What a slot's previous start ran on. Studio keeps a model chosen in its first-run setup
//! as the instance Default, and a saved choice (the instance's, or with the broker a
//! person's own) outranks the installation model. Studio refuses a saved choice the broker
//! cannot carry (an OpenAI-compatible server or a Codex sign-in, say), so a slot that first
//! ran without an installation model and now starts on Bedrock or OpenRouter would leave
//! Chief on that choice. The start says so and how to switch.
use super::model_broker::ModelPath;
use super::secrets::private_file;
use std::{fs, path::Path};

/// The file under the slot's state directory that records the last start's provider.
pub const FILE: &str = "model-provider";
const NONE: &str = "none";

fn name(model: Option<&ModelPath>) -> &'static str {
    model.map_or(NONE, |path| path.agent_model().0)
}

fn label(name: &str) -> &str {
    match name {
        "bedrock" => "Bedrock",
        "openrouter" => "OpenRouter",
        other => other,
    }
}

/// The banner line for a start on `current` after one on `previous`, if any.
fn notice(previous: Option<&str>, current: &str) -> Option<String> {
    if previous != Some(NONE) || current == NONE {
        return None;
    }
    let provider = label(current);
    Some(format!(
        "This slot last started without an installation model. A model chosen in Studio \
         then stays Chief's Default and outranks {provider}: to run Chief on {provider}, set \
         Default to \"Use installation default\" in the instance's Settings > Inference > \
         Models, and to \"Use instance default\" in your personal Inference settings."
    ))
}

/// Records this start's provider in `path` and returns the notice for a change that keeps
/// a saved Studio choice ahead of the new installation model. A record that cannot be read
/// or written only loses the notice; it never stops the start.
pub fn remember(path: &Path, model: Option<&ModelPath>) -> Option<String> {
    let current = name(model);
    let previous = fs::read_to_string(path).ok();
    if let Err(error) = private_file(path, current.as_bytes()) {
        eprintln!("warning: could not record this start's model provider: {error:#}");
    }
    notice(previous.as_deref().map(str::trim), current)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::dev::model_broker::BedrockConfig;

    #[test]
    fn only_a_start_with_a_model_after_one_without_names_the_saved_choice() {
        let bedrock = notice(Some("none"), "bedrock").expect("none then Bedrock");
        assert!(bedrock.contains("outranks Bedrock"), "{bedrock}");
        assert!(bedrock.contains("Use installation default"), "{bedrock}");
        assert!(bedrock.contains("Use instance default"), "{bedrock}");
        assert!(notice(Some("none"), "openrouter").is_some_and(|n| n.contains("OpenRouter")));
        for (previous, current) in [
            (None, "bedrock"),
            (None, "none"),
            (Some("bedrock"), "bedrock"),
            (Some("bedrock"), "none"),
            (Some("openrouter"), "bedrock"),
            (Some("none"), "none"),
        ] {
            assert_eq!(
                notice(previous, current),
                None,
                "{previous:?} then {current}"
            );
        }
    }

    #[test]
    fn each_start_records_its_provider_for_the_next() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join(FILE);
        let bedrock = ModelPath::Bedrock(BedrockConfig {
            region: "us-west-2".into(),
            model_id: "model".into(),
        });
        assert_eq!(
            remember(&path, None),
            None,
            "a first start has nothing to compare"
        );
        assert_eq!(fs::read_to_string(&path).unwrap(), "none");
        assert!(remember(&path, Some(&bedrock)).is_some());
        assert_eq!(fs::read_to_string(&path).unwrap(), "bedrock");
        assert_eq!(remember(&path, Some(&bedrock)), None);
        assert_eq!(remember(&path, Some(&ModelPath::OpenRouter)), None);
    }
}
