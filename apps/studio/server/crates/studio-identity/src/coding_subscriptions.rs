//! Stable lookup for Claude providers created before the unified registry.
use uuid::Uuid;

/// Retained only to import and revoke an existing member's provider.
pub fn claude_provider(member: Uuid) -> String {
    format!("claude-sub-{}", &member.simple().to_string()[..12])
}
