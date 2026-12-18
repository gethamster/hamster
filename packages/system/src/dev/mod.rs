//! `system dev` (`cargo dev`): the complete local System stack from one command.
//! Studio, Chief in its team workspace sandbox and thread minions in OpenShell
//! sandboxes (ADR 0005/0006). Credentials and data stay in a private state
//! directory outside the checkout; see apps/cli/README.md.
mod access;
mod build;
mod gateway;
mod github_app;
mod identity;
mod integrations;
mod layout;
mod leftovers;
mod login;
mod model_broker;
mod model_choice;
mod orphans;
mod our_git;
mod preparation;
mod s3;
mod secrets;
mod services;
mod stack;
mod supervise;
mod tls_proxy;
mod tools;

use anyhow::{Result, bail};
use std::io::{self, BufRead, IsTerminal, Write};

pub const USAGE: &str = "\
Local development (from the System checkout). Adam is the revision System pins;
set SUPABUILD_ADAM_DIR to build against a local Adam checkout instead.
Credentials come from a gitignored .env there; see .env.example.
SUPABUILD_DEV_SLOT=N (1-9) runs another stack beside the default one (slot 0):
its ports are shifted by N*1000 and its names end in -N.
  cargo dev [up] [--no-open] [--no-sandboxes]
                               Build and run everything; Ctrl-C stops it. --no-sandboxes skips
                               sandbox images, the OpenShell gateway and sandbox placement:
                               Studio, sign-in, Postgres, RustFS and the System MCP only
  cargo dev login [--teammate] Print how to sign in (seeded account or a two-minute link)
  cargo dev status             Show ports and sandboxes
  cargo dev github-app [--org ORG] [--origin URL]... [--local] [--public] [--name NAME]
                               Create a GitHub App for the local stack and/or hosted Studio origins;
                               --public lets any GitHub account install it
  cargo dev reset              Delete all local data (asks first)
";

pub fn run(args: &[String]) -> Result<()> {
    let args: Vec<&str> = args.iter().map(String::as_str).collect();
    let teammate = args.contains(&"--teammate");
    match args.first().copied() {
        None | Some("up") | Some("--no-open") | Some("--no-sandboxes") => stack::up(
            &layout::Layout::discover()?,
            !args.contains(&"--no-open"),
            !args.contains(&"--no-sandboxes"),
        ),
        Some("login") => {
            let layout = layout::Layout::discover()?;
            stack::fixture(&layout)?;
            let secrets = secrets::ensure(&layout)?;
            let who = if teammate {
                login::TEAMMATE
            } else {
                login::FOUNDER
            };
            println!("{}", login::sign_in(&layout, &secrets, who).0);
            Ok(())
        }
        Some("github-app") => {
            let layout = layout::Layout::discover()?;
            github_app::run(&layout, login::origin(), &args[1..])
        }
        Some("status") => stack::status(&layout::Layout::discover()?),
        Some("reset") => {
            let layout = layout::Layout::discover()?;
            if !args.contains(&"--yes") && !confirm(&layout)? {
                bail!("reset cancelled");
            }
            stack::reset(&layout)
        }
        Some("_tls-proxy") => tls_proxy::run_cli(&args[1..]),
        Some("help") | Some("--help") => {
            print!("{USAGE}");
            Ok(())
        }
        Some(other) => bail!("unknown dev command `{other}`\n{USAGE}"),
    }
}

fn confirm(layout: &layout::Layout) -> Result<bool> {
    if !io::stdin().is_terminal() {
        bail!("reset needs confirmation; pass --yes");
    }
    eprint!(
        "Delete all local System data of slot {} in {} and its Docker containers/volumes? Type `reset`: ",
        layout::slot().number(),
        layout.state.display()
    );
    io::stderr().flush()?;
    let mut answer = String::new();
    io::stdin().lock().read_line(&mut answer)?;
    Ok(answer.trim() == "reset")
}
