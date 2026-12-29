use super::*;
use serde_json::json;
use std::process::Command;

const NAMES: [&str; 2] = ["openshell-sandbox", "openshell-supervisor"];

/// Stands in for Docker. Each line of an "archive" is `<asked> <answered>`: once loaded, Docker
/// answers a question about `<asked>` with `<answered>`. Every call is recorded.
const DOCKER: &str = r#"#!/bin/sh
echo "$@" >> "$0.calls"
case "$1 $2" in
  "load --quiet") cat "$4" >> "$0.images" ;;
  "image inspect")
    [ -f "$0.images" ] || exit 1
    while read -r asked answered; do
      if [ "$asked" = "$5" ]; then echo "$answered"; exit 0; fi
    done < "$0.images"
    exit 1 ;;
esac
"#;

fn sha(character: char) -> String {
    format!("sha256:{}", character.to_string().repeat(64))
}

fn image(name: &str, digest: &str) -> String {
    format!("registry.example.com/releases/{name}@{digest}")
}

fn other(name: &str) -> &'static str {
    NAMES.into_iter().find(|other| *other != name).unwrap()
}

/// The names the start program and the packaging must both accept, or both refuse.
fn cases(kind: &str, name: &str) -> Vec<String> {
    let cases: Value = serde_json::from_str(include_str!(
        "../../../../../distribution/native/openshell-image-name-cases.json"
    ))
    .unwrap();
    let cases = cases[kind].as_array().unwrap();
    assert!(!cases.is_empty());
    cases
        .iter()
        .map(|case| {
            case.as_str()
                .unwrap()
                .replace("{name}", name)
                .replace("{other}", other(name))
                .replace("{digest}", &sha('7'))
        })
        .collect()
}

struct Package {
    root: tempfile::TempDir,
    index: Value,
}

impl Package {
    /// A package whose two archives hold exactly the images its list names.
    fn new(reference: impl Fn(&str) -> String) -> Self {
        let root = tempfile::tempdir().unwrap();
        fs::create_dir(root.path().join("runtime-images")).unwrap();
        // A child process writes the program: another test's fork cannot hold it open for
        // writing, which Linux would answer with "text file busy".
        let written = Command::new("/bin/sh")
            .args(["-c", r#"printf '%s' "$2" > "$1" && chmod 700 "$1""#, "sh"])
            .arg(root.path().join("docker"))
            .arg(DOCKER)
            .status()
            .unwrap();
        assert!(written.success());
        let mut index = json!({"schema_version": 1, "platform": PLATFORM, "images": {}});
        for (name, id, manifest) in [
            (NAMES[0], sha('1'), sha('2')),
            (NAMES[1], sha('3'), sha('4')),
        ] {
            index["images"][name] = json!({
                "reference": reference(name),
                "file": format!("{name}.oci.tar"),
                "id": id,
                "manifest": manifest,
            });
        }
        let package = Self { root, index };
        for name in NAMES {
            let id = package.index["images"][name]["id"].as_str().unwrap();
            package.archive(name, id, id);
        }
        package
    }

    fn archive(&self, name: &str, asked: &str, answered: &str) {
        let path = self.root.path().join("runtime-images");
        fs::write(
            path.join(format!("{name}.oci.tar")),
            format!("{asked} {answered}\n"),
        )
        .unwrap();
    }

    fn load(&self) -> Result<(String, String)> {
        fs::write(
            self.root.path().join("runtime-images/images.json"),
            serde_json::to_vec(&self.index).unwrap(),
        )
        .unwrap();
        load(&self.root.path().join("docker"), self.root.path())
    }

    fn docker_calls(&self) -> String {
        fs::read_to_string(self.root.path().join("docker.calls")).unwrap_or_default()
    }
}

#[test]
fn missing_bundle_never_falls_back_to_a_registry_image() {
    let root = tempfile::tempdir().unwrap();
    let error = load(&root.path().join("must-not-run-docker"), root.path()).unwrap_err();
    assert!(
        error
            .to_string()
            .contains("must include its verified local runtime images")
    );
}

/// The packaging copies these names into the package. A name this program would refuse fails
/// here, before a package with it is built.
#[test]
fn the_names_we_package_today_are_accepted() {
    let pins: Value = serde_json::from_str(include_str!(
        "../../../../../distribution/native/openshell-runtime-images.json"
    ))
    .unwrap();
    for platform in ["linux/amd64", "linux/arm64"] {
        let images = &pins["platforms"][platform]["images"];
        let package =
            Package::new(|name| images[name]["index_reference"].as_str().unwrap().to_owned());
        assert_eq!(package.load().unwrap(), (sha('1'), sha('3')), "{platform}");
    }
}

#[test]
fn new_names_are_accepted_from_any_registry_or_none() {
    for reference in cases("accepted", NAMES[0]) {
        let package = Package::new(|name| reference.replace(NAMES[0], name));
        assert_eq!(package.load().unwrap(), (sha('1'), sha('3')), "{reference}");
        // The name is only a label: Docker is never asked for it, and nothing is fetched.
        let calls = package.docker_calls();
        assert!(!calls.contains("pull"), "{calls}");
        assert!(!calls.contains(&sha('7')), "{calls}");
    }
}

#[test]
fn an_unknown_name_is_refused_before_its_image_is_loaded() {
    for name in NAMES {
        for reference in cases("refused", name) {
            let mut package = Package::new(|name| image(name, &sha('7')));
            package.index["images"][name]["reference"] = json!(reference);
            let error = package.load().unwrap_err().to_string();
            assert!(
                error.contains(&format!("does not name {name} with a full sha256 digest")),
                "{reference:?}: {error}"
            );
            assert!(!package.docker_calls().contains(&format!("{name}.oci.tar")));
        }
    }
}

#[test]
fn exchanged_images_are_refused() {
    let package = Package::new(|name| image(other(name), &sha('7')));
    let error = package.load().unwrap_err().to_string();
    assert!(
        error.contains("does not name openshell-sandbox with"),
        "{error}"
    );
    assert_eq!(package.docker_calls(), "");
}

/// Each processor can have its own digests. The packaging picks them; this program takes the
/// package for its own processor and refuses the other one.
#[test]
fn each_processor_takes_only_the_package_with_its_own_digests() {
    for (platform, digest) in [("linux/amd64", sha('a')), ("linux/arm64", sha('b'))] {
        let mut package = Package::new(|name| format!("{name}@{digest}"));
        package.index["platform"] = json!(platform);
        let loaded = package.load();
        if platform == PLATFORM {
            assert_eq!(loaded.unwrap(), (sha('1'), sha('3')));
        } else {
            let error = loaded.unwrap_err().to_string();
            assert!(error.contains("architecture differs"), "{error}");
            assert_eq!(package.docker_calls(), "");
        }
    }
}

#[test]
fn docker_must_report_an_identity_from_the_list() {
    for name in NAMES {
        let package = Package::new(|name| image(name, &sha('7')));
        let listed = package.index["images"][name]["id"].as_str().unwrap();
        // The archive holds another image; or Docker answers with another image.
        for (asked, answered) in [(sha('9'), sha('9')), (listed.to_owned(), sha('9'))] {
            fs::remove_file(package.root.path().join("docker.images")).ok();
            package.archive(name, &asked, &answered);
            let error = package.load().unwrap_err().to_string();
            assert!(
                error.contains(&format!("local {name} runtime identity differs after load")),
                "{error}"
            );
        }
    }
}

#[test]
fn a_list_without_a_full_identity_is_refused_before_docker_runs() {
    for field in ["id", "manifest"] {
        let mut package = Package::new(|name| image(name, &sha('7')));
        package.index["images"][NAMES[0]][field] = json!("sha256:77");
        let error = package.load().unwrap_err().to_string();
        assert!(error.contains("runtime identity is missing"), "{error}");
        assert_eq!(package.docker_calls(), "");
    }
}
