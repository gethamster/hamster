use super::*;

fn remote(address: &str) -> url::Url {
    url::Url::parse(address).unwrap()
}

/// Each host kind gets its own API address, and a repository path with groups stays whole.
#[test]
fn each_host_has_its_api_address() {
    for (kind, address, api) in [
        (
            Kind::Github,
            "https://github.com/team/app.git",
            "https://api.github.com/repos/team/app",
        ),
        (
            Kind::Github,
            "https://git.corp.example/team/app",
            "https://git.corp.example/api/v3/repos/team/app",
        ),
        (
            Kind::Gitlab,
            "https://gitlab.com/team/group/app.git",
            "https://gitlab.com/api/v4/projects/team%2Fgroup%2Fapp",
        ),
        (
            Kind::Bitbucket,
            "https://bitbucket.org/team/app.git",
            "https://api.bitbucket.org/2.0/repositories/team/app",
        ),
        (
            Kind::Gitea,
            "https://git.example.com:8443/team/app.git",
            "https://git.example.com:8443/api/v1/repos/team/app",
        ),
    ] {
        assert_eq!(
            repository(kind, &remote(address)).unwrap(),
            api,
            "{address}"
        );
    }
    assert!(
        repository(
            Kind::Bitbucket,
            &remote("https://bitbucket.corp.example/team/app.git")
        )
        .is_err()
    );
    assert!(repository(Kind::Github, &remote("https://github.com/app.git")).is_err());
}

/// The calls that open, find and close a pull request are the ones each host documents.
#[test]
fn pull_request_calls_match_each_host() {
    let branch = "threads/1b2c";
    let github = remote("https://github.com/team/app.git");
    assert_eq!(
        find(Kind::Github, &github, branch).unwrap().url,
        "https://api.github.com/repos/team/app/pulls?state=open&head=team:threads%2F1b2c"
    );
    assert_eq!(
        open(Kind::Github, &github, branch, "main", "Title", "Text").unwrap(),
        Call {
            method: Method::POST,
            url: "https://api.github.com/repos/team/app/pulls".into(),
            body: Some(json!({"title":"Title","head":branch,"base":"main","body":"Text"})),
        }
    );
    let gitlab = remote("https://gitlab.com/team/app.git");
    assert_eq!(
        open(Kind::Gitlab, &gitlab, branch, "main", "Title", "Text")
            .unwrap()
            .body,
        Some(
            json!({"title":"Title","source_branch":branch,"target_branch":"main","description":"Text"})
        )
    );
    assert_eq!(
        close(Kind::Gitlab, &gitlab, "7").unwrap(),
        Call {
            method: Method::PUT,
            url: "https://gitlab.com/api/v4/projects/team%2Fapp/merge_requests/7".into(),
            body: Some(json!({"state_event":"close"})),
        }
    );
    let bitbucket = remote("https://bitbucket.org/team/app.git");
    assert_eq!(
        close(Kind::Bitbucket, &bitbucket, "7").unwrap().url,
        "https://api.bitbucket.org/2.0/repositories/team/app/pullrequests/7/decline"
    );
    // Only Gitea needs a call after the merge in Supabuild.
    assert!(
        merged(Kind::Github, &github, "7", "Merged.")
            .unwrap()
            .is_empty()
    );
    let gitea = remote("https://git.example.com/team/app.git");
    assert_eq!(
        merged(Kind::Gitea, &gitea, "7", "Merged.").unwrap().len(),
        2
    );
    assert_eq!(
        update(Kind::Github, &github, "7", "New title", "New body").unwrap(),
        Call {
            method: Method::PATCH,
            url: "https://api.github.com/repos/team/app/pulls/7".into(),
            body: Some(json!({"title":"New title","body":"New body"})),
        }
    );
    assert_eq!(
        update(Kind::Gitlab, &gitlab, "7", "New title", "New body").unwrap(),
        Call {
            method: Method::PUT,
            url: "https://gitlab.com/api/v4/projects/team%2Fapp/merge_requests/7".into(),
            body: Some(json!({"title":"New title","description":"New body"})),
        }
    );
    assert_eq!(
        update(Kind::Bitbucket, &bitbucket, "7", "New title", "New body").unwrap(),
        Call {
            method: Method::PUT,
            url: "https://api.bitbucket.org/2.0/repositories/team/app/pullrequests/7".into(),
            body: Some(json!({"title":"New title","description":"New body"})),
        }
    );
    assert_eq!(
        update(Kind::Gitea, &gitea, "7", "New title", "New body").unwrap(),
        Call {
            method: Method::PATCH,
            url: "https://git.example.com/api/v1/repos/team/app/pulls/7".into(),
            body: Some(json!({"title":"New title","body":"New body"})),
        }
    );
}

/// A host's answer gives the pull request of the branch; a page address that is not on
/// the repository's host is not shown as a link.
#[test]
fn only_a_link_on_the_repository_host_is_kept() {
    let branch = "threads/1b2c";
    let gitea = remote("https://git.example.com/team/app.git");
    let list = json!([
        {"number":3,"html_url":"https://git.example.com/team/app/pulls/3","head":{"ref":"other","repo":{"id":1}},"base":{"repo":{"id":1}}},
        {"number":8,"html_url":"https://git.example.com/fork/app/pulls/8","head":{"ref":branch,"repo":{"id":2}},"base":{"repo":{"id":1}}},
        {"number":4,"html_url":"https://git.example.com/team/app/pulls/4","head":{"ref":branch,"repo":{"id":1}},"base":{"repo":{"id":1}}},
    ]);
    assert_eq!(
        found(Kind::Gitea, &gitea, branch, &list),
        Some(Pull {
            number: "4".into(),
            url: Some("https://git.example.com/team/app/pulls/4".into())
        })
    );
    assert_eq!(found(Kind::Gitea, &gitea, "missing", &list), None);
    let gitlab = remote("https://gitlab.com/team/app.git");
    assert_eq!(
        pull(
            Kind::Gitlab,
            &gitlab,
            &json!({"iid":9,"web_url":"https://gitlab.com/team/app/-/merge_requests/9"})
        ),
        Some(Pull {
            number: "9".into(),
            url: Some("https://gitlab.com/team/app/-/merge_requests/9".into())
        })
    );
    let bitbucket = remote("https://bitbucket.org/team/app.git");
    let values = json!({"values":[{"id":5,"links":{"html":{"href":"https://bitbucket.org/team/app/pull-requests/5"}},
        "source":{"branch":{"name":branch}}}]});
    assert_eq!(
        found(Kind::Bitbucket, &bitbucket, branch, &values)
            .unwrap()
            .number,
        "5"
    );
    for address in [
        "javascript:alert(1)",
        "https://evil.example/team/app/pulls/4",
        "http://gitlab.com/x",
        "https://gitlab.com:444/x",
        "https://user:secret@gitlab.com/x",
    ] {
        // The pull request is still known by its number; only the link is dropped.
        assert_eq!(
            pull(Kind::Gitlab, &gitlab, &json!({"iid":9,"web_url":address})),
            Some(Pull {
                number: "9".into(),
                url: None
            }),
            "{address}"
        );
    }
}
