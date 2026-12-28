use super::*;
use crate::evidence_support::readable;
use crate::knowledge_files::okf::{Avoid, TermSpec};
use crate::vocabulary::evidence::{EXCERPT, Written};
use crate::vocabulary::verify::{Evidence, Neighbour};

fn told(text: impl Into<String>) -> Evidence {
    let id = Uuid::new_v4();
    Evidence {
        id,
        reference: format!("message:{id}"),
        private: false,
        written: Written::Person,
        text: text.into(),
    }
}

fn known(preferred: &str, definition: &str) -> Current {
    Current {
        id: Uuid::new_v4(),
        path: format!("vocabulary/{}.md", preferred.replace(' ', "-")),
        sha: "a".repeat(64),
        spec: TermSpec {
            origin: Origin::Learned,
            preferred: preferred.into(),
            aliases: Vec::new(),
            avoid: Vec::new(),
            definition: definition.into(),
            identity: None,
            states: Vec::new(),
            represents: Vec::new(),
            relations: Vec::new(),
            instruction: None,
        },
        sources: Vec::new(),
    }
}

/// `count` terms with two-word names no text below uses.
fn vocabulary(count: usize) -> Vec<Current> {
    (0..count)
        .map(|n| {
            known(
                &format!("Ledger{} basket{}", n / 20, n % 20),
                "What one team keeps for one account, from the day it is opened until it is closed.",
            )
        })
        .collect()
}

fn context(evidence: Vec<Evidence>, terms: Vec<Current>) -> RunContext {
    RunContext {
        evidence,
        terms: terms.into_iter().map(|t| (t.id, t)).collect(),
        ..RunContext::default()
    }
}

fn snapshot(context: &RunContext) -> Value {
    render(context, Uuid::new_v4(), Some(Uuid::new_v4()), None).expect("a snapshot")
}

fn full(answer: &Value) -> Vec<&str> {
    answer["terms"]
        .as_array()
        .unwrap()
        .iter()
        .map(|t| t["preferred"].as_str().unwrap())
        .collect()
}

#[test]
fn a_small_vocabulary_is_given_whole() {
    let ctx = context(vec![told("A crew ships a slice.")], vocabulary(40));
    let answer = snapshot(&ctx);
    assert_eq!(full(&answer).len(), 40);
    assert!(answer.get("moreTerms").is_none() && answer.get("leftOut").is_none());
}

/// The names of the steps an answer offers.
fn steps(answer: &Value) -> Vec<&str> {
    answer["proposalShape"]["operations"]
        .as_array()
        .unwrap()
        .iter()
        .map(|o| o["op"].as_str().unwrap())
        .collect()
}

#[test]
fn only_a_term_in_review_says_what_may_be_taken_from_it() {
    let terms = vocabulary(2);
    let (reviewed, other) = (terms[0].id, terms[1].id);
    let mut ctx = context(vec![told("A crew ships a slice.")], terms);
    ctx.review = [reviewed].into();
    ctx.quiet = [reviewed, other].into();
    ctx.dangling_twice = [reviewed, other]
        .map(|id| (id, BTreeSet::from(["table:gone".to_owned()])))
        .into();
    let asked = [reviewed.to_string(), other.to_string()];
    for answer in [snapshot(&ctx), details(&ctx, Uuid::new_v4(), &asked)] {
        let given = |id: Uuid| {
            let terms = answer["terms"].as_array().unwrap();
            terms.iter().find(|t| t["id"] == json!(id)).unwrap().clone()
        };
        assert_eq!(given(reviewed)["danglingTwice"], json!(["table:gone"]));
        assert_eq!(given(reviewed)["quiet"], json!(true));
        for field in ["danglingTwice", "quiet", "withdrawnOnly"] {
            assert!(given(other).get(field).is_none(), "{field}");
        }
    }
}

#[test]
fn a_run_without_a_review_is_offered_no_step_that_needs_one() {
    let mut ctx = context(vec![told("A crew ships a slice.")], vocabulary(2));
    let learns = snapshot(&ctx);
    for step in ["dropAnchor", "retireTerm", "reviewed"] {
        assert!(!steps(&learns).contains(&step), "{step}");
    }
    for step in ["createTerm", "reviseTerm", "mergeTerms", "relateTerms"] {
        assert!(steps(&learns).contains(&step), "{step}");
    }
    ctx.review = ctx.terms.keys().copied().collect();
    let reviews = snapshot(&ctx);
    assert_eq!(steps(&reviews).len(), 8);
}

#[test]
fn an_answer_says_where_places_come_from() {
    let ctx = context(vec![told("A crew ships a slice.")], Vec::new());
    let shape = &snapshot(&ctx)["proposalShape"]["operations"];
    for places in [
        &shape[0]["term"]["represents"],
        &shape[1]["patch"]["addRepresents"],
    ] {
        assert!(places.to_string().contains("candidateAnchors"), "{places}");
    }
}

#[test]
fn a_large_vocabulary_keeps_every_text_and_names_the_terms_it_leaves_out() {
    let texts: Vec<Evidence> = (0..20)
        .map(|n| told(format!("Text {n} says the crew opens the Museum window. ").repeat(20)))
        .collect();
    let mut terms = vocabulary(400);
    let named = known("Museum window", "The time a museum is open.");
    let mut shares = known("Museum shop", "Where a museum sells things.");
    shares.spec.avoid = vec![Avoid {
        name: "gift stall".into(),
        reason: "old".into(),
    }];
    let to_review = terms[399].id;
    terms.extend([named, shares]);
    let mut ctx = context(texts.clone(), terms);
    ctx.review = [to_review].into();

    let answer = snapshot(&ctx);
    assert!(size(&answer) <= SNAPSHOT_BYTES, "{}", size(&answer));
    let evidence = answer["evidence"].as_array().unwrap();
    assert_eq!(evidence.len(), 20);
    for (given, text) in evidence.iter().zip(&texts) {
        assert_eq!(given["evidenceId"], json!(text.id));
        assert_eq!(given["text"], json!(text.text), "no text is cut");
    }
    // The term to review, the one the texts name and the one that shares a word with them.
    assert_eq!(
        full(&answer),
        ["Ledger19 basket19", "Museum window", "Museum shop"]
    );
    let more = &answer["moreTerms"];
    assert_eq!(more["names"].as_array().unwrap().len(), 399);
    assert_eq!(more["notListed"], 0);
    assert!(more["how"].as_str().unwrap().contains("`terms`"));
}

#[test]
fn starter_terms_come_after_the_terms_that_share_a_word_with_a_text() {
    let mut terms = vocabulary(400);
    terms.extend((0..80).map(|n| {
        let mut starter = known(
            &format!("Anchor{n}"),
            &"What a new project starts with. ".repeat(6),
        );
        starter.spec.origin = Origin::Seed;
        starter
    }));
    terms.push(known("Museum shop", "Where a museum sells things."));
    let ctx = context(vec![told("The museum opens at nine.")], terms);
    let answer = snapshot(&ctx);
    let full = full(&answer);
    assert_eq!(full[0], "Museum shop");
    assert!(full.len() > 1 && full[1..].iter().all(|n| n.starts_with("Anchor")));
}

#[test]
fn what_cannot_even_be_named_is_counted() {
    let ctx = context(vec![told("A crew ships a slice.")], vocabulary(5_000));
    let answer = snapshot(&ctx);
    assert!(size(&answer) <= SNAPSHOT_BYTES, "{}", size(&answer));
    let more = &answer["moreTerms"];
    let names = more["names"].as_array().unwrap().len();
    assert!(names > 1_000, "{names}");
    assert_eq!(names as u64 + more["notListed"].as_u64().unwrap(), 5_000);
}

/// The most every part can hold, in text that takes the most bytes.
#[test]
fn the_largest_material_fits_and_keeps_every_text() {
    for filler in ["\u{1}", "\"\\\n", "語", "😀", "plain words "] {
        let long = filler.repeat(2_000);
        let mut terms: Vec<Current> = (0..1_000)
            .map(|n| {
                let mut t = known(&format!("{n} {}", filler.repeat(60)), &long);
                t.spec.aliases = (0..10)
                    .map(|a| format!("{a} {}", filler.repeat(60)))
                    .collect();
                t.spec.represents = vec![format!("code:{}", filler.repeat(200)); 10];
                t
            })
            .collect();
        terms.extend(vocabulary(100));
        let review = terms
            .iter()
            .take(verify::REVIEW_SLICE)
            .map(|t| t.id)
            .collect();
        let long: String = long.chars().take(EXCERPT).collect();
        let waiting: Vec<Evidence> = (0..20).map(|_| told(long.clone())).collect();
        let taken = readable(waiting.iter().map(|e| (e.id, e.text.clone())).collect());
        let texts: Vec<Evidence> = waiting.into_iter().take(taken.len()).collect();
        let mut ctx = context(texts, terms);
        ctx.review = review;
        ctx.candidates = (0..120)
            .map(|n| format!("code:{n}{}", filler.repeat(300)))
            .collect();
        ctx.neighbours = (0..50)
            .map(|_| Neighbour {
                project: Uuid::new_v4(),
                project_name: filler.repeat(100),
                id: Uuid::new_v4(),
                names: vec![filler.repeat(64); 11],
            })
            .collect();
        let refused = json!(vec![
            json!({"code":"bounds","detail":filler.repeat(500)});
            40
        ]);
        let answer = render(&ctx, Uuid::new_v4(), None, Some(refused)).expect("a snapshot");
        assert!(
            size(&answer) <= SNAPSHOT_BYTES,
            "{filler:?}: {}",
            size(&answer)
        );
        let evidence = answer["evidence"].as_array().unwrap();
        assert!(evidence.len() >= 2, "{filler:?}");
        assert_eq!(evidence.len(), taken.len(), "{filler:?}");
        assert!(
            evidence.iter().all(|e| e["text"] == json!(long)),
            "{filler:?}"
        );
        assert!(answer["proposalShape"]["noChange"].is_object());
    }
}

#[test]
fn texts_that_do_not_fit_give_no_snapshot() {
    let ctx = context(vec![told("x".repeat(SNAPSHOT_BYTES))], vocabulary(3));
    assert!(render(&ctx, Uuid::new_v4(), None, None).is_none());
}

#[test]
fn a_term_people_made_is_never_shown_as_unused() {
    let mut made = known("Crew", "The group that ships a slice.");
    made.spec.origin = Origin::Human;
    let learned = known("Slice", "One part of the work.");
    let ids = [made.id, learned.id];
    let mut ctx = context(vec![told("A crew ships a slice.")], vec![made, learned]);
    ctx.review = ids.into();
    ctx.quiet = ids.into();
    ctx.withdrawn = ids.into();

    let whole = snapshot(&ctx);
    let asked = details(
        &ctx,
        Uuid::new_v4(),
        &["Crew".to_owned(), "Slice".to_owned()],
    );
    for answer in [whole, asked] {
        for (name, unused) in [("Crew", false), ("Slice", true)] {
            let terms = answer["terms"].as_array().unwrap();
            let term = terms.iter().find(|t| t["preferred"] == name).unwrap();
            assert_eq!(term["quiet"], unused, "{term}");
            assert_eq!(term["withdrawnOnly"], unused, "{term}");
        }
    }
}

#[test]
fn a_term_left_out_is_read_by_name_id_or_path() {
    let mut terms = vocabulary(400);
    terms[7].spec.aliases = vec!["Open tab".into()];
    let ctx = context(vec![told("A crew ships a slice.")], terms.clone());
    let run = Uuid::new_v4();
    let asked = [
        "open  TAB".to_owned(),
        terms[8].id.to_string(),
        terms[9].path.clone(),
        "Nobody knows it".to_owned(),
    ];
    let answer = details(&ctx, run, &asked);
    let mut found = full(&answer);
    found.sort_unstable();
    assert_eq!(
        found,
        ["Ledger0 basket7", "Ledger0 basket8", "Ledger0 basket9"]
    );
    assert_eq!(answer["terms"][0]["expectedSha"], json!("a".repeat(64)));
    assert_eq!(answer["notFound"], json!(["Nobody knows it"]));
    assert_eq!(answer["tooMany"], 0);

    assert!(check_asked(&asked).is_ok());
    assert!(check_asked(&vec!["x".to_owned(); ASKED + 1]).is_err());
    assert!(check_asked(&["x".repeat(ASKED_CHARS + 1)]).is_err());
}

#[test]
fn many_terms_with_one_name_still_fit_one_answer() {
    let mut terms = vocabulary(400);
    for t in &mut terms {
        t.spec.aliases = vec!["Shared".into()];
    }
    let ctx = context(Vec::new(), terms);
    let answer = details(&ctx, Uuid::new_v4(), &["shared".to_owned()]);
    assert!(size(&answer) <= SNAPSHOT_BYTES, "{}", size(&answer));
    let given = full(&answer).len() as u64;
    assert_eq!(given + answer["tooMany"].as_u64().unwrap(), 400);
}
