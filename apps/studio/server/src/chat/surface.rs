//! Shared labels for Slack, cards, and spoken notices.

use serde_json::Value;

/// User-facing product name for chat copy. Never say "Studio" or "Supabuild" in messages people read.
pub(crate) const PRODUCT_NAME: &str = "Hamster";

const RAW: &str = include_str!("../../../web/src/surface-words.json");

fn parsed() -> &'static Value {
    static PARSED: std::sync::LazyLock<Value> = std::sync::LazyLock::new(|| {
        serde_json::from_str(RAW).expect("surface-words.json is an object")
    });
    &PARSED
}

pub fn words() -> &'static Value {
    parsed()
}

pub fn label(key: &str) -> &'static str {
    parsed().get(key).and_then(Value::as_str).unwrap_or("")
}

pub fn open_line(url: &str) -> String {
    format!("{}: {url}", label("openInStudio"))
}

#[cfg(test)]
mod tests {
    #[test]
    fn labels_match_the_card_word_file() {
        let words: serde_json::Value = serde_json::from_str(super::RAW).expect("surface words");
        let object = words.as_object().expect("a word object");
        assert_eq!(object.len(), 13);
        for (key, value) in object {
            assert_eq!(super::label(key), value.as_str().unwrap(), "{key}");
        }
        assert_eq!(
            super::open_line("https://studio.example/change"),
            "Open in Hamster: https://studio.example/change"
        );
    }
}
