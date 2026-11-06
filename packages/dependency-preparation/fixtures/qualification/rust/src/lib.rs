pub fn valid(input: &str) -> bool { regex::Regex::new("^[0-9]+$").unwrap().is_match(input) }
#[test] fn round_trip() { let v: serde_json::Value = serde_json::from_str("{\"n\":123}").unwrap(); assert!(valid(&v["n"].to_string())); }
