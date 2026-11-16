//! The session's transcript: the model history and where its tool calls stand, written
//! atomically after every step so a later process continues from it.
use adam_protocol::{ModelMessage, ToolContentPart};
use anyhow::{Context, ensure};
use serde::{Deserialize, Serialize};
use std::io::Write;
use std::os::unix::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};

const FILE: &str = "transcript.json";

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct Transcript {
    pub(crate) session_id: String,
    pub(crate) messages: Vec<ModelMessage>,
    /// Results of the last model response's tool calls written so far, in call order. They
    /// join `messages` as one tool message once every call of the response has one.
    #[serde(default)]
    pub(crate) results: Vec<ToolContentPart>,
    /// The tool call that started and has no result yet.
    #[serde(default)]
    pub(crate) running: Option<String>,
    /// Earlier steps removed to keep requests small.
    #[serde(default)]
    pub(crate) removed_steps: usize,
}

fn path(state: &Path) -> PathBuf {
    state.join(FILE)
}

impl Transcript {
    pub(crate) fn new(session_id: &str) -> Self {
        Self {
            session_id: session_id.to_owned(),
            ..Self::default()
        }
    }

    /// Session `session`'s transcript in `state`, or `None` when it has none it can use.
    /// Removes the temporary files a killed process left. A transcript that does not parse
    /// or is another session's is moved aside, kept for diagnosis, and named in the `String`.
    pub(crate) fn open(
        state: &Path,
        session: &str,
    ) -> anyhow::Result<(Option<Self>, Option<String>)> {
        for entry in std::fs::read_dir(state).into_iter().flatten().flatten() {
            if entry
                .file_name()
                .to_string_lossy()
                .starts_with(&format!(".{FILE}."))
            {
                let _ = std::fs::remove_file(entry.path());
            }
        }
        let found = match Self::load(state) {
            Ok(Some(transcript)) if transcript.session_id == session => {
                return Ok((Some(transcript), None));
            }
            Ok(None) => return Ok((None, None)),
            Ok(Some(_)) => "is another session's",
            Err(error) if error.downcast_ref::<std::io::Error>().is_some() => return Err(error),
            Err(_) => "is unreadable",
        };
        let aside = state.join(format!("{FILE}.bad-{}", uuid::Uuid::new_v4().simple()));
        std::fs::rename(path(state), &aside)
            .with_context(|| format!("The session could not move {}", path(state).display()))?;
        tracing::warn!(kept = %aside.display(), found, "the session's transcript was set aside");
        Ok((
            None,
            Some(format!(
                "The session's saved transcript {found}, so the session started again from this \
                 message. The old transcript is kept at {}.",
                aside.display()
            )),
        ))
    }

    /// The transcript in `state`, or `None` when the session has none yet.
    pub(crate) fn load(state: &Path) -> anyhow::Result<Option<Self>> {
        match std::fs::read(path(state)) {
            Ok(bytes) => Ok(Some(
                serde_json::from_slice(&bytes).context("The session's transcript is unreadable")?,
            )),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(None),
            Err(error) => Err(error.into()),
        }
    }

    /// Replaces the file in one rename, so a reader never sees half a transcript.
    pub(crate) fn save(&self, state: &Path) -> anyhow::Result<()> {
        ensure!(
            !self.session_id.is_empty(),
            "A transcript needs its session"
        );
        std::fs::create_dir_all(state)?;
        let target = path(state);
        let temporary = state.join(format!(".{FILE}.{}", uuid::Uuid::new_v4().simple()));
        let written = (|| {
            let mut file = std::fs::OpenOptions::new()
                .write(true)
                .create_new(true)
                .mode(0o600)
                .custom_flags(libc::O_NOFOLLOW)
                .open(&temporary)?;
            file.write_all(&serde_json::to_vec(self)?)?;
            file.sync_all()?;
            std::fs::rename(&temporary, &target)?;
            anyhow::Ok(())
        })();
        if written.is_err() {
            let _ = std::fs::remove_file(&temporary);
        }
        written.with_context(|| format!("The session could not write {}", target.display()))
    }
}
