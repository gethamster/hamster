//! The Codex models endpoint and the CLI cache share this picker format.
//! Discard instructions and all other provider fields before crossing services.
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::HashSet;

pub const MAX_BYTES: usize = 8 * 1024 * 1024;

#[derive(Debug, Deserialize, Serialize, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct Model {
    pub id: String,
    pub name: String,
}

pub fn visible(bytes: &[u8]) -> Option<Vec<Model>> {
    if bytes.len() > MAX_BYTES {
        return None;
    }
    let body: Value = serde_json::from_slice(bytes).ok()?;
    let mut rows: Vec<_> = body["models"]
        .as_array()?
        .iter()
        .filter(|row| row["visibility"] == "list")
        .collect();
    rows.sort_by_key(|row| row["priority"].as_i64().unwrap_or(i64::MAX));
    let mut seen = HashSet::new();
    let models: Vec<_> = rows
        .into_iter()
        .filter_map(|row| {
            let id = row["slug"].as_str()?;
            if matches!(id, "" | "." | "..")
                || id.len() > 256
                || !id
                    .bytes()
                    .all(|c| c.is_ascii_alphanumeric() || b"-_.".contains(&c))
                || !seen.insert(id)
            {
                return None;
            }
            let name = row["display_name"]
                .as_str()
                .map(str::trim)
                .filter(|s| !s.is_empty() && s.len() <= 256 && !s.chars().any(char::is_control))
                .unwrap_or(id);
            Some(Model {
                id: id.into(),
                name: name.into(),
            })
        })
        .take(500)
        .collect();
    (!models.is_empty()).then_some(models)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn only_visible_picker_fields_survive_in_priority_order() {
        let input = json!({"models":[
            {"slug":"second","visibility":"list","priority":2},
            {"slug":"internal","visibility":"hide","priority":0},
            {"slug":"first","display_name":"First","visibility":"list","priority":1,"base_instructions":"private"},
            {"slug":"first","visibility":"list","priority":3},
            {"slug":"../bad","visibility":"list"},
            {"slug":"unknown"}
        ]});
        assert_eq!(
            json!(visible(input.to_string().as_bytes())),
            json!([
                {"id":"first","name":"First"},{"id":"second","name":"second"}
            ])
        );
    }

    #[test]
    fn unusable_catalogs_allow_fallback() {
        for invalid in [
            "{",
            r#"{"models":[]}"#,
            r#"{"models":[{"slug":"private","visibility":"hide"}]}"#,
        ] {
            assert!(visible(invalid.as_bytes()).is_none());
        }
        assert!(visible(&vec![b' '; MAX_BYTES + 1]).is_none());
    }
}
