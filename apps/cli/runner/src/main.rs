#[cfg(target_os = "macos")]
mod key;

#[cfg(target_os = "macos")]
mod register;
#[cfg(target_os = "macos")]
mod service;

fn main() -> anyhow::Result<()> {
    let args = std::env::args().skip(1).collect::<Vec<_>>();
    if args == ["--version"] {
        println!("hamster {}", env!("CARGO_PKG_VERSION"));
        return Ok(());
    }
    if args.is_empty()
        || args
            .iter()
            .any(|arg| matches!(arg.as_str(), "--help" | "-h"))
    {
        println!(
            "Register a Mac as a build runner.\n\n  hamster build register [--url https://<instance>]"
        );
        return Ok(());
    }
    #[cfg(target_os = "macos")]
    if let [build, command, options @ ..] = args.as_slice()
        && build == "build"
        && command == "register"
    {
        let origin = match options {
            [] => {
                use std::io::{self, Write};
                print!("Enter the HTTPS address of your Hamster instance: ");
                io::stdout().flush()?;
                let mut address = String::new();
                io::stdin().read_line(&mut address)?;
                service::https(address.trim())?
            }
            [flag, address] if flag == "--url" => service::https(address)?,
            _ => anyhow::bail!("Run hamster build register or pass --url https://<instance>."),
        };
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
