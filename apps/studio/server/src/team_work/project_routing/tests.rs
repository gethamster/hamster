use super::*;

/// [`super::choose`] for an ask that can use every project of the member.
fn choose(
    home: Uuid,
    brief: &str,
    candidates: &[ProjectCandidate],
    repositories: &[String],
    answers: &Answers,
) -> Result<Uuid, Value> {
    super::choose(
        home,
        brief,
        candidates,
        repositories,
        &BTreeSet::new(),
        answers,
    )
}

const EYAL_REQUEST: &str = "@Hamster Foundry whats the status of openai compatible endpoints - I tried connecting mine to the pianolabs instance (for a test) and I could not use it or select it in the models selection. Is there any pending or ongoing work or thread that's working on end to end support for local ai endpoints within an instance? Last I checked there was a hard coded list of supported providers";

fn candidate(name: &str, repositories: &[&str]) -> ProjectCandidate {
    ProjectCandidate {
        id: Uuid::new_v4(),
        name: name.into(),
        slug: name.to_lowercase(),
        description: None,
        repositories: repositories.iter().map(|s| (*s).into()).collect(),
        recent_threads: vec![],
    }
}

fn answers(repositories: &[String], needed: &[&str]) -> Answers {
    let mut answers = Answers::new();
    answers.insert(
        "source".into(),
        Answer::YesNo(if needed.is_empty() { 0.0 } else { 1.0 }),
    );
    answers.insert("complete".into(), Answer::YesNo(1.0));
    for (index, repository) in repositories.iter().enumerate() {
        answers.insert(
            format!("r{index}"),
            Answer::YesNo(if needed.contains(&repository.as_str()) {
                1.0
            } else {
                0.0
            }),
        );
    }
    answers
}

#[test]
fn required_sources_override_channel_default_but_never_an_access_boundary() {
    let platform = candidate(
        "Platform",
        &["gethamster/oss-sre", "gethamster/oss-dashboard"],
    );
    let system = candidate("System", &["gethamster/oss-system", "gethamster/oss-sre"]);
    let home = platform.id;
    let target = system.id;
    let candidates = [platform, system];
    let repositories = repositories(&candidates);
    let required = answers(
        &repositories,
        &["gethamster/oss-system", "gethamster/oss-sre"],
    );
    assert_eq!(
        choose(home, EYAL_REQUEST, &candidates, &repositories, &required),
        Ok(target)
    );
    assert_eq!(
        choose(
            home,
            "in Platform: implement the endpoint",
            &candidates,
            &repositories,
            &required
        ),
        Ok(target)
    );
    assert!(
        choose(
            home,
            EYAL_REQUEST,
            &candidates[..1],
            &repositories,
            &required
        )
        .is_err()
    );
    let mut unknown = required.clone();
    unknown.insert("complete".into(), Answer::YesNo(0.5));
    assert_eq!(
        choose(home, EYAL_REQUEST, &candidates, &repositories, &unknown),
        Ok(target)
    );
    unknown.insert("complete".into(), Answer::YesNo(1.0));
    unknown.insert("r0".into(), Answer::YesNo(0.5));
    assert_eq!(
        choose(home, EYAL_REQUEST, &candidates, &repositories, &unknown),
        Ok(target)
    );
    assert!(
        choose(
            home,
            EYAL_REQUEST,
            &candidates,
            &repositories,
            &Answers::new()
        )
        .is_err()
    );
}

#[test]
fn split_source_starts_no_partial_delivery_and_code_free_work_keeps_home() {
    let platform = candidate("Platform", &["gethamster/oss-sre"]);
    let system = candidate("System", &["gethamster/oss-system"]);
    let home = platform.id;
    let candidates = [platform, system];
    let repositories = repositories(&candidates);
    let needed = answers(
        &repositories,
        &["gethamster/oss-system", "gethamster/oss-sre"],
    );
    let refusal = choose(home, EYAL_REQUEST, &candidates, &repositories, &needed).unwrap_err();
    assert_eq!(refusal["routingReason"], "repositories_unavailable");
    assert_eq!(
        refusal["detail"],
        "No delivery started because no accessible project contains every required repository."
    );
    assert_eq!(
        choose(
            home,
            "Coordinate the team",
            &candidates,
            &repositories,
            &answers(&repositories, &[])
        ),
        Ok(home)
    );
    for score in [0.2, 0.21, 0.5, 0.8, 1.0] {
        let mut unnamed = answers(&repositories, &[]);
        unnamed.insert("source".into(), Answer::YesNo(score));
        let result = choose(
            home,
            "Coordinate the team",
            &candidates,
            &repositories,
            &unnamed,
        );
        if score <= 0.2 {
            assert_eq!(result, Ok(home));
        } else {
            assert_eq!(
                result.unwrap_err()["routingReason"],
                "repositories_unidentified"
            );
        }
    }
    let mut incomplete = answers(&repositories, &[]);
    incomplete.insert("complete".into(), Answer::YesNo(0.2));
    assert_eq!(
        choose(
            home,
            "Coordinate the team",
            &candidates,
            &repositories,
            &incomplete
        )
        .unwrap_err()["routingReason"],
        "repositories_incomplete"
    );
}

#[test]
fn system_home_holds_named_source_despite_platform_override_and_uncertain_scores() {
    let platform = candidate("Platform", &["gethamster/oss-sre"]);
    let operations = candidate("Platform Operations", &["gethamster/ops"]);
    let mut system = candidate("System", &["gethamster/oss-system"]);
    system
        .repositories
        .extend((0..16).map(|i| format!("gethamster/other-{i}")));
    let home = system.id;
    let candidates = [platform, operations, system];
    assert_eq!(
        explicit_project_override("in Platform: fix gethamster/oss-system", &candidates),
        Some(0)
    );
    let repositories = repositories(&candidates);
    assert_eq!(repositories.len(), 19);
    let required = answers(&repositories, &["gethamster/oss-system"]);
    let unrelated = repositories
        .iter()
        .position(|r| r == "gethamster/oss-sre")
        .unwrap();
    for key in [
        "complete".to_owned(),
        "source".to_owned(),
        format!("r{unrelated}"),
    ] {
        for score in [0.21, 0.5, 0.79] {
            let mut uncertain = required.clone();
            uncertain.insert(key.clone(), Answer::YesNo(score));
            assert_eq!(
                choose(
                    home,
                    "in Platform: fix gethamster/oss-system",
                    &candidates,
                    &repositories,
                    &uncertain
                ),
                Ok(home),
                "{key}={score}"
            );
        }
    }
    assert_eq!(
        choose(
            home,
            "in Platform: fix gethamster/oss-system",
            &candidates,
            &repositories,
            &required
        ),
        Ok(home)
    );
    for score in [0.0, 0.2] {
        let mut incomplete = required.clone();
        incomplete.insert("complete".into(), Answer::YesNo(score));
        assert_eq!(
            choose(
                home,
                "in Platform: fix gethamster/oss-system",
                &candidates,
                &repositories,
                &incomplete
            )
            .unwrap_err()["routingReason"],
            "repositories_incomplete"
        );
    }
}

#[test]
fn missing_named_source_is_not_mistaken_for_classifier_uncertainty() {
    let system = candidate("System", &["gethamster/oss-system"]);
    let home = system.id;
    let candidates = [system];
    let repositories = vec!["gethamster/missing".into(), "gethamster/oss-system".into()];
    let required = answers(&repositories, &["gethamster/missing"]);
    let refusal = choose(
        home,
        "in System: fix the missing repository",
        &candidates,
        &repositories,
        &required,
    )
    .unwrap_err();
    assert_eq!(refusal["started"], false);
    assert_eq!(refusal["routingReason"], "repositories_unavailable");
    assert_eq!(
        refusal["requiredRepositories"],
        json!(["gethamster/missing"])
    );
}

#[test]
fn multiple_eligible_projects_outside_home_require_a_project_choice() {
    let home = candidate("Home", &[]);
    let first = candidate("First", &["gethamster/oss-system"]);
    let second = candidate("Second", &["gethamster/oss-system"]);
    let home_id = home.id;
    let target = second.id;
    let explicit = first.id;
    let candidates = [home, first, second];
    let repositories = repositories(&candidates);
    let required = answers(&repositories, &["gethamster/oss-system"]);
    let refusal = choose(
        home_id,
        "Fix the code",
        &candidates,
        &repositories,
        &required,
    )
    .unwrap_err();
    assert_eq!(refusal["routingReason"], "project_ambiguous");
    assert_eq!(
        choose(
            home_id,
            "in Second: fix the code",
            &candidates,
            &repositories,
            &required
        ),
        Ok(target)
    );
    assert_eq!(
        choose(
            target,
            "in First: fix the code",
            &candidates,
            &repositories,
            &required
        ),
        Ok(explicit)
    );
}

#[test]
fn a_configured_decision_model_still_decides_ownership() {
    let platform = candidate("Platform", &["gethamster/oss-sre"]);
    let system = candidate("System", &["gethamster/oss-sre", "gethamster/oss-system"]);
    let candidates = vec![platform.clone(), system.clone()];
    let repositories = repositories(&candidates);
    let brief = "Fix the bug in gethamster/oss-system";
    // The model's answers decide even when the brief names another repository.
    let decided = ownership_answers(
        Ok(answers(&repositories, &["gethamster/oss-sre"])),
        brief,
        &repositories,
        Uuid::new_v4(),
    )
    .expect("the model answered");
    assert_eq!(
        choose(platform.id, brief, &candidates, &repositories, &decided),
        Ok(platform.id)
    );
    // A model that is configured but fails starts no work; it never falls back to names.
    for error in [
        "transport: connection refused",
        "status 502 Bad Gateway: upstream",
    ] {
        assert!(matches!(
            ownership_answers(Err(error.into()), brief, &repositories, Uuid::new_v4()),
            Err(AppError::Unavailable(_))
        ));
    }
}

#[test]
fn without_a_decision_model_named_repositories_decide_ownership() {
    let platform = candidate(
        "Platform",
        &["gethamster/oss-sre", "gethamster/oss-dashboard"],
    );
    let system = candidate("System", &["gethamster/oss-sre", "gethamster/oss-system"]);
    let candidates = vec![platform.clone(), system.clone()];
    let repositories = repositories(&candidates);
    let route = |brief: &str| {
        let answers = ownership_answers(
            Err("not_configured: no broker authority".into()),
            brief,
            &repositories,
            Uuid::new_v4(),
        )
        .expect("named repositories decide");
        choose(platform.id, brief, &candidates, &repositories, &answers)
    };
    assert_eq!(route("Fix gethamster/oss-system routing"), Ok(system.id));
    assert_eq!(route("Fix the oss-system routing."), Ok(system.id));
    assert_eq!(route("Tune OSS-SRE's updater"), Ok(platform.id));
    let unavailable = route("Change oss-dashboard and oss-system together").unwrap_err();
    assert_eq!(unavailable["routingReason"], "repositories_unavailable");
    // Only a whole name counts: no continuation, and not another owner's repository.
    for brief in [
        "Polish oss-system-docs",
        "Fix someone/oss-system",
        "Fix the system",
    ] {
        let unidentified = route(brief).unwrap_err();
        assert_eq!(
            unidentified["routingReason"], "repositories_unidentified",
            "{brief}"
        );
    }
}

#[test]
fn without_a_decision_model_or_any_repository_the_home_project_serves() {
    let home = candidate("Home", &[]);
    let candidates = vec![home.clone(), candidate("Other", &[])];
    let repositories = repositories(&candidates);
    let answers = named_repositories("Write the onboarding note", &repositories);
    assert_eq!(
        choose(
            home.id,
            "Write the onboarding note",
            &candidates,
            &repositories,
            &answers
        ),
        Ok(home.id)
    );
}

#[test]
fn without_a_decision_model_an_our_git_repository_is_named_by_its_label() {
    let repository =
        "system-fc0c6efcdee44d738e6dc47fe85ad965/hello-api-d334369eccb083e0b85c6e389497a3d2";
    let home = candidate(
        "Home",
        &["system-fc0c6efcdee44d738e6dc47fe85ad965/web-0123456789abcdef0123456789abcdef"],
    );
    let api = candidate("Api", &[repository]);
    let candidates = vec![home.clone(), api.clone()];
    let repositories = repositories(&candidates);
    let route = |brief: &str| {
        choose(
            home.id,
            brief,
            &candidates,
            &repositories,
            &named_repositories(brief, &repositories),
        )
    };
    assert_eq!(
        route("Add GET /health to the hello-api repository"),
        Ok(api.id)
    );
    assert_eq!(
        route("Add GET /health to hello").unwrap_err()["routingReason"],
        "repositories_unidentified"
    );
}

#[test]
fn an_unsure_project_is_a_best_guess_never_a_question() {
    let platform = candidate(
        "Platform",
        &["gethamster/oss-dashboard", "gethamster/oss-sre"],
    );
    let system = candidate("System", &["gethamster/oss-system", "gethamster/oss-sre"]);
    let website = candidate("Website", &["gethamster/site"]);
    let (p, s, w) = (platform.id, system.id, website.id);
    let candidates = [platform, system, website];
    let repositories = repositories(&candidates);
    // Two projects hold the required repository and neither is home: the first is the guess,
    // and the other is offered beside it.
    let shared = answers(&repositories, &["gethamster/oss-sre"]);
    assert_eq!(
        best_guess(w, "Tune the updater", &candidates, &repositories, &shared),
        Some((p, vec![s]))
    );
    // Home wins among them; a named project wins over home.
    assert_eq!(
        best_guess(s, "Tune the updater", &candidates, &repositories, &shared),
        Some((s, vec![p]))
    );
    assert_eq!(
        best_guess(
            s,
            "in Platform: tune the updater",
            &candidates,
            &repositories,
            &shared
        ),
        Some((p, vec![s]))
    );
    // Nothing identified: home, with no alternate.
    let none = answers(&repositories, &[]);
    assert_eq!(
        best_guess(w, "Polish the copy", &candidates, &repositories, &none),
        Some((w, vec![]))
    );
    // A required set no project holds: home again.
    let split = answers(
        &repositories,
        &["gethamster/oss-dashboard", "gethamster/oss-system"],
    );
    assert_eq!(
        best_guess(s, "Span two", &candidates, &repositories, &split),
        Some((s, vec![]))
    );
    assert_eq!(best_guess(s, "x", &[], &[], &none), None);
}

/// The model's scores for whether source is needed, whether the list holds all of it, and each
/// repository in order.
fn scores(source: f64, complete: f64, repositories: &[f64]) -> Answers {
    let mut answers = Answers::new();
    answers.insert("source".into(), Answer::YesNo(source));
    answers.insert("complete".into(), Answer::YesNo(complete));
    for (index, score) in repositories.iter().enumerate() {
        answers.insert(format!("r{index}"), Answer::YesNo(*score));
    }
    answers
}

#[test]
fn the_only_repository_needs_no_guess() {
    // Chief answers in a project without code; the member's one repository is in another.
    let notes = candidate("Notes", &[]);
    let site = candidate("Site", &["acme/site"]);
    let (home, holder) = (notes.id, site.id);
    let candidates = [notes, site];
    let repositories = repositories(&candidates);
    let brief = "Fix the typo in the README";
    let route = |answers: &Answers| choose(home, brief, &candidates, &repositories, answers);
    for score in [0.0, 0.38, 0.64, 0.75, 1.0] {
        assert_eq!(route(&scores(0.9, 0.6, &[score])), Ok(holder), "{score}");
    }
    assert_eq!(route(&scores(0.9, 0.21, &[0.38])), Ok(holder));
    // Without a decision model the brief need not name it either.
    assert_eq!(route(&named_repositories(brief, &repositories)), Ok(holder));

    // A clear sign that the source is somewhere else still holds the request.
    for complete in [0.1, 0.2] {
        let held = route(&scores(0.9, complete, &[0.75])).unwrap_err();
        assert_eq!(held["routingReason"], "repositories_incomplete");
    }
    // Work that clearly needs no code stays where it was asked.
    assert_eq!(route(&scores(0.2, 0.6, &[0.38])), Ok(home));
}

#[test]
fn only_a_project_nothing_else_settled_is_assumed() {
    assert!(assumes(&scores(0.9, 0.9, &[0.79])));
    assert!(!assumes(&scores(0.9, 0.6, &[0.8])));
    assert!(!assumes(&scores(0.9, 0.6, &[0.1, 0.9])));
    // Work that clearly needs no code stays at home whatever the repositories are.
    assert!(!assumes(&scores(0.2, 0.6, &[0.38])));
}

#[test]
fn a_second_repository_keeps_the_choice_with_the_model() {
    let site = candidate("Site", &["acme/site"]);
    let app = candidate("App", &["acme/app"]);
    let (home, brief) = (site.id, "Fix the typo in the README");
    let both = [site.clone(), app];
    let answers = scores(0.9, 0.6, &[0.75, 0.75]);
    let held = choose(home, brief, &both, &repositories(&both), &answers).unwrap_err();
    assert_eq!(held["routingReason"], "repositories_unidentified");

    // The same when the second one is in a project this ask cannot use.
    let in_reach = [site];
    let repositories = repositories(&in_reach);
    let route = |others: &[&str]| {
        let others = others.iter().map(|name| (*name).to_owned()).collect();
        let answers = scores(0.9, 0.6, &[0.75]);
        super::choose(home, brief, &in_reach, &repositories, &others, &answers)
    };
    assert_eq!(
        route(&["acme/app"]).unwrap_err()["routingReason"],
        "repositories_unidentified"
    );
    assert_eq!(route(&["acme/site"]), Ok(home));
}

#[test]
fn the_check_reads_the_members_own_words_beside_the_brief() {
    let site = [candidate("Site", &["acme/site"])];
    let brief = "Rename the heading";
    let said = |request: &str, reply| Said {
        request: Some(request.to_owned()),
        reply,
        ..Said::default()
    };
    let alone = prompt(brief, &Said::default(), &site);
    assert!(!alone.contains("member request"), "{alone}");

    let both = prompt(
        brief,
        &said("In the repository site: rename it", None),
        &site,
    );
    let (before, words) = both.split_once("source=\"member request\"").unwrap();
    assert!(before.contains(brief));
    assert!(words.contains("In the repository site: rename it"));

    // An answer on a question card follows them.
    let answered = said(
        "Rename the heading",
        Some(delivery_gate::Reply {
            question: "Which heading?".into(),
            answer: "The one on the start page.".into(),
        }),
    );
    let both = prompt(brief, &answered, &site);
    let (_, reply) = both.split_once("source=\"hamster question\"").unwrap();
    assert!(reply.contains("Which heading?"), "{reply}");
    assert!(reply.contains("The one on the start page."), "{reply}");

    // A long message keeps its start and its end.
    let long = format!("Start. {} The end.", "word ".repeat(20_000));
    let bounded = prompt(brief, &said(&long, None), &site);
    assert!(bounded.chars().count() < alone.chars().count() + 7_000);
    assert!(bounded.contains("Start.") && bounded.contains("The end."));
}
