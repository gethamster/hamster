//! Compiled with rustc on the first Mac. Studio adds its release's locked Rust
//! sources as FILES. Building locally works even when no Mac is online.
use std::{
    env, fs, io,
    io::Write,
    os::unix::fs::DirBuilderExt,
    path::{Path, PathBuf},
    process::{Command, Stdio},
};

// Use the system digest utility so even the first install can verify the
// release payload before compiling crates or executing any build scripts.
fn verify() -> io::Result<()> {
    let mut child = Command::new("/usr/bin/openssl")
        .args(["dgst", "-sha384", "-binary"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()?;
    let mut input = child.stdin.take().unwrap();
    for &(name, contents) in FILES {
        for bytes in [name.as_bytes(), contents.as_bytes()] {
            input.write_all(&(bytes.len() as u64).to_be_bytes())?;
            input.write_all(bytes)?;
        }
    }
    drop(input);
    let result = child.wait_with_output()?;
    if !result.status.success() || result.stdout != SOURCE_SHA384 {
        return Err(io::Error::other(
            "The CLI payload failed SHA-384 verification. Download the installer again.",
        ));
    }
    Ok(())
}

fn install(work: &Path, bin: &Path) -> io::Result<()> {
    for &(name, contents) in FILES {
        let path = work.join(name);
        fs::create_dir_all(path.parent().unwrap())?;
        fs::write(path, contents)?;
    }
    let target = work.join("target");
    if !Command::new("cargo")
        .current_dir(work.join("apps/cli/runner"))
        .args(["build", "--locked", "--release", "--target-dir"])
        .arg(&target)
        .status()?
        .success()
    {
        return Err(io::Error::other(
            "The Rust build failed. The installed CLI is unchanged.",
        ));
    }
    let built = target.join("release/hamster");
    if !Command::new(&built).arg("--version").status()?.success() {
        return Err(io::Error::other("This CLI cannot run on this Mac."));
    }
    fs::rename(built, bin)
}

fn main() -> io::Result<()> {
    if !cfg!(target_os = "macos") {
        return Err(io::Error::other("Run this installer on a Mac."));
    }
    verify()?;
    let home = env::var_os("HOME").ok_or_else(|| io::Error::other("Sign in to this Mac first."))?;
    let folder = PathBuf::from(home).join(".local/bin");
    fs::create_dir_all(&folder)?;
    let bin = folder.join("hamster");
    let work = folder.join(format!(".hamster-install-{}", std::process::id()));
    fs::DirBuilder::new().mode(0o700).create(&work)?;
    let result = install(&work, &bin);
    fs::remove_dir_all(&work)?;
    result?;
    println!("Installed {}", bin.display());
    let args: Vec<_> = env::args_os().skip(1).collect();
    if !args.is_empty() && !Command::new(bin).args(args).status()?.success() {
        return Err(io::Error::other(
            "Hamster is installed. Registration did not finish.",
        ));
    }
    Ok(())
}
