//! What one private memory run is given to read. All of it must reach the model, above all the
//! texts to learn from: the run's answer deletes them. When not all facts fit, those that share
//! words with the texts stay in full and the others are named; a second call reads any of them.
use super::{
    document::Fact,
    dreaming::{Excerpt, MAX_CHANGES, MAX_LESSONS},
};
use crate::evidence_support::{SNAPSHOT_BYTES, normalize, size, within, words};
use chrono::Utc;
use serde_json::{Value, json};
use std::cmp::Reverse;
use uuid::Uuid;

/// Bytes of facts in full once not everything fits.
const FULL_FACTS_BYTES: usize = 20 * 1024;

const MORE_FACTS: &str = "The person also has these facts, given by title only so that this answer reaches you whole. To read some in full, call memory_dream_snapshot again with this runId and `facts`: their titles. Do that before you create a fact one of them may already state. If the tool takes no `facts`, leave these facts as they are.";

fn full(f: &Fact) -> Value {
    json!({"factId":f.meta.fact,"version":f.meta.version,"origin":f.meta.origin.as_str(),
        "protected":f.meta.protected,"title":f.title,"body":f.body,"validUntil":f.meta.valid_until})
}

/// The run's snapshot, or nothing when its texts are too large for one: the model must not be given
/// part of them.
pub(super) fn render(
    run: Uuid,
    revision: Option<Uuid>,
    evidence: &[Excerpt],
    facts: &[Fact],
) -> Option<Value> {
    // The texts come first, so that whatever is cut one day, it is not the texts.
    let answer = |facts: Vec<Value>| {
        json!({
            "runId": run,
            "revision": revision,
            "today": Utc::now().date_naive(),
            "evidence": evidence.iter().map(|e| json!({"evidenceId":e.id,"kind":"human_message","capturedAt":e.captured,"text":e.text})).collect::<Vec<_>>(),
            "limits": {"maxChanges":MAX_CHANGES,"maxLessons":MAX_LESSONS},
            "proposalShape": {
                "changes":[
                    {"action":"create","title":"short label","body":"one durable fact","evidence":["evidenceId"],"validUntil":"YYYY-MM-DD (optional)","supersedes":["factId retired in this proposal (optional)"]},
                    {"action":"update","factId":"…","expectedVersion":1,"title":"…","body":"…","evidence":["evidenceId"]},
                    {"action":"retire","factId":"…","expectedVersion":1,"reason":"…","evidence":["evidenceId"]}],
                "lessons":[{"title":"…","body":"reusable practice","appliesTo":["the work it changes (required)"],"evidence":["evidenceId"]}],
                "noChange":{"reason":"why nothing durable was found"}
            },
            "facts": facts,
        })
    };
    let whole = answer(facts.iter().map(full).collect());
    if size(&whole) <= SNAPSHOT_BYTES {
        return Some(whole);
    }

    let finish = |facts: Vec<Value>, titles: Vec<Value>, not_listed: usize| {
        let mut answer = answer(facts);
        answer["moreFacts"] = json!({"how":MORE_FACTS,"notListed":not_listed,"titles":titles});
        answer
    };
    let said = words(
        &evidence
            .iter()
            .map(|e| e.text.as_str())
            .collect::<Vec<_>>()
            .join("\n"),
    );
    let mut ranked: Vec<&Fact> = facts.iter().collect();
    ranked.sort_by_cached_key(|f| {
        let own = words(&format!("{}\n{}", f.title, f.body));
        Reverse(own.intersection(&said).count())
    });
    // The facts in full take at most three quarters of the room; the titles take the rest.
    let room = SNAPSHOT_BYTES.saturating_sub(size(&finish(vec![], vec![], facts.len())));
    let budget = FULL_FACTS_BYTES.min(room / 4 * 3);
    let (mut used, mut shown, mut titles) = (0, Vec::new(), Vec::new());
    for fact in ranked {
        let entry = full(fact);
        let next = used + size(&entry) + 1;
        if next <= budget {
            used = next;
            shown.push(entry);
        } else {
            titles.push(json!(fact.title));
        }
    }
    let (titles, not_listed) = within(titles, room.saturating_sub(used));
    let answer = finish(shown, titles, not_listed);
    (size(&answer) <= SNAPSHOT_BYTES).then_some(answer)
}

/// The facts with the titles `asked` for, in full, as many as fit one answer.
pub(super) fn details(run: Uuid, asked: &[String], facts: &[Fact]) -> Value {
    let asked: Vec<String> = asked.iter().map(|title| normalize(title)).collect();
    let found = facts
        .iter()
        .filter(|f| asked.contains(&normalize(&f.title)))
        .map(full)
        .collect();
    // Room for the few bytes around the list.
    let (facts, left) = within(found, SNAPSHOT_BYTES - 1024);
    json!({"runId":run,"tooMany":left,"facts":facts})
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        evidence_support::as_the_model_gets_it,
        intelligence::memory::document::{Attestation, Meta, Origin, SCHEMA},
    };

    fn fact(title: &str, body: String) -> Fact {
        let now = Utc::now();
        Fact {
            meta: Meta {
                schema: SCHEMA,
                fact: Uuid::new_v4(),
                version: 1,
                organization: Uuid::nil(),
                owner: Uuid::nil(),
                origin: Origin::Inferred,
                protected: false,
                attestation: Attestation::Dreaming,
                evidence: vec![],
                supersedes: vec![],
                created: now,
                updated: now,
                valid_until: None,
            },
            title: title.into(),
            body,
        }
    }

    fn texts(count: usize, text: &str) -> Vec<Excerpt> {
        (0..count)
            .map(|_| Excerpt {
                id: Uuid::new_v4(),
                text: text.into(),
                captured: Utc::now(),
            })
            .collect()
    }

    #[test]
    fn many_facts_never_cut_off_a_text_and_can_be_read_by_title() {
        let mut facts: Vec<Fact> = (0..500)
            .map(|n| fact(&format!("Garden bed {n}"), "northern barrel ".repeat(250)))
            .collect();
        facts.push(fact("Bicycle", "Rides a red bicycle to work".into()));
        // As much text as one run takes.
        let texts = texts(14, &format!("My bicycle is broken. {}", "x".repeat(1_900)));

        let answer = render(Uuid::nil(), None, &texts, &facts).expect("the texts fit");
        let given = as_the_model_gets_it(&answer);
        assert!(texts.iter().all(|t| given.contains(&t.id.to_string())));
        assert!(given.ends_with('}'), "nothing is cut off");
        // The fact the texts speak of comes in full, though it is the last one.
        assert_eq!(answer["facts"][0]["title"], "Bicycle");
        let more = &answer["moreFacts"];
        let named = more["titles"].as_array().map_or(0, Vec::len);
        let full = answer["facts"].as_array().map_or(0, Vec::len);
        assert_eq!(
            (full + named) as u64 + more["notListed"].as_u64().unwrap_or(0),
            501
        );

        let asked = ["garden bed 7".to_owned(), "Garden bed 499".to_owned()];
        let read = details(Uuid::nil(), &asked, &facts);
        assert_eq!(read["facts"].as_array().map_or(0, Vec::len), 2);
        assert_eq!(read["tooMany"], 0);
    }

    #[test]
    fn few_facts_all_come_in_full_and_texts_too_large_give_no_snapshot() {
        let facts = [fact("Bicycle", "Rides a red bicycle to work".into())];
        let answer = render(Uuid::nil(), None, &texts(20, "Hello."), &facts).expect("fits");
        assert_eq!(answer["facts"][0]["body"], "Rides a red bicycle to work");
        assert!(answer.get("moreFacts").is_none());
        let large = "x".repeat(SNAPSHOT_BYTES);
        assert!(render(Uuid::nil(), None, &texts(1, &large), &facts).is_none());
    }
}
