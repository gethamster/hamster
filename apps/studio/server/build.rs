//! Ship a standalone Rust installer with the installed Studio revision. Keep
//! Cargo output, developer settings and non-source files out of the payload.
use sha2::{Digest, Sha384};
use std::{env, fs, io, path::Path};

fn sources(path: &Path, files: &mut Vec<String>) -> io::Result<()> {
    for entry in fs::read_dir(path)? {
        let entry = entry?;
        let path = entry.path();
        if entry.file_type()?.is_dir() {
            sources(&path, files)?;
        } else if entry.file_type()?.is_file() && path.extension().is_some_and(|ext| ext == "rs") {
            files.push(
                path.strip_prefix("../../..")
                    .unwrap()
                    .to_str()
                    .unwrap()
                    .to_owned(),
            );
        }
    }
    Ok(())
}

fn main() -> io::Result<()> {
    let mut files = vec![
        "LICENSE".into(),
        "apps/cli/runner/Cargo.toml".into(),
        "apps/cli/runner/Cargo.lock".into(),
    ];
    let src = Path::new("../../../apps/cli/runner/src");
    println!("cargo:rerun-if-changed={}", src.display());
    sources(src, &mut files)?;
    files.sort();
    println!("cargo:rerun-if-changed=../../../apps/cli/runner/install.rs");
    let mut installer = fs::read_to_string("../../../apps/cli/runner/install.rs")?;
    installer.push_str("\nconst FILES: &[(&str, &str)] = &[\n");
    let mut digest = Sha384::new();
    for name in files {
        println!("cargo:rerun-if-changed=../../../{name}");
        let contents = fs::read_to_string(Path::new("../../..").join(&name))?;
        for bytes in [name.as_bytes(), contents.as_bytes()] {
            digest.update((bytes.len() as u64).to_be_bytes());
            digest.update(bytes);
        }
        installer.push_str(&format!("({name:?}, {contents:?}),\n"));
    }
    installer.push_str("];\n");
    installer.push_str(&format!(
        "const SOURCE_SHA384: [u8; 48] = {:?};\n",
        digest.finalize().as_slice()
    ));
    fs::write(
        Path::new(&env::var_os("OUT_DIR").unwrap()).join("hamster-install.rs"),
        installer,
    )
}
