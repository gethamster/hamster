//! Chief conversations share one workspace sandbox. Each conversation's commands must stay
//! in its own directory: a narrower-audience conversation must not read what another
//! conversation wrote (Adam's process backend alone lets it, through `bash`).
use adam::{
    SandboxBackend, SandboxBackendCreateInput, SandboxBackendHandle, SandboxBackendRuntimeContext,
    SandboxRunOptions, SandboxSession,
};
use std::{path::Path, sync::Arc, time::Duration};
use system_agent::conversation_sandbox;

fn input(app_root: &Path, key: &str) -> SandboxBackendCreateInput {
    SandboxBackendCreateInput {
        template_key: None,
        session_key: key.into(),
        existing_metadata: None,
        tags: None,
        runtime_context: SandboxBackendRuntimeContext {
            app_root: app_root.to_string_lossy().into_owned(),
        },
    }
}

async fn open(
    backend: &dyn SandboxBackend,
    app_root: &Path,
    key: &str,
) -> (Box<dyn SandboxBackendHandle>, Arc<dyn SandboxSession>) {
    let handle = backend.create(input(app_root, key)).await.unwrap();
    let session = handle.use_session(None).await.unwrap();
    (handle, session)
}

async fn sh(session: &dyn SandboxSession, command: &str) -> (i32, String) {
    let result = session
        .run(SandboxRunOptions::shell(command))
        .await
        .unwrap();
    (result.exit_code, result.stdout.trim().to_owned())
}

fn plain() -> Arc<dyn SandboxBackend> {
    adam_sandbox::find_backend(adam_sandbox::PROCESS_BACKEND_NAME).unwrap()
}

#[cfg(target_os = "linux")]
fn confined() -> conversation_sandbox::ConfinedProcessBackend {
    conversation_sandbox::ConfinedProcessBackend::with_helper(
        env!("CARGO_BIN_EXE_system-agent").into(),
    )
    .unwrap()
}

/// A wider conversation writes scratch files; returns what a second conversation reads back
/// through `bash`: its sibling directory, the shared /tmp, and state outside the sessions.
async fn narrower_reads(backend: &dyn SandboxBackend, app_root: &Path) -> Vec<(i32, String)> {
    std::fs::write(app_root.join("agent-state"), "agent-secret").unwrap();
    let (_a, wide) = open(backend, app_root, "wide").await;
    let tmp = app_root.join("shared-tmp");
    std::fs::create_dir_all(&tmp).unwrap();
    let (code, _) = sh(
        &*wide,
        &format!(
            "echo wide-secret > research.md; echo tmp-secret > {}/x 2>/dev/null; true",
            tmp.display()
        ),
    )
    .await;
    assert_eq!(code, 0);
    let (_b, narrow) = open(backend, app_root, "narrow").await;
    let mut seen = Vec::new();
    for command in [
        "cat ../wide/research.md".to_owned(),
        format!(
            "cat {}/.adam/sandbox/sessions/wide/research.md",
            app_root.display()
        ),
        "grep -r wide-secret .. 2>/dev/null".to_owned(),
        format!("cat {}/agent-state", app_root.display()),
    ] {
        seen.push(sh(&*narrow, &command).await);
    }
    seen
}

#[tokio::test]
async fn the_process_backend_alone_lets_one_conversation_read_another() {
    let app_root = tempfile::tempdir().unwrap();
    let seen = narrower_reads(&*plain(), app_root.path()).await;
    assert_eq!(
        seen[0],
        (0, "wide-secret".into()),
        "the leak this change closes"
    );
    assert_eq!(seen[3], (0, "agent-secret".into()));
}

#[cfg(target_os = "linux")]
#[tokio::test]
async fn a_conversation_cannot_read_another_conversations_files() {
    let app_root = tempfile::tempdir().unwrap();
    let seen = narrower_reads(&confined(), app_root.path()).await;
    for (code, out) in &seen {
        assert!(
            !out.contains("secret"),
            "read across conversations: {seen:?}"
        );
        assert_ne!(*code, 0, "{seen:?}");
    }
    // The wider conversation's /tmp write was refused, so nothing was shared there either.
    assert!(!app_root.path().join("shared-tmp/x").exists());
}

#[cfg(target_os = "linux")]
#[tokio::test]
async fn concurrent_conversations_cannot_see_each_others_tree() {
    let app_root = tempfile::tempdir().unwrap();
    let backend = confined();
    let (_a, wide) = open(&backend, app_root.path(), "wide").await;
    let (_b, narrow) = open(&backend, app_root.path(), "narrow").await;
    // The wider conversation holds its knowledge tree on disk while the other one runs.
    let writer = async {
        sh(
            &*wide,
            "mkdir -p knowledge/published && echo restricted > knowledge/published/a.md && sleep 2",
        )
        .await
    };
    let reader = async {
        tokio::time::sleep(Duration::from_millis(500)).await;
        sh(&*narrow, "cat ../wide/knowledge/published/a.md; ls ..").await
    };
    let ((written, _), (_, seen)) = tokio::join!(writer, reader);
    assert_eq!(written, 0);
    assert!(
        !seen.contains("restricted") && !seen.contains("wide"),
        "{seen}"
    );
}

#[cfg(target_os = "linux")]
#[tokio::test]
async fn a_conversation_keeps_its_own_files_across_turns() {
    let app_root = tempfile::tempdir().unwrap();
    let backend = confined();
    let (handle, first) = open(&backend, app_root.path(), "same").await;
    let (code, tmp) = sh(
        &*first,
        "echo draft > notes.md; echo t > $TMPDIR/t; echo $TMPDIR; ls /usr/bin/env >/dev/null",
    )
    .await;
    assert_eq!(code, 0, "ordinary commands still work");
    assert!(tmp.ends_with("sessions/same/.tmp"), "{tmp}");
    drop((handle, first));
    // A later turn (or a restarted agent) reopens the same conversation directory.
    let (_handle, again) = open(&backend, app_root.path(), "same").await;
    assert_eq!(
        sh(&*again, "cat notes.md $TMPDIR/t").await,
        (0, "draft\nt".into())
    );
    let read = again.read_text_file(adam::SandboxReadTextFileOptions {
        path: "/workspace/notes.md".into(),
        ..Default::default()
    });
    assert_eq!(read.await.unwrap().as_deref().map(str::trim), Some("draft"));
}

#[tokio::test]
async fn a_command_that_cannot_be_confined_does_not_run() {
    let marker = tempfile::tempdir().unwrap();
    let ran = marker.path().join("ran");
    let status = std::process::Command::new(env!("CARGO_BIN_EXE_system-agent"))
        .args([conversation_sandbox::COMMAND, "relative/dir", "--", "touch"])
        .arg(&ran)
        .status()
        .unwrap();
    assert_eq!(status.code(), Some(126));
    assert!(!ran.exists());
    #[cfg(not(target_os = "linux"))]
    {
        // Without Landlock nothing is confined, so nothing runs.
        let dir = marker.path().join("conversation");
        std::fs::create_dir_all(&dir).unwrap();
        let status = std::process::Command::new(env!("CARGO_BIN_EXE_system-agent"))
            .arg(conversation_sandbox::COMMAND)
            .arg(&dir)
            .args(["--", "touch"])
            .arg(&ran)
            .status()
            .unwrap();
        assert_eq!(status.code(), Some(126));
        assert!(!ran.exists());
    }
}

#[test]
fn idle_conversation_directories_are_removed() {
    let sessions = tempfile::tempdir().unwrap();
    let make = |name: &str, age: Duration| {
        let dir = sessions.path().join(name);
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("f"), "x").unwrap();
        std::fs::File::open(&dir)
            .unwrap()
            .set_modified(std::time::SystemTime::now() - age)
            .unwrap();
        dir
    };
    let day = Duration::from_secs(24 * 60 * 60);
    let old = make("old", 30 * day);
    let current = make("current", 30 * day);
    let recent = make("recent", day);
    conversation_sandbox::sweep(sessions.path(), &current, conversation_sandbox::IDLE_LIMIT);
    assert!(!old.exists());
    assert!(current.exists() && recent.exists());
}

/// `read_file` (and the other file tools) go through Adam's jail, not a command.
#[tokio::test]
async fn file_tools_cannot_reach_another_conversation() {
    let app_root = tempfile::tempdir().unwrap();
    let backend =
        conversation_sandbox::ConfinedProcessBackend::with_helper("/nonexistent".into()).unwrap();
    let (_a, _wide) = open(&backend, app_root.path(), "wide").await;
    let (_b, narrow) = open(&backend, app_root.path(), "narrow").await;
    let sessions = app_root.path().join(".adam/sandbox/sessions");
    let secret = sessions.join("wide/research.md");
    std::fs::write(&secret, "wide-secret").unwrap();
    // As if `bash` had planted a link to the other conversation's file.
    std::os::unix::fs::symlink(&secret, sessions.join("narrow/link.md")).unwrap();
    for path in [
        "../wide/research.md".to_owned(),
        "/workspace/../wide/research.md".to_owned(),
        secret.to_string_lossy().into_owned(),
        "link.md".to_owned(),
    ] {
        let read = narrow
            .read_text_file(adam::SandboxReadTextFileOptions {
                path: path.clone(),
                ..Default::default()
            })
            .await;
        assert!(
            !matches!(&read, Ok(Some(text)) if text.contains("secret")),
            "{path}: {read:?}"
        );
    }
}

/// Chief's prompt and knowledge skill, which name where its working copies live.
const GUIDES: [(&str, &str); 2] = [
    ("instructions.md", include_str!("../agent/instructions.md")),
    (
        "knowledge-authoring",
        include_str!("../agent/skills/knowledge-authoring/SKILL.md"),
    ),
];

/// Every `code` span of the guides.
fn spans() -> Vec<(&'static str, &'static str)> {
    GUIDES
        .iter()
        .flat_map(|(name, text)| text.split('`').skip(1).step_by(2).map(|s| (*name, s)))
        .collect()
}

/// Foundry, 26 November 2026: during a slow Discovery ask Chief fell back to reading
/// knowledge with bash at /workspace/knowledge, which commands cannot see. The file tools
/// map /workspace to the conversation's directory; commands start in that directory.
/// Every path the guides give must be one the code writes, and every bash form they give
/// must reach it in a real conversation sandbox.
#[tokio::test]
async fn the_prompt_names_where_the_working_copies_really_are() {
    let file_paths: Vec<_> = spans()
        .into_iter()
        // The bare prefix is how the guides tell bash to drop it.
        .filter(|(_, s)| s.starts_with("/workspace/") && *s != "/workspace/")
        .collect();
    assert!(!file_paths.is_empty());
    for (name, path) in &file_paths {
        assert!(
            path.starts_with(system_agent::knowledge_files::DRAFTS),
            "{name} names {path}, which the code does not write"
        );
    }
    let app_root = tempfile::tempdir().unwrap();
    let (_handle, session) = open(&*plain(), app_root.path(), "draft-test").await;
    session
        .write_text_file(
            &format!(
                "{}/decisions/example.md",
                system_agent::knowledge_files::DRAFTS
            ),
            "example".into(),
        )
        .await
        .unwrap();
    assert_eq!(
        sh(&*session, "cat knowledge/drafts/decisions/example.md").await,
        (0, "example".to_owned())
    );
    assert!(!spans().iter().any(|(_,path)|path.starts_with("knowledge/published/") || path.starts_with("media/")));
}

#[cfg(unix)]
#[tokio::test]
async fn published_files_are_outside_read_file_and_shell_even_through_symlinks() {
    let root = tempfile::tempdir().unwrap();
    let published = root.path().join(".adam/project-files-v2/project/published");
    std::fs::create_dir_all(&published).unwrap();
    let file = published.join("restricted.md");
    std::fs::write(&file, "restricted").unwrap();
    let backend = conversation_sandbox::ConfinedProcessBackend::with_helper(
        env!("CARGO_BIN_EXE_system-agent").into(),
    )
    .unwrap();
    let (_handle, session) = open(&backend, root.path(), "narrow").await;
    let dir = root.path().join(".adam/sandbox/sessions/narrow");
    std::fs::write(dir.join("local.md"), "local content").unwrap();
    let local = session
        .read_text_file(adam::SandboxReadTextFileOptions {
            path: "/workspace/local.md".into(),
            ..Default::default()
        })
        .await
        .unwrap();
    assert_eq!(local.as_deref(), Some("local content"));
    // The command helper fails closed on kernels without Linux Landlock.
    #[cfg(target_os = "linux")]
    assert_eq!(
        sh(&*session, "cat local.md").await,
        (0, "local content".into())
    );
    std::os::unix::fs::symlink(&published, dir.join("alias")).unwrap();
    for path in [
        file.display().to_string(),
        "/workspace/../../../project-files-v2/project/published/restricted.md".into(),
        "/workspace/alias/restricted.md".into(),
    ] {
        let read = session
            .read_text_file(adam::SandboxReadTextFileOptions {
                path: path.clone(),
                ..Default::default()
            })
            .await;
        assert!(!matches!(read, Ok(Some(_))), "read_file opened {path}");
        #[cfg(target_os = "linux")]
        {
            let shell_path = path.strip_prefix("/workspace/").unwrap_or(&path);
            let (code, output) = sh(&*session, &format!("cat '{shell_path}'")).await;
            assert_ne!(code, 0, "shell opened {path}");
            assert!(!output.contains("restricted"));
        }
    }
}
