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

fn thread(origin: &str, id: &str) -> String {
    format!("{origin}/#thread={id}")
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
            for shot in result["screenshots"].as_array_mut().into_iter().flatten() {
                if let Some(shot_id) = uuid(&shot["id"]) {
                    shot["url"] = json!(format!(
                        "{origin}/api/v1/threads/{id}/screenshots/{shot_id}"
                    ));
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
        let mut status = json!({"threadId":thread_id,"screenshots":[{"id":shot,"label":"after"},{"id":"../evil"}],
            "previews":[{"port":5173,"active":true,"canOpen":true},{"port":3000,"active":false,"canOpen":true},{"port":4000,"active":true,"canOpen":false},{"port":80,"active":true,"canOpen":true}]});
        annotate("team.get", &mut status, ORIGIN, project);
        assert_eq!(status["studioUrl"], threads[0]["studioUrl"]);
        assert_eq!(
            status["screenshots"][0]["url"],
            format!("https://studio.example/api/v1/threads/{thread_id}/screenshots/{shot}")
        );
        assert!(
            status["screenshots"][1].get("url").is_none(),
            "only UUIDs are linked"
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
}
