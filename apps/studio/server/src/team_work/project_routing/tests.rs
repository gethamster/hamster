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
