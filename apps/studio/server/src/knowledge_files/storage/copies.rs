//! The files of a workspace that was restored from another store.
//!
//! The restore copies every stored version into this store and writes the old version number
//! (`generation`) and the SHA-256 next to each copy. The database, and the lists kept as
//! files, still name the old store and its version numbers. Nothing rewrites them: a
//! reference to the one store named in `SYSTEM_KNOWLEDGE_S3_RESTORED_FROM` is looked up here
//! by key, old version number and SHA-256. Without that setting no lookup happens.
//!
//! Nothing may delete these copies as unused: they are often older versions of their key, and
//! no row names their version here. A lifecycle rule for old versions would lose them.
use super::*;
use base64::Engine as _;
use futures::{StreamExt, TryStreamExt};
use std::{
    borrow::Cow,
    collections::{HashMap, HashSet},
};

/// The store a restored workspace came from, `<endpoint>/<bucket>`, as its references name it.
pub(super) const SETTING: &str = "SYSTEM_KNOWLEDGE_S3_RESTORED_FROM";
/// How many versions of one key are asked for their old number at once.
const PARALLEL: usize = 8;
/// How many keys are remembered before the memory is cleared whole.
const KEYS: usize = 20_000;

/// One stored version that a restore wrote.
#[derive(Clone, Debug, PartialEq, Eq)]
struct Copy {
    /// The version number the file had in the old store.
    generation: String,
    sha256: String,
    /// The version this store gave the copy.
    version: String,
}

/// What a lookup of one reference to the old store found.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum Found {
    One(String),
    Missing,
    Several(usize),
}

/// Copies already looked up, by key. Only a restore writes copies, and it ends before Studio
/// starts, so a key's list stays true until its copy is deleted here.
#[derive(Default)]
pub(super) struct Copies {
    keys: Mutex<HashMap<String, Arc<[Copy]>>>,
    /// References already reported as unreadable.
    reported: Mutex<HashSet<(String, String)>>,
}

fn unavailable() -> AppError {
    AppError::Unavailable(
        "Hamster could not look up a file of the restored workspace. Try again.".into(),
    )
}

/// The text of every `<name>` element in `xml`. Keys Studio writes, version IDs and the other
/// values read here never hold a character that XML escapes.
fn elements<'a>(xml: &'a str, name: &str) -> impl Iterator<Item = &'a str> {
    let (open, close) = (format!("<{name}>"), format!("</{name}>"));
    let mut rest = xml;
    std::iter::from_fn(move || {
        let start = rest.find(&open)? + open.len();
        let end = start + rest[start..].find(&close)?;
        let found = &rest[start..end];
        rest = &rest[end + close.len()..];
        Some(found)
    })
}

/// One page of a version listing: the versions of exactly `key`, and where the next starts.
fn page(xml: &str, key: &str) -> (Vec<String>, Option<(String, String)>) {
    let one = |text: &str, name: &str| elements(text, name).next().map(str::to_owned);
    let versions = elements(xml, "Version")
        .filter(|version| one(version, "Key").as_deref() == Some(key))
        .filter_map(|version| one(version, "VersionId"))
        .collect();
    let next = (one(xml, "IsTruncated").as_deref() == Some("true"))
        .then(|| {
            Some((
                one(xml, "NextKeyMarker")?,
                one(xml, "NextVersionIdMarker").unwrap_or_default(),
            ))
        })
        .flatten()
        // Listings are ordered by key: a page that starts at a later key holds none of this one.
        .filter(|(marker, _)| marker == key);
    (versions, next)
}

impl Storage {
    /// Whether `reference` names the store this workspace was restored from.
    pub(crate) fn restored(&self, reference: &ObjectRef) -> bool {
        self.configuration.restored_from.as_deref() == Some(reference.store.as_str())
    }

    /// `reference` as this store holds it: itself, or the copy the restore made of it.
    pub(super) async fn held<'a>(&self, reference: &'a ObjectRef) -> AppResult<Cow<'a, ObjectRef>> {
        if reference.store == self.identity {
            return Ok(Cow::Borrowed(reference));
        }
        if !self.restored(reference) {
            return Err(AppError::Unavailable(
                "Published storage identity differs from configured store.".into(),
            ));
        }
        let problem = match self.find_copy(reference).await? {
            Found::One(version) => {
                return Ok(Cow::Owned(ObjectRef {
                    store: self.identity.clone(),
                    version,
                    ..reference.clone()
                }));
            }
            Found::Missing => {
                self.report(reference, 0);
                "The copy of this file from before the workspace was restored is missing."
            }
            Found::Several(count) => {
                self.report(reference, count);
                "Hamster found more than one copy of this file from before the workspace was restored."
            }
        };
        Err(AppError::Unavailable(problem.into()))
    }

    /// The copy of a reference to the old store: the one version of the same key that carries
    /// the old version number and the same SHA-256.
    pub(crate) async fn find_copy(&self, reference: &ObjectRef) -> AppResult<Found> {
        let known = self
            .copies
            .keys
            .lock()
            .ok()
            .and_then(|keys| keys.get(&reference.key).cloned());
        let copies = match known {
            Some(copies) => copies,
            None => {
                let copies: Arc<[Copy]> = self.list_copies(&reference.key).await?.into();
                if let Ok(mut keys) = self.copies.keys.lock() {
                    if keys.len() >= KEYS {
                        keys.clear();
                    }
                    keys.insert(reference.key.clone(), copies.clone());
                }
                copies
            }
        };
        let mut matching = copies
            .iter()
            .filter(|copy| copy.generation == reference.version && copy.sha256 == reference.sha256);
        Ok(match (matching.next(), matching.count()) {
            (None, _) => Found::Missing,
            (Some(copy), 0) => Found::One(copy.version.clone()),
            (Some(_), more) => Found::Several(more + 1),
        })
    }

    /// Forgets the copies of `key`, after one was deleted.
    pub(super) fn forget_copies(&self, key: &str) {
        if let Ok(mut keys) = self.copies.keys.lock() {
            keys.remove(key);
        }
    }

    /// Logs an unreadable file once, with how many there are so far.
    fn report(&self, reference: &ObjectRef, copies: usize) {
        let Ok(mut reported) = self.copies.reported.lock() else {
            return;
        };
        if reported.insert((reference.key.clone(), reference.version.clone())) {
            tracing::error!(
                key = %reference.key,
                generation = %reference.version,
                copies,
                unreadable_files = reported.len(),
                "A file of the restored workspace does not have exactly one copy in this store"
            );
        }
    }

    async fn list_copies(&self, key: &str) -> AppResult<Vec<Copy>> {
        let mut versions = Vec::new();
        let mut marker: Option<(String, String)> = None;
        loop {
            let mut query = vec![("prefix", key), ("versions", "")];
            if let Some((key_marker, version_marker)) = &marker {
                query.push(("key-marker", key_marker.as_str()));
                if !version_marker.is_empty() {
                    query.push(("version-id-marker", version_marker.as_str()));
                }
            }
            let response = self.ask(reqwest::Method::GET, "", &query).await?;
            if !response.status().is_success() {
                tracing::warn!(status = %response.status(), "The object store refused a version listing");
                return Err(unavailable());
            }
            let xml = response.text().await.map_err(|_| unavailable())?;
            let (found, next) = page(&xml, key);
            versions.extend(found);
            // A store that names the same place twice would never end.
            if next.is_none() || next == marker {
                break;
            }
            marker = next;
        }
        let copies: Vec<Option<Copy>> = futures::stream::iter(versions)
            .map(|version| self.copy(key, version))
            .buffered(PARALLEL)
            .try_collect()
            .await?;
        Ok(copies.into_iter().flatten().collect())
    }

    /// What the restore recorded on one version; `None` for a version it did not write.
    async fn copy(&self, key: &str, version: String) -> AppResult<Option<Copy>> {
        let response = self
            .ask(
                reqwest::Method::HEAD,
                key,
                &[("versionId", version.as_str())],
            )
            .await?;
        match response.status().as_u16() {
            200 => {}
            // Deleted since the listing.
            404 => return Ok(None),
            status => {
                tracing::warn!(
                    status,
                    "The object store refused to describe a stored version"
                );
                return Err(unavailable());
            }
        }
        let header = |name: &str| {
            response
                .headers()
                .get(name)
                .and_then(|value| value.to_str().ok())
                .filter(|value| !value.is_empty())
        };
        let (Some(_), Some(generation), Some(sha256)) = (
            header("x-amz-meta-recovery"),
            header("x-amz-meta-generation"),
            header("x-amz-checksum-sha256")
                .and_then(|value| base64::engine::general_purpose::STANDARD.decode(value).ok()),
        ) else {
            return Ok(None);
        };
        Ok(Some(Copy {
            generation: generation.to_owned(),
            sha256: hex::encode(sha256),
            version,
        }))
    }

    /// One signed read of the store, repeated twice when the store does not answer.
    async fn ask(
        &self,
        method: reqwest::Method,
        key: &str,
        query: &[(&str, &str)],
    ) -> AppResult<reqwest::Response> {
        let mut wait = Duration::from_millis(200);
        for last in [false, false, true] {
            let answer = self.send(method.clone(), key, query, true).await?;
            match answer {
                Ok(response) if last || !response.status().is_server_error() => {
                    return Ok(response);
                }
                Err(_) if last => break,
                _ => tokio::time::sleep(wait).await,
            }
            wait *= 3;
        }
        Err(unavailable())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_listing_gives_the_versions_of_exactly_one_key() {
        let xml = "<ListVersionsResult><IsTruncated>false</IsTruncated>\
            <Version><Key>media/a</Key><VersionId>new</VersionId></Version>\
            <Version><Key>media/a-preview</Key><VersionId>other</VersionId></Version>\
            <DeleteMarker><Key>media/a</Key><VersionId>marker</VersionId></DeleteMarker>\
            <Version><Key>media/a</Key><VersionId>old</VersionId></Version></ListVersionsResult>";
        assert_eq!(
            page(xml, "media/a"),
            (vec!["new".into(), "old".into()], None)
        );
    }

    #[test]
    fn a_long_listing_goes_on_only_within_the_key() {
        let xml = |marker: &str| {
            format!(
                "<ListVersionsResult><IsTruncated>true</IsTruncated><NextKeyMarker>{marker}</NextKeyMarker>\
                 <NextVersionIdMarker>v9</NextVersionIdMarker></ListVersionsResult>"
            )
        };
        assert_eq!(
            page(&xml("media/a"), "media/a").1,
            Some(("media/a".into(), "v9".into()))
        );
        assert_eq!(page(&xml("media/a-preview"), "media/a").1, None);
    }
}
