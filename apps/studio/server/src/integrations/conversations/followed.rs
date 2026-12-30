//! What an open thread page follows: one session of the conversation. After the workspace slept,
//! the next message may start a new session. The old one still sends its heartbeats, so nothing
//! would tell the page that the answer comes elsewhere.
use crate::{AppState, error::AppResult};
use serde::Deserialize;
use std::sync::{Arc, Mutex};
use uuid::Uuid;

/// SQL for "the binding `$1` still serves": a delivery's sandbox or a project's workspace.
pub(super) const BINDING_SERVES: &str = "(EXISTS(SELECT 1 FROM team_delivery_bindings b JOIN team_delivery_environments e ON e.thread_id=b.thread_id AND e.generation=b.generation WHERE b.id=$1 AND b.state='active' AND e.phase IN ('starting','active','suspend_requested','quiesced')) OR EXISTS(SELECT 1 FROM team_workspace_bindings b JOIN team_workspaces w ON w.project_id=b.project_id AND w.generation=b.generation WHERE b.id=$1 AND b.state='active' AND w.phase='active'))";

/// SQL for "conversation `$2` goes on in another session than `$3`, and `$3` answers nothing
/// more". `$4` is whether a turn of `$3` runs, as the stream said; while it said nothing, the
/// stored events do. Between two sessions the conversation names none: then nothing replaced it.
const SESSION_LEFT: &str = "EXISTS(SELECT 1 FROM agent_conversations c JOIN conversation_sessions s ON s.conversation_id=c.id AND s.harness_session_id=$3 WHERE c.id=$2 AND c.harness_session_id<>$3 AND NOT coalesce($4,(SELECT e.event->>'type'='turn.started' FROM conversation_events e WHERE e.conversation_id=s.conversation_id AND e.generation=s.generation AND e.event->>'type' IN ('turn.started','turn.completed','turn.failed','turn.cancelled','session.waiting','session.completed','session.failed') ORDER BY e.harness_index DESC LIMIT 1),false))";

/// The session a stream carries, and whether its lines say that a turn runs.
#[derive(Clone)]
pub(super) struct Followed {
    binding: Option<Uuid>,
    conversation: Uuid,
    session: String,
    lines: Arc<Mutex<Lines>>,
}

#[derive(Default)]
struct Lines {
    /// The start of a line whose end has not arrived.
    partial: Vec<u8>,
    /// Whether a turn runs; unknown until a line says it.
    running: Option<bool>,
}

#[derive(Deserialize)]
struct Line {
    #[serde(rename = "type")]
    kind: Option<String>,
}

impl Followed {
    pub(super) fn new(binding: Option<Uuid>, conversation: Uuid, session: &str) -> Self {
        Self {
            binding,
            conversation,
            session: session.to_owned(),
            lines: Arc::default(),
        }
    }

    /// Notes what the next bytes of the stream say about its turn.
    pub(super) fn read(&self, bytes: &[u8]) {
        let mut lines = self.lines.lock().unwrap_or_else(|held| held.into_inner());
        for piece in bytes.split_inclusive(|byte| *byte == b'\n') {
            lines.partial.extend_from_slice(piece);
            if piece.ends_with(b"\n") {
                let line = std::mem::take(&mut lines.partial);
                if let Some(running) = turn_runs(&line) {
                    lines.running = Some(running);
                }
            }
        }
    }

    fn running(&self) -> Option<bool> {
        self.lines
            .lock()
            .unwrap_or_else(|held| held.into_inner())
            .running
    }

    /// Whether the stream may still bring something: its workspace serves, and its session is
    /// the conversation's or still answers. One read-only query, as
    /// [`active_stream_route`](super::active_stream_route) makes.
    pub(super) async fn goes_on(&self, state: &AppState) -> AppResult<bool> {
        let Some(binding) = self.binding else {
            return Ok(true);
        };
        Ok(
            sqlx::query_scalar(&format!("SELECT {BINDING_SERVES} AND NOT {SESSION_LEFT}"))
                .bind(binding)
                .bind(self.conversation)
                .bind(&self.session)
                .bind(self.running())
                .fetch_one(&state.pool)
                .await?,
        )
    }
}

/// Whether a turn runs after this line; `None` for a line that says nothing about it.
fn turn_runs(line: &[u8]) -> Option<bool> {
    // Most lines are pieces of text. Only a line that can hold one of the kinds is parsed.
    let may_say = [b"\"turn.".as_slice(), b"\"session.".as_slice()]
        .iter()
        .any(|kind| line.windows(kind.len()).any(|part| part == *kind));
    if !may_say {
        return None;
    }
    let line: Line = serde_json::from_slice(line).ok()?;
    match line.kind?.as_str() {
        "turn.started" => Some(true),
        "turn.completed" | "turn.failed" | "turn.cancelled" | "session.waiting"
        | "session.completed" | "session.failed" => Some(false),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::Followed;
    use uuid::Uuid;

    fn followed() -> Followed {
        Followed::new(None, Uuid::nil(), "session")
    }

    #[test]
    fn a_stream_knows_whether_its_turn_runs() {
        let stream = followed();
        assert_eq!(stream.running(), None, "it has said nothing");
        stream.read(b"\n");
        stream.read(b"{\"type\":\"session.started\",\"data\":{}}\n");
        assert_eq!(stream.running(), None);
        stream.read(b"{\"type\":\"turn.started\",\"data\":{\"turnId\":\"turn_0\"}}\n\n");
        assert_eq!(stream.running(), Some(true));
        stream.read(b"{\"data\":{\"messageDelta\":\"One\"},\"type\":\"message.appended\"}\n");
        assert_eq!(stream.running(), Some(true));
        for end in ["turn.completed", "turn.failed", "turn.cancelled"] {
            stream.read(b"{\"type\":\"turn.started\"}\n");
            stream.read(format!("{{\"type\":\"{end}\"}}\n").as_bytes());
            assert_eq!(stream.running(), Some(false), "{end}");
        }
    }

    #[test]
    fn a_line_may_arrive_in_pieces_and_text_that_quotes_a_line_says_nothing() {
        let stream = followed();
        stream.read(b"{\"type\":\"turn.sta");
        assert_eq!(stream.running(), None);
        stream.read(b"rted\"}\n{\"type\":\"turn.com");
        assert_eq!(stream.running(), Some(true));
        stream.read(b"pleted\"}\n{\"type\":\"turn.started\"}\n");
        assert_eq!(stream.running(), Some(true));
        stream.read(
            b"{\"type\":\"action.result\",\"data\":{\"output\":{\"type\":\"turn.completed\"}}}\n",
        );
        assert_eq!(stream.running(), Some(true));
    }
}
