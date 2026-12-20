#[cfg(target_os = "macos")]
mod key;

#[cfg(target_os = "macos")]
mod register;
#[cfg(target_os = "macos")]
mod service;

fn main() -> anyhow::Result<()> {
    let args = std::env::args().skip(1).collect::<Vec<_>>();
    if args.is_empty()
        || args
            .iter()
            .any(|arg| matches!(arg.as_str(), "--help" | "-h"))
    {
        println!(
            "Register a Mac as a build runner.\n\n  hamster build register --url https://<instance>"
        );
        return Ok(());
    }
    #[cfg(target_os = "macos")]
    if let [build, command, flag, origin] = args.as_slice()
        && build == "build"
        && command == "register"
        && flag == "--url"
    {
        let origin = service::https(origin)?;
        let id = register::run(&origin)?;
        return service::install(&origin, id);
    }
    #[cfg(target_os = "macos")]
    if let [build, run, url, origin, id_flag, id] = args.as_slice()
        && build == "build"
        && run == "run"
        && url == "--url"
        && id_flag == "--id"
    {
        return service::run(origin, id.parse()?);
    }
    anyhow::bail!("On your Mac, run hamster build register --url https://<instance>.")
}
