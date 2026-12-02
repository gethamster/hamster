use super::*;

/// Only an HTTPS repository address with no credential or query is accepted;
/// plain HTTP is for a Git host on a developer's own machine.
#[test]
fn remote_is_https_without_credentials() {
    for remote in [
        "https://gitlab.com/team/app.git",
        "https://git.example.com:8443/team/app",
    ] {
        assert!(parse_remote(remote, false).is_ok(), "{remote}");
    }
    for remote in [
        "http://gitlab.com/team/app.git",
        "http://localhost:3000/team/app.git",
        "ssh://git@gitlab.com/team/app.git",
        "git@gitlab.com:team/app.git",
        "file:///srv/git/app.git",
        "https://user:secret@gitlab.com/team/app.git",
        "https://token@gitlab.com/team/app.git",
        "https://gitlab.com/team/app.git?x=1",
        "https://gitlab.com./team/app.git",
        "https://gitlab.com/",
        "https://gitlab.com",
    ] {
        assert!(parse_remote(remote, false).is_err(), "{remote}");
    }
    assert!(parse_remote("http://localhost:3000/team/app.git", true).is_ok());
    assert!(parse_remote("http://gitlab.com/team/app.git", true).is_err());
}

/// A host that resolves to a private or loopback address is refused, and an accepted
/// host is pinned to the address that was checked.
#[tokio::test]
async fn private_addresses_are_refused_and_public_ones_pinned() {
    for remote in [
        "https://127.0.0.1/team/app.git",
        "https://10.0.0.5/team/app.git",
        "https://169.254.169.254/team/app.git",
        "https://[::1]/team/app.git",
        "https://localhost/team/app.git",
    ] {
        let url = parse_remote(remote, false).unwrap();
        assert!(pinned(&url, false).await.is_err(), "{remote}");
    }
    // An address needs no pin; a host name is pinned, to an IPv4 address when it has one.
    let public = parse_remote("https://8.8.8.8/team/app.git", false).unwrap();
    assert_eq!(pinned(&public, false).await.unwrap(), None);
    let literal = parse_remote("http://[::1]:3000/team/app.git", true).unwrap();
    assert_eq!(pinned(&literal, true).await.unwrap(), None);
    let local = parse_remote("http://localhost:3000/team/app.git", true).unwrap();
    let pin = pinned(&local, true).await.unwrap();
    assert_eq!(
        pin.as_deref(),
        Some("http.curloptResolve=localhost:3000:127.0.0.1")
    );
    assert_eq!(
        with_pin(&pin, &["ls-remote"]),
        [
            "-c",
            "http.curloptResolve=localhost:3000:127.0.0.1",
            "ls-remote"
        ]
    );
    assert_eq!(with_pin(&None, &["ls-remote"]), ["ls-remote"]);
}

/// Only a branch Git would not fast-forward is a divergence; a host that refuses the
/// push, a wrong token and an unreachable host are failures that Studio retries sooner.
#[test]
fn only_a_refused_fast_forward_is_a_divergence() {
    let tip = || "a".repeat(40);
    assert_eq!(
        outcome(
            0,
            "To https://host/app.git\n*\trefs/heads/base:refs/heads/main\t[new branch]\nDone\n",
            "",
            tip()
        ),
        Pushed::Current(tip())
    );
    assert_eq!(
        outcome(
            1,
            "To https://host/app.git\n!\trefs/heads/base:refs/heads/main\t[rejected] (fetch first)\nDone\n",
            "",
            tip()
        ),
        Pushed::Diverged
    );
    assert_eq!(
        outcome(
            1,
            "To https://host/app.git\n!\trefs/heads/base:refs/heads/main\t[rejected] (non-fast-forward)\nDone\n",
            "",
            tip()
        ),
        Pushed::Diverged
    );
    let protected = outcome(
        1,
        "To https://host/app.git\n!\trefs/heads/base:refs/heads/main\t[remote rejected] (protected branch hook declined)\nDone\n",
        "remote: error: GH006: Protected branch update failed for refs/heads/main.\n",
        tip(),
    );
    assert!(
        matches!(protected, Pushed::Failed(ref msg) if msg.contains("protected")),
        "{protected:?}"
    );
    let generic = outcome(128, "", "", tip());
    assert!(
        matches!(generic, Pushed::Failed(ref msg) if !msg.contains("Studio") && !msg.is_empty()),
        "{generic:?}"
    );
}

/// Each host kind names the user it expects beside an access token.
#[test]
fn each_host_kind_has_its_token_user() {
    use base64::Engine;
    for (kind, user) in [
        (Kind::Github, "x-access-token"),
        (Kind::Gitlab, "oauth2"),
        (Kind::Bitbucket, "x-token-auth"),
        (Kind::Gitea, "token"),
    ] {
        let header = kind.authorization("secret");
        let encoded = header.strip_prefix("Basic ").unwrap();
        let decoded = base64::engine::general_purpose::STANDARD
            .decode(encoded)
            .unwrap();
        assert_eq!(decoded, format!("{user}:secret").into_bytes());
        assert_eq!(Kind::parse(kind.name()), Some(kind));
    }
    assert_eq!(Kind::parse("svn"), None);
}
