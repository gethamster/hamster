//! The thread image a snapshot build starts from, without a registry pull in
//! the build sandbox.
//!
//! A hosted build sandbox's own Docker daemon (in the Kata guest) holds no
//! registry credential, so it cannot pull the thread image. Sandbox access,
//! which reads the registry, streams the runtime's thread image to the owner
//! as an image archive (`GET /v1/owner/thread-image`). The owner checks the
//! archive against the thread image's pinned digest (the manifest or image
//! config and every layer it names), copies it into the build sandbox in
//! chunks and has the daemon load it. The build then names the loaded image
//! by its content digest; the daemon computes that digest itself, so a
//! different image cannot pass for the thread image.
use anyhow::{Context, Result, bail, ensure};
use serde_json::Value;
use sha2::{Digest, Sha256};
use std::{
    collections::HashMap,
    io::{Read, Seek, SeekFrom},
    path::Path,
};

/// The largest thread image archive the owner accepts.
pub const MAX_ARCHIVE: u64 = 16 * 1024 * 1024 * 1024;
/// The most entries the owner reads from an archive.
const MAX_ENTRIES: usize = 4096;
/// The largest JSON document (index, manifest, config) the owner parses.
const MAX_DOCUMENT: u64 = 4 * 1024 * 1024;
/// The bytes of one upload command. Its standard input is streamed in small
/// frames, so the size bounds only the owner's memory; it is large because each
/// command counts against the tenant's sandbox access rate (120 a minute), and
/// a thread image is over a gigabyte.
pub const UPLOAD_CHUNK: usize = 64 * 1024 * 1024;

/// Appends its standard input to the file in the first argument when the file
/// is exactly as long as the second argument (so chunks land in order).
pub const APPEND: &str = r#"set -eu
size=$(wc -c < "$1" 2>/dev/null || echo 0)
[ "$size" -eq "$2" ] || { echo "the upload is at $size bytes, not $2" >&2; exit 1; }
cat >> "$1"
"#;

/// Loads `/sandbox/build/base.tar` into the build daemon and prints the
/// reference of the loaded image: `sha256:<config>` (the image ID of the
/// classic image store) or `sha256:<manifest>` (the containerd image store's).
/// The loaded image is also tagged `<repository>:<its ID hex>` (third
/// argument: [`cache_repository`]), so a later build finds it with [`CACHED`]
/// and skips the transfer. Arguments: the config digest, the manifest digest
/// or `-` (hex), and that repository. Exit 13: the daemon has no image with
/// either digest after the load.
pub const LOAD: &str = r#"set -u
cd /sandbox/build
repo=$3
docker load --quiet --input base.tar >&2; status=$?
rm -f base.tar
[ "$status" -eq 0 ] || exit 10
set -- "sha256:$1" "$2"
[ "$2" = - ] && set -- "$1" || set -- "$1" "sha256:$2"
for ref in "$@"; do
  id=$(docker image inspect --format '{{.Id}}' "$ref" 2>/dev/null) && [ "$id" = "$ref" ] && {
    docker tag "$ref" "$repo:${ref#sha256:}" >&2 || exit 14
    echo "$ref"; exit 0; }
done
echo "the build daemon has no image $* after loading the thread image" >&2
exit 13
"#;

/// The local repository that holds a loaded thread image, named by the
/// reference's pinned digest (hex), so two thread images never share it.
pub fn cache_repository(pin: &str) -> String {
    format!("system-thread-base/{pin}")
}

/// Lists the tag and full ID of each image in the repository in the first
/// argument (see [`cached`]).
pub const CACHED: &str =
    r#"docker image ls --no-trunc --format '{{.Tag}} {{.ID}}' "$1" 2>/dev/null"#;

/// The reference of a daemon image that is already the thread image: a tag of
/// [`cache_repository`] is the image's ID hex, so it counts only when the
/// image with that tag still has exactly that ID (a retagged or replaced image
/// does not), and that ID is one the owner verified for the pin: `accepted`
/// holds the pin and the config and manifest digests (hex) of the archive it
/// checked (see [`Verified`]). `listing` is the [`CACHED`] output.
pub fn cached(listing: &str, accepted: &[&str]) -> Option<String> {
    listing.lines().find_map(|line| {
        let (tag, id) = line.split_once(' ')?;
        let id = id.trim();
        (pinned(id) == Some(tag) && id.starts_with("sha256:") && accepted.contains(&tag))
            .then(|| id.to_owned())
    })
}

/// The digests the owner verified for a pinned thread image, kept in its
/// scratch directory so a later build accepts the daemon's cached copy only
/// when its ID is one of them.
#[derive(Debug, Default, serde::Deserialize, serde::Serialize)]
pub struct Verified {
    pub config: String,
    pub manifest: Option<String>,
}

impl Verified {
    fn path(scratch: &Path, pin: &str) -> std::path::PathBuf {
        scratch.join(format!("{pin}.base.json"))
    }

    /// The record for `pin`, or the default (nothing verified yet).
    pub async fn read(scratch: &Path, pin: &str) -> Self {
        tokio::fs::read(Self::path(scratch, pin))
            .await
            .ok()
            .and_then(|bytes| serde_json::from_slice(&bytes).ok())
            .unwrap_or_default()
    }

    pub async fn write(&self, scratch: &Path, pin: &str) -> Result<()> {
        tokio::fs::write(Self::path(scratch, pin), serde_json::to_vec(self)?).await?;
        Ok(())
    }

    /// The image IDs (hex) a cached copy of `pin` may have.
    pub fn accepted<'a>(&'a self, pin: &'a str) -> Vec<&'a str> {
        [
            Some(pin),
            Some(self.config.as_str()),
            self.manifest.as_deref(),
        ]
        .into_iter()
        .flatten()
        .filter(|hex| !hex.is_empty())
        .collect()
    }
}

/// The image an archive holds for a thread image reference.
#[derive(Debug, Eq, PartialEq)]
pub struct Base {
    /// The image config digest (hex).
    pub config: String,
    /// The manifest digest (hex) when the reference pins a manifest or index.
    pub manifest: Option<String>,
}

/// The 64 hex digits of `<repository>@sha256:<hex>` or `sha256:<hex>`.
pub fn pinned(reference: &str) -> Option<&str> {
    let hex = match reference.rsplit_once("@sha256:") {
        Some((_, hex)) => hex,
        None => reference.strip_prefix("sha256:")?,
    };
    (hex.len() == 64
        && hex
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b)))
    .then_some(hex)
}

/// One regular file of a tar archive: where its data starts and its size.
#[derive(Clone, Copy, Debug)]
struct Entry {
    offset: u64,
    size: u64,
}

fn text(field: &[u8]) -> String {
    let end = field.iter().position(|b| *b == 0).unwrap_or(field.len());
    String::from_utf8_lossy(&field[..end]).into_owned()
}

fn number(field: &[u8]) -> Result<u64> {
    if field[0] & 0x80 != 0 {
        // Base-256: big-endian binary after the marker bit.
        let mut value = u64::from(field[0] & 0x7f);
        for byte in &field[1..] {
            value = value
                .checked_mul(256)
                .and_then(|value| value.checked_add(u64::from(*byte)))
                .context("tar size overflows")?;
        }
        return Ok(value);
    }
    let digits = text(field);
    let digits = digits.trim_matches(|c: char| c == ' ' || c == '\0');
    if digits.is_empty() {
        return Ok(0);
    }
    u64::from_str_radix(digits, 8).context("invalid tar size")
}

/// The regular files of a (ustar, GNU or PAX) tar archive by path.
fn entries(file: &mut std::fs::File) -> Result<HashMap<String, Entry>> {
    let length = file.metadata()?.len();
    let mut entries = HashMap::new();
    let mut position = 0u64;
    let mut long_name: Option<String> = None;
    let mut header = [0u8; 512];
    for _ in 0..MAX_ENTRIES * 2 {
        if position + 512 > length {
            break;
        }
        file.seek(SeekFrom::Start(position))?;
        file.read_exact(&mut header)?;
        if header.iter().all(|b| *b == 0) {
            return Ok(entries);
        }
        let size = number(&header[124..136])?;
        let data = position + 512;
        ensure!(data + size <= length, "the archive is truncated");
        let read_data = |file: &mut std::fs::File| -> Result<Vec<u8>> {
            ensure!(size <= MAX_DOCUMENT, "an archive header is too large");
            let mut bytes = vec![0; size as usize];
            file.read_exact(&mut bytes)?;
            Ok(bytes)
        };
        match header[156] {
            b'L' => long_name = Some(text(&read_data(file)?)),
            b'x' => {
                let records = read_data(file)?;
                for record in String::from_utf8_lossy(&records).lines() {
                    if let Some((_, path)) = record.split_once(" path=") {
                        long_name = Some(path.to_owned());
                    }
                }
            }
            b'0' | 0 => {
                let name = long_name.take().unwrap_or_else(|| {
                    let name = text(&header[0..100]);
                    let prefix = text(&header[345..500]);
                    if header[257..263] == *b"ustar\0" && !prefix.is_empty() {
                        format!("{prefix}/{name}")
                    } else {
                        name
                    }
                });
                ensure!(entries.len() < MAX_ENTRIES, "too many archive entries");
                entries.insert(
                    name.trim_start_matches("./").to_owned(),
                    Entry { offset: data, size },
                );
            }
            _ => long_name = None,
        }
        position = data + size.div_ceil(512) * 512;
    }
    bail!("the archive has no end")
}

struct Archive {
    file: std::fs::File,
    entries: HashMap<String, Entry>,
}

impl Archive {
    fn entry(&self, path: &str) -> Result<Entry> {
        self.entries
            .get(path)
            .copied()
            .with_context(|| format!("the archive lacks {path}"))
    }

    /// The blob `hex`, checked against its digest; its bytes when `keep`.
    fn blob(&mut self, hex: &str, keep: bool) -> Result<Vec<u8>> {
        let entry = self.entry(&format!("blobs/sha256/{hex}"))?;
        ensure!(
            !keep || entry.size <= MAX_DOCUMENT,
            "the document sha256:{hex} is too large"
        );
        self.file.seek(SeekFrom::Start(entry.offset))?;
        let mut reader = (&mut self.file).take(entry.size);
        let mut hasher = Sha256::new();
        let mut kept = Vec::new();
        let mut buffer = vec![0; 1 << 20];
        loop {
            let read = reader.read(&mut buffer)?;
            if read == 0 {
                break;
            }
            hasher.update(&buffer[..read]);
            if keep {
                kept.extend_from_slice(&buffer[..read]);
            }
        }
        ensure!(
            format!("{:x}", hasher.finalize()) == hex,
            "the archive's blob sha256:{hex} does not match its digest"
        );
        Ok(kept)
    }

    fn document(&mut self, hex: &str) -> Result<Value> {
        let bytes = self.blob(hex, true)?;
        Ok(serde_json::from_slice(&bytes)?)
    }

    fn file(&mut self, path: &str) -> Result<Value> {
        let entry = self.entry(path)?;
        ensure!(entry.size <= MAX_DOCUMENT, "{path} is too large");
        self.file.seek(SeekFrom::Start(entry.offset))?;
        let mut bytes = vec![0; entry.size as usize];
        self.file.read_exact(&mut bytes)?;
        Ok(serde_json::from_slice(&bytes)?)
    }
}

fn digest_hex(value: &Value) -> Result<String> {
    value
        .as_str()
        .and_then(pinned)
        .map(str::to_owned)
        .context("an invalid digest")
}

/// Checks that the archive at `path` holds exactly the image `thread` pins:
/// the pinned manifest (or index with one image, or image config) is in the
/// archive with that digest, as is its config and every layer, and the
/// archive's `manifest.json` (what `docker load` reads) loads that config and
/// those layers only.
pub fn verify(path: &Path, thread: &str) -> Result<Base> {
    let wanted = pinned(thread).context("the thread image is not pinned by digest")?;
    let mut file = std::fs::File::open(path)?;
    let entries = entries(&mut file)?;
    let mut archive = Archive { file, entries };
    let mut document = archive
        .document(wanted)
        .context("the archive does not hold the runtime's thread image")?;
    let mut manifest = Some(wanted.to_owned());
    if let Some(manifests) = document["manifests"].as_array() {
        let images: Vec<&Value> = manifests
            .iter()
            .filter(|descriptor| descriptor["platform"]["os"] != "unknown")
            .collect();
        ensure!(
            images.len() == 1,
            "the thread image index names {} images; one is supported",
            images.len()
        );
        let hex = digest_hex(&images[0]["digest"])?;
        document = archive.document(&hex)?;
        manifest = Some(hex);
    }
    let (config, layers) = if document["config"].is_object() {
        let config = digest_hex(&document["config"]["digest"])?;
        archive.blob(&config, false)?;
        let layers = document["layers"]
            .as_array()
            .context("the manifest has no layers")?
            .iter()
            .map(|layer| digest_hex(&layer["digest"]))
            .collect::<Result<Vec<_>>>()?;
        (config, layers)
    } else if document["rootfs"].is_object() {
        // A local image ID pins the config itself.
        manifest = None;
        (wanted.to_owned(), Vec::new())
    } else {
        bail!("sha256:{wanted} is not an image manifest, index or config");
    };
    let load = archive.file("manifest.json")?;
    let load = load
        .as_array()
        .filter(|images| images.len() == 1)
        .context("manifest.json must name exactly one image")?;
    ensure!(
        load[0]["Config"].as_str() == Some(&format!("blobs/sha256/{config}")),
        "manifest.json does not load the thread image's config"
    );
    let loaded = load[0]["Layers"]
        .as_array()
        .context("manifest.json has no layers")?;
    for layer in loaded {
        let hex = layer
            .as_str()
            .and_then(|path| path.strip_prefix("blobs/sha256/"))
            .filter(|hex| pinned(&format!("sha256:{hex}")).is_some())
            .context("manifest.json names a layer outside the content-addressed blobs")?;
        ensure!(
            layers.is_empty() || layers.iter().any(|layer| layer == hex),
            "manifest.json loads a layer the thread image does not have"
        );
        archive.blob(hex, false)?;
    }
    ensure!(
        layers.is_empty() || loaded.len() == layers.len(),
        "manifest.json does not load every layer of the thread image"
    );
    Ok(Base { config, manifest })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cached_base_needs_a_tag_equal_to_the_image_id() {
        let id = format!("sha256:{}", "a".repeat(64));
        let listing = format!("{} {id}\n", "a".repeat(64));
        let (pin, a) = ("p".repeat(64), "a".repeat(64));
        let verified = Verified {
            config: a.clone(),
            manifest: None,
        };
        assert_eq!(cached(&listing, &verified.accepted(&pin)), Some(id.clone()));
        // An image the owner never verified for this pin is not the thread image,
        // even when its tag equals its ID.
        assert_eq!(cached(&listing, &Verified::default().accepted(&pin)), None);
        assert_eq!(cached(&listing, &[a.as_str()]), Some(id.clone()));
        // A tag that now points at a different image is not the thread image.
        let other = format!("{} sha256:{}\n", "a".repeat(64), "b".repeat(64));
        assert_eq!(cached(&other, &[a.as_str()]), None);
        assert_eq!(cached("", &[a.as_str()]), None);
        assert_eq!(cached("latest <none>\n", &[a.as_str()]), None);
        assert_eq!(
            cache_repository(&"c".repeat(64)),
            format!("system-thread-base/{}", "c".repeat(64))
        );
        assert!(LOAD.contains(r#"docker tag "$ref" "$repo:"#));
    }

    use serde_json::json;

    fn hex(bytes: &[u8]) -> String {
        format!("{:x}", Sha256::digest(bytes))
    }

    /// An archive of `files` (ustar, as the `tar` tool writes).
    fn archive(dir: &Path, files: &[(String, Vec<u8>)]) -> std::path::PathBuf {
        let path = dir.join("image.tar");
        let mut out = Vec::new();
        for (name, data) in files {
            let mut header = [0u8; 512];
            header[..name.len()].copy_from_slice(name.as_bytes());
            header[100..107].copy_from_slice(b"0000644");
            header[124..135].copy_from_slice(format!("{:011o}", data.len()).as_bytes());
            header[156] = b'0';
            header[257..263].copy_from_slice(b"ustar\0");
            header[148..156].copy_from_slice(b"        ");
            let sum: u32 = header.iter().map(|b| u32::from(*b)).sum();
            header[148..155].copy_from_slice(format!("{sum:06o}\0").as_bytes());
            out.extend_from_slice(&header);
            out.extend_from_slice(data);
            out.resize(out.len().div_ceil(512) * 512, 0);
        }
        out.resize(out.len() + 1024, 0);
        std::fs::write(&path, out).unwrap();
        path
    }

    /// A registry-shaped image: layer, config, manifest and `manifest.json`.
    fn image() -> (Vec<(String, Vec<u8>)>, String, String) {
        let layer = b"layer bytes".to_vec();
        let config = serde_json::to_vec(&json!({"rootfs": {"diff_ids": []}})).unwrap();
        let manifest = serde_json::to_vec(&json!({
            "config": {"digest": format!("sha256:{}", hex(&config))},
            "layers": [{"digest": format!("sha256:{}", hex(&layer))}],
        }))
        .unwrap();
        let load = serde_json::to_vec(&json!([{
            "Config": format!("blobs/sha256/{}", hex(&config)),
            "Layers": [format!("blobs/sha256/{}", hex(&layer))],
        }]))
        .unwrap();
        let (config_hex, manifest_hex) = (hex(&config), hex(&manifest));
        let files = vec![
            (format!("blobs/sha256/{}", hex(&layer)), layer),
            (format!("blobs/sha256/{config_hex}"), config),
            (format!("blobs/sha256/{manifest_hex}"), manifest),
            ("manifest.json".to_owned(), load),
        ];
        (files, config_hex, manifest_hex)
    }

    #[test]
    fn the_pinned_image_is_accepted_and_a_mismatch_is_refused() {
        let dir = tempfile::tempdir().unwrap();
        let (files, config, manifest) = image();
        let path = archive(dir.path(), &files);
        let thread = format!("registry.example/t/thread-minion@sha256:{manifest}");
        assert_eq!(
            verify(&path, &thread).unwrap(),
            Base {
                config: config.clone(),
                manifest: Some(manifest.clone())
            }
        );
        // A local image ID pins the config.
        assert_eq!(
            verify(&path, &format!("sha256:{config}")).unwrap().manifest,
            None
        );
        // Another image than the runtime's thread image.
        let other = format!("registry.example/t/thread-minion@sha256:{}", "0".repeat(64));
        assert!(verify(&path, &other).is_err());
        // A layer whose bytes do not match its digest.
        let mut tampered = files.clone();
        tampered[0].1 = b"other bytes".to_vec();
        let path = archive(dir.path(), &tampered);
        let error = verify(&path, &thread).unwrap_err().to_string();
        assert!(error.contains("does not match its digest"), "{error}");
        // manifest.json that loads something else.
        let mut redirected = files;
        redirected[3].1 =
            serde_json::to_vec(&json!([{"Config": format!("blobs/sha256/{manifest}"),
            "Layers": []}]))
            .unwrap();
        let path = archive(dir.path(), &redirected);
        assert!(verify(&path, &thread).is_err());
        assert!(verify(&path, "thread-minion:latest").is_err());
    }
}
