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
    assert!(
        choose(
            home,
            "in Platform: implement the endpoint",
            &candidates,
            &repositories,
            &required
        )
        .is_err()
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
        choose(home, EYAL_REQUEST, &candidates, &repositories, &unknown).unwrap_err()["started"],
        false
    );
    unknown.insert("complete".into(), Answer::YesNo(1.0));
    unknown.insert("r0".into(), Answer::YesNo(0.5));
    assert!(choose(home, EYAL_REQUEST, &candidates, &repositories, &unknown).is_err());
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
    assert!(choose(home, EYAL_REQUEST, &candidates, &repositories, &needed).is_err());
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
}
