//! Studio links in tool results. Some steps belong to a person in Studio (accepting a
//! proposal, answering a thread that needs them), so a client needs the exact place to send
//! them. Links use the web app's hash routes on Studio's public origin and add no access:
//! opening one still requires the person's own sign-in and grants.
use serde_json::{Value, json};
use uuid::Uuid;

/// `{origin}/#knowledge&project=…&doc=…&revision=…`, as the Knowledge page shares documents.
pub(crate) fn document(origin: &str, project: Uuid, id: &str, revision: Option<&str>) -> String {
    let mut url = format!("{origin}/#knowledge&project={project}&doc={id}");
    if let Some(revision) = revision {
        url.push_str("&revision=");
        url.push_str(revision);
    }
    url
}

/// `{origin}/#knowledge&project=…`: the project's Knowledge page, where a person reviews
/// proposals. `origin` is `Config::origin`.
pub fn knowledge_page(origin: &str, project: Uuid) -> String {
    format!("{origin}/#knowledge&project={project}")
}

/// `{origin}/#thread=…`: the thread's page in Studio.
pub(crate) fn thread(origin: &str, id: &str) -> String {
    format!("{origin}/#thread={id}")
}

/// `{origin}/#releases?project=…&change=…`: one source change in the project's Releases,
/// where a person reviews and approves it.
pub(crate) fn change(origin: &str, project: Uuid, id: &str) -> String {
    format!(
        "{origin}/#releases?project={project}&change={}",
        super::tools::percent_encode(id)
    )
}

/// A change id a thread's status names, rebuilt from its parts: `thread:<uuid>`,
/// `submission:<uuid>` or `github:<repositoryId>:<number>`.
fn thread_change(value: &Value) -> Option<String> {
    let (kind, id) = value.as_str()?.split_once(':')?;
    match kind {
        "thread" if id.contains(':') => {
            let (thread, repository) = id.split_once(':')?;
            Some(format!(
                "thread:{}:{}",
                Uuid::parse_str(thread).ok()?,
                Uuid::parse_str(repository).ok()?
            ))
        }
        "thread" | "submission" => Some(format!("{kind}:{}", Uuid::parse_str(id).ok()?)),
        "github" => {
            let (repository, number) = id.split_once(':')?;
            let repository = repository.parse::<i64>().ok().filter(|id| *id > 0)?;
            let number = number.parse::<u64>().ok().filter(|number| *number > 0)?;
            Some(format!("github:{repository}:{number}"))
        }
        _ => None,
    }
}

/// Adds `studioUrl` to each document or thread a successful result of this Studio operation
/// names. Only IDs that parse as UUIDs are linked, so a result's text can never shape a link.
pub fn annotate(operation: &str, result: &mut Value, origin: &str, project: Uuid) {
    let origin = origin.trim_end_matches('/');
    let uuid = |value: &Value| {
        value
            .as_str()
            .and_then(|s| Uuid::parse_str(s).ok())
            .map(|id| id.to_string())
    };
    let revision = uuid(&result["revision"]);
    let link_document = |item: &mut Value| {
        if let Some(id) = uuid(&item["id"]) {
            let at = uuid(&item["revision"]).or(revision.clone());
            item["studioUrl"] = json!(document(origin, project, &id, at.as_deref()));
        }
    };
    match operation {
        "knowledge.create" => {
            if let Some(id) = uuid(&result["documentId"]) {
                result["studioUrl"] = json!(document(origin, project, &id, revision.as_deref()));
            }
        }
        "knowledge.get" => {
            if let Some(document) = result.get_mut("document") {
                link_document(document);
            }
        }
        "knowledge.search" | "knowledge.list" => {
            let key = if operation == "knowledge.search" {
                "results"
            } else {
                "documents"
            };
            for item in result[key].as_array_mut().into_iter().flatten() {
                link_document(item);
            }
        }
        "team.get" => {
            let Some(id) = uuid(&result["threadId"]) else {
                return;
            };
            result["studioUrl"] = json!(thread(origin, &id));
            if let Some(change_id) = thread_change(&result["sourceChange"]["id"]) {
                result["sourceChange"]["studioUrl"] = json!(change(origin, project, &change_id));
            }
            if let Some(changes) = result["sourceChanges"].as_array_mut() {
                for item in changes {
                    if let Some(change_id) = thread_change(&item["id"]) {
                        item["studioUrl"] = json!(change(origin, project, &change_id));
                    }
                }
            }
            // A walkthrough image is never a link the model could render: ChatGPT gates an
            // image URL OpenAI hasn't seen in public, and the image needs a Studio session. The
            // image blocks and the card's widget-only data carry the images instead.
            for shot in result["screenshots"].as_array_mut().into_iter().flatten() {
                if let Some(shot) = shot.as_object_mut() {
                    shot.remove("path");
                }
            }
            // An app preview opens only where Studio's thread page offers it: running, and
            // the member may open it.
            for preview in result["previews"].as_array_mut().into_iter().flatten() {
                if preview["active"] == true
                    && preview["canOpen"] == true
                    && let Some(port) = preview["port"]
                        .as_u64()
                        .filter(|port| (1024..=65535).contains(port))
                {
                    preview["url"] = json!(format!("{origin}/sandbox-previews/open/{id}/{port}"));
                }
            }
        }
        "threads.list" => {
            let items = match result {
                Value::Array(items) => Some(items),
                other => other["threads"].as_array_mut(),
            };
            for item in items.into_iter().flatten() {
                if let Some(id) = uuid(&item["id"]) {
                    item["studioUrl"] = json!(thread(origin, &id));
                }
            }
        }
        _ => {}
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const ORIGIN: &str = "https://studio.example/";

    #[test]
    fn documents_and_threads_link_to_their_studio_pages() {
        let project = Uuid::new_v4();
        let (doc, rev, other) = (Uuid::new_v4(), Uuid::new_v4(), Uuid::new_v4());
        let mut got = json!({"revision":rev,"document":{"id":doc,"path":"scopes/a.md"}});
        annotate("knowledge.get", &mut got, ORIGIN, project);
        assert_eq!(
            got["document"]["studioUrl"],
            format!("https://studio.example/#knowledge&project={project}&doc={doc}&revision={rev}")
        );
        let mut listed = json!({"revision":rev,"documents":[{"id":doc},{"id":"../evil"},{"id":other,"revision":other}]});
        annotate("knowledge.list", &mut listed, ORIGIN, project);
        assert!(
            listed["documents"][0]["studioUrl"]
                .as_str()
                .unwrap()
                .ends_with(&format!("doc={doc}&revision={rev}"))
        );
        assert!(
            listed["documents"][1].get("studioUrl").is_none(),
            "only UUIDs are linked"
        );
        assert!(
            listed["documents"][2]["studioUrl"]
                .as_str()
                .unwrap()
                .ends_with(&format!("revision={other}"))
        );
        let mut created = json!({"documentId":doc,"path":"scopes/a.md","revision":rev});
        annotate("knowledge.create", &mut created, ORIGIN, project);
        assert_eq!(
            created["studioUrl"],
            format!("https://studio.example/#knowledge&project={project}&doc={doc}&revision={rev}")
        );
        let thread_id = Uuid::new_v4();
        let mut threads = json!([{"id":thread_id}]);
        annotate("threads.list", &mut threads, ORIGIN, project);
        assert_eq!(
            threads[0]["studioUrl"],
            format!("https://studio.example/#thread={thread_id}")
        );
        let shot = Uuid::new_v4();
        let mut status = json!({"threadId":thread_id,"screenshots":[{"id":shot,"index":0,"caption":"Saved plan","side":"after","path":format!("/api/v1/threads/{thread_id}/screenshots/{shot}")}],
            "previews":[{"port":5173,"active":true,"canOpen":true},{"port":3000,"active":false,"canOpen":true},{"port":4000,"active":true,"canOpen":false},{"port":80,"active":true,"canOpen":true}]});
        annotate("team.get", &mut status, ORIGIN, project);
        assert_eq!(status["studioUrl"], threads[0]["studioUrl"]);
        // A walkthrough image is never a URL or path the model can render: only the card draws it.
        assert_eq!(
            status["screenshots"][0],
            json!({"id":shot,"index":0,"caption":"Saved plan","side":"after"})
        );
        assert_eq!(
            status["previews"][0]["url"],
            format!("https://studio.example/sandbox-previews/open/{thread_id}/5173")
        );
        for (index, why) in [
            (1, "stopped"),
            (2, "not the member's to open"),
            (3, "not an app port"),
        ] {
            assert!(status["previews"][index].get("url").is_none(), "{why}");
        }
        let mut untouched = json!({"id":doc});
        annotate("chief.get", &mut untouched, ORIGIN, project);
        assert!(untouched.get("studioUrl").is_none());
    }

    /// A thread's change links to its review in Releases; nothing else in the status
    /// shapes the link.
    #[test]
    fn a_thread_change_links_to_its_review() {
        let (project, thread_id, submission) = (Uuid::new_v4(), Uuid::new_v4(), Uuid::new_v4());
        let mut status =
            json!({"threadId":thread_id,"sourceChange":{"id":format!("submission:{submission}")}});
        annotate("team.get", &mut status, ORIGIN, project);
        assert_eq!(
            status["sourceChange"]["studioUrl"],
            format!(
                "https://studio.example/#releases?project={project}&change=submission%3A{submission}"
            )
        );
        let mut status = json!({"threadId":thread_id,"sourceChange":{"id":"github:9:42"}});
        annotate("team.get", &mut status, ORIGIN, project);
        assert_eq!(
            status["sourceChange"]["studioUrl"],
            format!("https://studio.example/#releases?project={project}&change=github%3A9%3A42")
        );
        for id in [
            json!("github:1:0"),
            json!("github:x:2"),
            json!("thread:../x"),
            json!("revision"),
            json!(1),
        ] {
            let mut status = json!({"threadId":thread_id,"sourceChange":{"id":id}});
            annotate("team.get", &mut status, ORIGIN, project);
            assert!(status["sourceChange"].get("studioUrl").is_none(), "{id}");
        }
        let mut unchanged = json!({"threadId":thread_id,"sourceChange":null});
        annotate("team.get", &mut unchanged, ORIGIN, project);
        assert!(unchanged["sourceChange"].is_null());
    }
}
