use super::*;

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
