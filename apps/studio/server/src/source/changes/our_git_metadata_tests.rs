use super::*;
use axum::{
    Json, Router,
    extract::{Query, State as HttpState},
    http::{HeaderMap, StatusCode},
    routing::get,
};
use serde_json::{Value, json};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

fn sha(byte: char) -> String {
    byte.to_string().repeat(40)
}
fn history(entries: &[(char, &[char])]) -> History {
    History {
        sha: sha(entries[0].0),
        commits: entries
            .iter()
            .map(|(id, parents)| Commit {
                sha: sha(*id),
                parents: parents.iter().map(|id| sha(*id)).collect(),
            })
            .collect(),
        _more: false,
    }
}

#[test]
fn merge_parents_and_incomplete_pages_preserve_ancestry() {
    let mut graph = Graph::default();
    graph
        .add(history(&[('e', &['d', 'b']), ('d', &['a'])]))
        .unwrap();
    assert!(graph.reaches(&sha('e'), &sha('b')).unwrap().found);
    assert!(
        graph
            .reaches(&sha('e'), &sha('f'))
            .unwrap()
            .missing
            .contains(&sha('b'))
    );
    graph.add(history(&[('b', &['a']), ('a', &[])])).unwrap();
    let unrelated = graph.reaches(&sha('e'), &sha('f')).unwrap();
    assert!(!unrelated.found && unrelated.missing.is_empty());
}

/// Main `a-b-c` and the head `9` on `b` (merge base `b`, read when main was at `c`): the merge
/// base holds while main only gains commits of its own, and not once main merged one of the
/// head's own commits, moved back, or its history is not read yet.
#[test]
fn a_merge_base_holds_while_the_base_gains_none_of_the_heads_own_commits() {
    let mut graph = Graph::default();
    graph
        .add(history(&[
            ('e', &['d']),
            ('d', &['c', '8']),
            ('c', &['b']),
            ('b', &['a']),
            ('a', &[]),
        ]))
        .unwrap();
    graph.add(history(&[('9', &['8']), ('8', &['b'])])).unwrap();
    graph.add(history(&[('f', &['c'])])).unwrap();
    let keeps = |base: char| graph.keeps_merge_base(&sha('c'), &sha(base), &sha('9'), &sha('b'));
    assert_eq!(keeps('f'), Ok(true), "main gained only its own commit");
    assert_eq!(keeps('c'), Ok(true));
    assert_eq!(keeps('d'), Ok(false), "main merged the head's own commit 8");
    assert_eq!(keeps('e'), Ok(false));
    assert_eq!(
        keeps('b'),
        Ok(false),
        "main moved back past where it was read"
    );
    assert_eq!(
        graph.keeps_merge_base(&sha('c'), &sha('x'), &sha('9'), &sha('b')),
        Err(BTreeSet::from([sha('x')])),
        "an unread base asks for its history"
    );
    // With no merge base read before, the commit nearest the head that main holds is the
    // candidate, and the same proof from it to itself shows it is their one merge base.
    let found = |base: char| {
        let candidate = graph.nearest_shared(&sha('9'), &sha(base))?;
        let shown = graph.keeps_merge_base(&candidate, &sha(base), &sha('9'), &candidate);
        Some((candidate, shown))
    };
    assert_eq!(found('f'), Some((sha('b'), Ok(true))));
    assert_eq!(found('e'), Some((sha('8'), Ok(true))), "main merged 8");
    assert_eq!(graph.nearest_shared(&sha('9'), &sha('x')), None);
    // A shared commit below the real merge base is not shown to be it.
    assert_eq!(
        graph.keeps_merge_base(&sha('a'), &sha('f'), &sha('9'), &sha('a')),
        Ok(false)
    );
}

#[test]
fn malformed_or_conflicting_parent_data_is_refused() {
    let mut graph = Graph::default();
    graph.add(history(&[('a', &[])])).unwrap();
    assert!(graph.add(history(&[('a', &['b'])])).is_err());
    let mut cycle = Graph::default();
    cycle.add(history(&[('a', &['b']), ('b', &['a'])])).unwrap();
    assert!(cycle.reaches(&sha('a'), &sha('f')).is_err());
    assert!(
        Graph::default()
            .add(History {
                sha: sha('a'),
                commits: vec![Commit {
                    sha: "invalid".into(),
                    parents: vec![],
                }],
                _more: false
            })
            .is_err()
    );
}

#[test]
fn private_transport_keeps_the_canonical_binding_scoped() {
    let binding = RepositoryBinding {
        provider: crate::source::Provider::OurGit,
        repository_id: Uuid::new_v4().to_string(),
        full_name: "owner/repo".into(),
        base_branch: "main".into(),
        remote: Some("https://source.example/owner/repo.git".into()),
    };
    assert_eq!(
        api_base(&binding, None, None).unwrap().as_str(),
        "https://source.example/owner/repo/api/"
    );
    assert_eq!(
        api_base(
            &binding,
            Some("https://source.example/"),
            Some("http://127.0.0.1:17460/")
        )
        .unwrap()
        .as_str(),
        "http://127.0.0.1:17460/owner/repo/api/"
    );
    assert_eq!(
        api_base(
            &binding,
            Some("https://different.example/"),
            Some("http://127.0.0.1:17460/")
        )
        .unwrap()
        .as_str(),
        "https://source.example/owner/repo/api/"
    );
    assert!(
        api_base(
            &binding,
            Some("https://source.example/"),
            Some("http://remote.example/")
        )
        .is_err()
    );
    assert!(
        api_base(
            &binding,
            Some("https://source.example/"),
            Some("https://user:secret@remote.example/")
        )
        .is_err()
    );
    assert_eq!(
        binding.remote.as_deref(),
        Some("https://source.example/owner/repo.git")
    );
}

#[test]
fn installations_served_under_a_path_reach_their_api() {
    let binding = RepositoryBinding {
        provider: crate::source::Provider::OurGit,
        repository_id: Uuid::new_v4().to_string(),
        full_name: "owner/repo".into(),
        base_branch: "main".into(),
        remote: Some("https://source.example/git/owner/repo.git".into()),
    };
    assert_eq!(
        api_base(&binding, None, None).unwrap().as_str(),
        "https://source.example/git/owner/repo/api/"
    );
    // The private transport serves the same repositories from its own root.
    for canonical in ["https://source.example/git/", "https://source.example/git"] {
        assert_eq!(
            api_base(&binding, Some(canonical), Some("http://127.0.0.1:17460/"))
                .unwrap()
                .as_str(),
            "http://127.0.0.1:17460/owner/repo/api/"
        );
    }
    // A remote outside the configured base keeps its own transport.
    assert_eq!(
        api_base(
            &binding,
            Some("https://source.example/other/"),
            Some("http://127.0.0.1:17460/")
        )
        .unwrap()
        .as_str(),
        "https://source.example/git/owner/repo/api/"
    );
    let named_elsewhere = RepositoryBinding {
        remote: Some("https://source.example/git/owner/other.git".into()),
        ..binding
    };
    assert!(api_base(&named_elsewhere, None, None).is_err());
}

#[test]
fn root_form_bindings_of_a_path_installation_use_its_current_transport() {
    let binding = RepositoryBinding {
        provider: crate::source::Provider::OurGit,
        repository_id: Uuid::new_v4().to_string(),
        full_name: "owner/repo".into(),
        base_branch: "main".into(),
        remote: Some("https://source.example/owner/repo.git".into()),
    };
    for canonical in ["https://source.example/git/", "https://source.example/git"] {
        assert_eq!(
            api_base(&binding, Some(canonical), None).unwrap().as_str(),
            "https://source.example/git/owner/repo/api/"
        );
    }
    assert_eq!(
        api_base(
            &binding,
            Some("https://source.example/git/"),
            Some("http://127.0.0.1:17460/")
        )
        .unwrap()
        .as_str(),
        "http://127.0.0.1:17460/owner/repo/api/"
    );
    // Another origin's root form is not the installation's repository.
    let elsewhere = RepositoryBinding {
        remote: Some("https://other.example/owner/repo.git".into()),
        ..binding
    };
    assert_eq!(
        api_base(&elsewhere, Some("https://source.example/git/"), None)
            .unwrap()
            .as_str(),
        "https://other.example/owner/repo/api/"
    );
    assert_eq!(
        api_base(
            &elsewhere,
            Some("https://source.example/git/"),
            Some("http://127.0.0.1:17460/")
        )
        .unwrap()
        .as_str(),
        "https://other.example/owner/repo/api/"
    );
}

#[derive(Clone, Default)]
struct Fixture {
    refs: Arc<Mutex<Vec<(String, String)>>>,
    parents: Arc<Mutex<HashMap<String, Vec<String>>>>,
    reads: Arc<Mutex<Vec<(String, String)>>>,
    denied: Arc<AtomicBool>,
    malformed_refs: Arc<AtomicBool>,
}
fn allowed(headers: &HeaderMap, fixture: &Fixture) -> bool {
    !fixture.denied.load(Ordering::SeqCst)
        && headers.get("authorization").and_then(|v| v.to_str().ok())
            == Some("Bearer fixture-token")
        && headers.get("cache-control").and_then(|v| v.to_str().ok()) == Some("no-cache")
}
async fn refs(
    HttpState(fixture): HttpState<Fixture>,
    headers: HeaderMap,
    Query(params): Query<HashMap<String, String>>,
) -> Result<Json<Value>, StatusCode> {
    if !allowed(&headers, &fixture) {
        return Err(StatusCode::FORBIDDEN);
    }
    if fixture.malformed_refs.load(Ordering::SeqCst) {
        return Ok(Json(
            json!({"refs":[{"name":"threads/\n","sha":sha('a')}],"more":false}),
        ));
    }
    let after = params.get("after").cloned().unwrap_or_default();
    let prefix = params.get("prefix").cloned().unwrap_or_default();
    let mut matches: Vec<_> = fixture
        .refs
        .lock()
        .unwrap()
        .iter()
        .filter(|(name, _)| name.starts_with(&prefix) && name > &after)
        .cloned()
        .collect();
    matches.sort();
    let more = matches.len() > 1;
    matches.truncate(1); // Exercise `after` even though the client asks for a larger page.
    fixture.reads.lock().unwrap().push(("refs".into(), after));
    Ok(Json(
        json!({"refs":matches.into_iter().map(|(name,sha)|json!({"name":name,"sha":sha})).collect::<Vec<_>>(),"more":more}),
    ))
}
async fn commits(
    HttpState(fixture): HttpState<Fixture>,
    headers: HeaderMap,
    Query(params): Query<HashMap<String, String>>,
) -> Result<Json<Value>, StatusCode> {
    if !allowed(&headers, &fixture) {
        return Err(StatusCode::FORBIDDEN);
    }
    let requested = params.get("ref").ok_or(StatusCode::BAD_REQUEST)?;
    let sha = if let Some(name) = requested.strip_prefix("refs/heads/") {
        fixture
            .refs
            .lock()
            .unwrap()
            .iter()
            .find(|(key, _)| key == name)
            .map(|(_, sha)| sha.clone())
            .ok_or(StatusCode::NOT_FOUND)?
    } else {
        requested.clone()
    };
    let parents = fixture
        .parents
        .lock()
        .unwrap()
        .get(&sha)
        .cloned()
        .ok_or(StatusCode::NOT_FOUND)?;
    fixture
        .reads
        .lock()
        .unwrap()
        .push(("commits".into(), requested.clone()));
    // A history page can end at a byte boundary before its parents. The client must
    // follow those immutable parents, rather than conclude that they are unrelated.
    Ok(Json(
        json!({"sha":sha,"commits":[{"sha":sha,"parents":parents}],"more":true}),
    ))
}

#[tokio::test]
async fn live_heads_paginate_and_cached_parents_do_not_cache_authority() {
    let fixture = Fixture::default();
    let ids: Vec<_> = (1..=5).map(Uuid::from_u128).collect();
    *fixture.parents.lock().unwrap() = HashMap::from([
        (sha('a'), vec![]),
        (sha('b'), vec![sha('a')]),
        (sha('c'), vec![sha('b')]),
        (sha('d'), vec![sha('a')]),
        (sha('e'), vec![sha('d'), sha('b')]),
    ]);
    *fixture.refs.lock().unwrap() = vec![
        ("main".into(), sha('b')),
        (format!("threads/{}", ids[0]), sha('c')),
        (format!("threads/{}", ids[1]), sha('a')),
        (format!("threads/{}", ids[2]), sha('d')),
        (format!("threads/{}", ids[3]), sha('e')),
    ];
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let router = Router::new()
        .route("/repo/api/refs/branches", get(refs))
        .route("/repo/api/commits", get(commits))
        .with_state(fixture.clone());
    let task = tokio::spawn(async move {
        axum::serve(listener, router).await.unwrap();
    });
    let api = Api {
        base: format!("http://{address}/repo/api/").parse().unwrap(),
        token: "fixture-token".into(),
    };
    let key = (Uuid::new_v4().to_string(), api.base.to_string());
    let first = compare(&api, "main", &ids, Retained::new(key.clone()))
        .await
        .unwrap();
    assert_eq!(first.len(), 4);
    assert_eq!(first[&ids[0]].state, State::Available);
    assert_eq!(first[&ids[1]].state, State::Merged);
    assert_eq!(first[&ids[2]].state, State::Held);
    assert_eq!(first[&ids[3]].state, State::Available);
    fixture.reads.lock().unwrap().clear();
    let second = compare(&api, "main", &ids, Retained::new(key.clone()))
        .await
        .unwrap();
    assert_eq!(second.len(), 4);
    assert_eq!(
        fixture
            .reads
            .lock()
            .unwrap()
            .iter()
            .filter(|(kind, _)| kind == "commits")
            .count(),
        1,
        "only the fresh base head needs a read when immutable parents are retained"
    );
    fixture
        .refs
        .lock()
        .unwrap()
        .retain(|(name, _)| name != &format!("threads/{}", ids[0]));
    assert!(
        !compare(&api, "main", &ids, Retained::new(key.clone()))
            .await
            .unwrap()
            .contains_key(&ids[0])
    );
    fixture
        .refs
        .lock()
        .unwrap()
        .iter_mut()
        .find(|(name, _)| name == "main")
        .unwrap()
        .1 = sha('e');
    assert_eq!(
        compare(&api, "main", &ids, Retained::new(key.clone()))
            .await
            .unwrap()[&ids[3]]
            .state,
        State::Merged
    );
    fixture.malformed_refs.store(true, Ordering::SeqCst);
    assert!(
        compare(&api, "main", &ids, Retained::new(key.clone()))
            .await
            .is_err()
    );
    fixture.malformed_refs.store(false, Ordering::SeqCst);
    fixture.denied.store(true, Ordering::SeqCst);
    assert!(
        compare(&api, "main", &ids, Retained::new(key))
            .await
            .is_err(),
        "cached parents never authorize a denied head read"
    );
    task.abort();
}

/// A thread made before its base moved shares the base's long history. Proving neither
/// contains the other reads only the commits after their shared ancestry, so a held thread
/// in a long-lived repository still lists instead of exhausting the read budget.
#[tokio::test]
async fn a_held_thread_over_long_shared_history_reads_only_what_diverged() {
    let fixture = Fixture::default();
    let thread = Uuid::from_u128(7);
    let id = |n: u32| format!("{n:040x}");
    let mut parents = HashMap::from([(id(1), vec![])]);
    for n in 2..=2_000 {
        parents.insert(id(n), vec![id(n - 1)]);
    }
    let (main, change) = (id(5_001), id(5_002));
    parents.insert(main.clone(), vec![id(2_000)]);
    parents.insert(change.clone(), vec![id(2_000)]);
    *fixture.parents.lock().unwrap() = parents;
    *fixture.refs.lock().unwrap() =
        vec![("main".into(), main), (format!("threads/{thread}"), change)];
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let router = Router::new()
        .route("/repo/api/refs/branches", get(refs))
        .route("/repo/api/commits", get(commits))
        .with_state(fixture.clone());
    let task = tokio::spawn(async move {
        axum::serve(listener, router).await.unwrap();
    });
    let api = Api {
        base: format!("http://{address}/repo/api/").parse().unwrap(),
        token: "fixture-token".into(),
    };
    let key = (Uuid::new_v4().to_string(), api.base.to_string());
    let branches = compare(&api, "main", &[thread], Retained::new(key))
        .await
        .unwrap();
    assert_eq!(branches[&thread].state, State::Held);
    let reads = fixture
        .reads
        .lock()
        .unwrap()
        .iter()
        .filter(|(kind, _)| kind == "commits")
        .count();
    assert!(reads <= 3, "read {reads} history pages");
    task.abort();
}

fn chain(from: usize, to: usize) -> History {
    let id = |n: usize| format!("{n:040x}");
    History {
        sha: id(to),
        commits: (from..=to)
            .rev()
            .map(|n| Commit {
                sha: id(n),
                parents: if n == 0 { vec![] } else { vec![id(n - 1)] },
            })
            .collect(),
        _more: false,
    }
}

#[test]
fn a_long_history_is_kept_and_a_dropped_read_keeps_what_it_learned() {
    let key = (
        "long-history".to_string(),
        "http://example.test/git/r.git".to_string(),
    );
    {
        let mut read = Retained::new(key.clone());
        assert!(read.parents.is_empty());
        // More commits than the old 4,096-commit cap allowed to be kept.
        read.add(chain(0, 5_000)).unwrap();
        // The read ends here as a timed-out read does: no explicit hand-back.
    }
    let again = cached_graph(&key);
    assert_eq!(again.parents.len(), 5_001);
    assert!(again.bytes > 0);
}

#[test]
fn the_cache_is_bounded_by_size_and_drops_the_least_recently_read() {
    let key = |name: &str| (name.to_string(), String::new());
    let sized = |bytes: usize| Graph {
        bytes,
        ..Graph::default()
    };
    let mut graphs = CachedGraphs::new();
    keep_within_budget(&mut graphs, key("a"), sized(CACHED_BYTES / 2 + 1));
    keep_within_budget(&mut graphs, key("b"), sized(CACHED_BYTES / 4));
    assert_eq!(graphs.len(), 2);
    // Another large graph pushes out the least recently kept one, not the newer small one.
    keep_within_budget(&mut graphs, key("c"), sized(CACHED_BYTES / 2));
    let kept: Vec<_> = graphs.iter().map(|((name, _), _)| name.as_str()).collect();
    assert_eq!(kept, ["b", "c"]);
    // The same repository again replaces itself, and a graph over the whole budget is not kept.
    keep_within_budget(&mut graphs, key("c"), sized(CACHED_BYTES / 4));
    keep_within_budget(&mut graphs, key("huge"), sized(CACHED_BYTES + 1));
    assert_eq!(graphs.len(), 2);
    assert!(graphs.iter().all(|((name, _), _)| name != "huge"));
}

#[test]
fn only_edges_learned_in_a_read_are_left_to_save() {
    let key = ("fresh-edges".to_string(), String::new());
    {
        let mut read = Retained::new(key.clone());
        read.add(chain(0, 3)).unwrap();
        assert_eq!(read.fresh.len(), 4);
    }
    // The kept graph holds them already saved: a later read has nothing fresh until it learns more.
    let mut again = Retained::new(key.clone());
    assert!(again.fresh.is_empty());
    again.add(chain(0, 5)).unwrap();
    assert_eq!(
        again.fresh,
        vec![format!("{:040x}", 5), format!("{:040x}", 4)]
    );
    // Loading from the store adds known edges without marking them fresh, and refuses bad ones.
    let mut loaded = Graph::default();
    loaded.insert(sha('a'), vec![], false).unwrap();
    assert!(loaded.fresh.is_empty());
    assert!(loaded.insert(sha('a'), vec![sha('b')], false).is_err());
    assert!(loaded.insert("not-a-sha".into(), vec![], false).is_err());
}

fn listed(head: char) -> HashMap<Uuid, Branch> {
    HashMap::from([(
        Uuid::nil(),
        Branch {
            head: sha(head),
            base: sha('a'),
            state: State::Available,
        },
    )])
}

#[tokio::test]
async fn an_unchanged_list_asks_our_git_nothing_and_a_push_shows_in_the_next_one() {
    let key = |name: &str| {
        (
            name.to_string(),
            String::new(),
            "main".to_string(),
            vec![Uuid::nil()],
        )
    };
    let calls = std::sync::atomic::AtomicUsize::new(0);
    let read = |head: char| {
        let calls = &calls;
        move || async move {
            calls.fetch_add(1, Ordering::SeqCst);
            Ok(listed(head))
        }
    };
    let age = Duration::from_secs(30);
    // First list asks Our Git. Polls at the same version ask nothing, whatever Our Git would say.
    let first = through_listed(key("polls"), Some(7), age, read('b'))
        .await
        .unwrap();
    assert_eq!(first[&Uuid::nil()].head, sha('b'));
    for _ in 0..3 {
        let again = through_listed(key("polls"), Some(7), age, read('c'))
            .await
            .unwrap();
        assert_eq!(again[&Uuid::nil()].head, sha('b'));
    }
    assert_eq!(calls.load(Ordering::SeqCst), 1);
    // A push moves the version: the next list asks Our Git and shows the new head.
    let pushed = through_listed(key("polls"), Some(8), age, read('c'))
        .await
        .unwrap();
    assert_eq!(pushed[&Uuid::nil()].head, sha('c'));
    assert_eq!(calls.load(Ordering::SeqCst), 2);
    // Another repository or thread set is its own entry.
    through_listed(key("other"), Some(8), age, read('d'))
        .await
        .unwrap();
    assert_eq!(calls.load(Ordering::SeqCst), 3);
    // Past the safety-net age a poll asks Our Git again, so a push that bypassed Studio shows.
    let aged = through_listed(key("polls"), Some(8), Duration::ZERO, read('e'))
        .await
        .unwrap();
    assert_eq!(aged[&Uuid::nil()].head, sha('e'));
    assert_eq!(calls.load(Ordering::SeqCst), 4);
    // An unreadable version is never trusted, and nothing is kept under it.
    through_listed(key("blind"), None, age, read('f'))
        .await
        .unwrap();
    through_listed(key("blind"), None, age, read('f'))
        .await
        .unwrap();
    assert_eq!(calls.load(Ordering::SeqCst), 6);
    // A failed read keeps nothing.
    let failed = through_listed(key("fail"), Some(1), age, || async {
        Err(invalid("fixture"))
    })
    .await;
    assert!(failed.is_err());
    through_listed(key("fail"), Some(1), age, read('g'))
        .await
        .unwrap();
    assert_eq!(calls.load(Ordering::SeqCst), 7);
}
