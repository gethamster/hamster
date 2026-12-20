include!(concat!(env!("OUT_DIR"), "/adam_modules.rs"));
mod runtime_role;
mod setup_only;

mod delivery_runtime {
    include!(concat!(env!("OUT_DIR"), "/delivery/adam_modules.rs"));

    pub(super) fn main() {
        __adam_main();
    }
}

#[cfg(test)]
mod guidance_tests;

fn main() {
    // A Chief conversation's command: confine it to its directory, then run it.
    let mut raw = std::env::args().skip(1);
    if raw.next().as_deref() == Some(system_agent::conversation_sandbox::COMMAND) {
        let rest: Vec<String> = raw.collect();
        std::process::exit(system_agent::conversation_sandbox::main(&rest));
    }
    // Before anything starts a runtime: one worker for each CPU this process may use.
    system_agent::parallelism::bound_runtime();
    let arguments: Vec<String> = std::env::args().skip(1).collect();
    // Host-side provider lifecycle for delivery sandboxes and team workspaces.
    match arguments.first().map(String::as_str) {
        Some("check-p384-session") => {
            if let Err(error) = system_agent::conversation_auth::check_p384_session() {
                eprintln!("{error:#}");
                std::process::exit(1);
            }
            println!("P-384 Studio session verified");
            return;
        }
        Some("source-credential" | "source-restore") => {
            let result = if arguments[0] == "source-credential" {
                system_agent::source_checkout::credential(&arguments[1..])
            } else {
                system_agent::source_checkout::restore(&arguments[1..])
            };
            if let Err(error) = result {
                eprintln!("{error:#}");
                std::process::exit(1);
            }
            return;
        }
        Some("provider-environment") => {
            if let Err(error) = system_agent::provider_environment::main(&arguments[1..]) {
                eprintln!("{error:#}");
                std::process::exit(1);
            }
            return;
        }
        // The built-in coding session hosts its own loop; the other harnesses exec a CLI.
        Some("coding-exec") if arguments.get(1).map(String::as_str) == Some("native") => {
            std::process::exit(system_agent::native_coding::main(&arguments[2..]))
        }
        Some("coding-exec") => {
            if let Err(error) = system_agent::coding_auth::main(&arguments[1..]) {
                eprintln!("{error:#}");
                std::process::exit(1);
            }
        }
        Some("web-tools") => std::process::exit(system_agent::web_research::main()),
        Some("system-relay") => std::process::exit(system_agent::system_relay::main()),
        // A delivery's coding session reads and searches knowledge on demand.
        Some("knowledge") => {
            std::process::exit(system_agent::knowledge_fetch::main(&arguments[1..]))
        }
        // The lifecycle owner's ask, before a stop, that running coding sessions end.
        Some("coding-wind-down") => {
            std::process::exit(system_agent::coding::wind_down::main(&arguments[1..]))
        }
        Some("code-restore") => {
            std::process::exit(system_agent::code_checkpoint::main(&arguments[1..]))
        }
        Some("minion-owner") => {
            std::process::exit(system_agent::sandbox_owner::main(&arguments[1..]))
        }
        _ => {}
    }
    let starts_runtime = arguments.first().is_some_and(|command| {
        matches!(
            command.as_str(),
            "serve" | "worker" | "adam-worker" | "invoke" | "adam-invoke"
        )
    }) && !arguments
        .iter()
        .any(|argument| matches!(argument.as_str(), "-h" | "--help"));
    if starts_runtime {
        let setup = match std::env::var("SYSTEM_SETUP_ONLY") {
            Ok(value) => setup_only::selected(Some(&value)),
            Err(std::env::VarError::NotPresent) => Ok(false),
            Err(std::env::VarError::NotUnicode(_)) => {
                Err(anyhow::anyhow!("SYSTEM_SETUP_ONLY must be 0 or 1"))
            }
        };
        match setup {
            Ok(true) => {
                if let Err(error) = setup_only::run(&arguments) {
                    eprintln!("System unconfigured startup failed: {error}");
                    std::process::exit(2);
                }
                return;
            }
            Ok(false) => {}
            Err(error) => startup_failed(&format!("System startup configuration failed: {error}")),
        }
    }
    let role = match selected_role(starts_runtime) {
        Ok(role) => role,
        Err(error) => startup_failed(&format!("System agent role configuration failed: {error}")),
    };
    if starts_runtime {
        let validation = system_agent::minion::validate_startup()
            .and_then(|_| system_agent::execution::ExecutionConfig::from_env())
            .and_then(|_| {
                system_agent::model_access::install_from_env().map_err(anyhow::Error::msg)
            })
            .and_then(|_| {
                match std::env::var("SYSTEM_AGENT_NATIVE_BUDGETS").as_deref() {
                    Ok("1") => system_agent::budgets::install(),
                    Ok("0") | Err(_) => system_agent::budgets::install_timing(),
                    Ok(_) => anyhow::bail!("SYSTEM_AGENT_NATIVE_BUDGETS must be0 or1"),
                }
                Ok(())
            })
            .and_then(|_| system_agent::channels::prewarm::validate_config())
            .and_then(|_| {
                // A bound minion journals no observations (`channels::observe`) and starts
                // with `--no-schedules`, so nothing flushes one either: it has no spool.
                if system_agent::minion::active() {
                    return Ok(());
                }
                system_agent::channels::observations::validate_spool().map(|_| ())
            });
        if let Err(error) = validation {
            startup_failed(&format!("System startup configuration failed: {error}"));
        }
    }
    match role {
        runtime_role::Role::Discovery => __adam_main(),
        runtime_role::Role::Delivery => {
            if arguments.first().map(String::as_str) == Some("serve") {
                system_agent::preview_runtime::start();
                system_agent::validation::review::start();
            }
            delivery_runtime::main()
        }
    }
}

/// Ends a start that cannot run. The sandbox entry names a file for the message
/// (`SYSTEM_AGENT_START_FAILURE`), so the lifecycle owner reports this cause at once
/// instead of waiting out its readiness wait for an agent that never serves.
fn startup_failed(message: &str) -> ! {
    eprintln!("{message}");
    if let Some(path) = std::env::var_os("SYSTEM_AGENT_START_FAILURE")
        && let Err(error) = std::fs::write(&path, message)
    {
        eprintln!("recording the startup failure failed: {error}");
    }
    std::process::exit(2);
}

fn selected_role(starts_runtime: bool) -> anyhow::Result<runtime_role::Role> {
    let requested = match std::env::var("SYSTEM_AGENT_ROLE") {
        Ok(value) => Some(value),
        Err(std::env::VarError::NotPresent) => None,
        Err(error) => return Err(error.into()),
    };
    let binding = system_agent::minion::binding()?;
    runtime_role::Role::select(
        requested.as_deref(),
        binding.map(|binding| binding.kind.as_str()),
        starts_runtime,
    )
}

#[cfg(test)]
mod tests {
    use super::ADAM_MANIFEST;

    #[test]
    fn every_linked_agent_has_explicit_scoped_tools_and_shared_policy() {
        // Chief is the only agent: no specialists or other child agents.
        let expected = [""];
        let paths: std::collections::BTreeSet<_> = ADAM_MANIFEST
            .nodes
            .iter()
            .map(|node| node.logical_path)
            .collect();
        assert_eq!(paths, expected.into_iter().collect());
        for node in ADAM_MANIFEST.nodes {
            let module = node
                .modules
                .iter()
                .find(|m| m.logical_path == "agent.rs")
                .expect("Every node must author its execution configuration");
            let adam::Export::Agent(config) = (module.export)() else {
                panic!("Agent config must export a native agent");
            };
            assert_eq!(config.default_tools, Some(false), "{}", node.logical_path);
            assert_eq!(config.tool, Some(!node.logical_path.is_empty()));
            assert!(node.extensions.iter().any(|ext| ext.namespace == "shared"));
            let sandbox = node
                .modules
                .iter()
                .find(|m| m.logical_path == "sandbox.rs")
                .expect("Each agent needs an independent sandbox");
            let adam::Export::Sandbox(sandbox) = (sandbox.export)() else {
                panic!("Sandbox module must export a native sandbox");
            };
            assert!(matches!(sandbox.as_ref(), adam::SandboxDefinition::Own(_)));
            // Chief reads and writes its OKF knowledge tree as files (ADR 0007) and runs
            // journaled shell commands (#507). Web tools run through Studio; raw web_fetch stays absent.
            for prohibited in ["agent", "web_fetch"] {
                let path = format!("tools/{prohibited}.rs");
                assert!(
                    !node.modules.iter().any(|m| m.logical_path == path),
                    "{path}"
                );
            }
        }
    }

    #[test]
    fn a_workspace_minion_serves_its_binding_health() {
        assert!(super::serves_minion_health(
            ADAM_MANIFEST.nodes[0].modules.iter().map(|m| (m.export)())
        ));
    }
}

#[cfg(test)]
mod delivery_tests {
    use super::delivery_runtime::ADAM_MANIFEST;

    #[test]
    fn delivery_is_one_agent_without_discovery_specialists_or_file_tools() {
        let paths: Vec<_> = ADAM_MANIFEST
            .nodes
            .iter()
            .map(|node| node.logical_path)
            .collect();
        assert_eq!(paths, [""]);
        let node = &ADAM_MANIFEST.nodes[0];
        let module = node
            .modules
            .iter()
            .find(|module| module.logical_path == "agent.rs")
            .expect("delivery execution configuration");
        let adam::Export::Agent(config) = (module.export)() else {
            panic!("delivery agent export");
        };
        assert_eq!(config.default_tools, Some(false));
        // Only the shared policy extension, which adds instructions and no tools.
        let namespaces: Vec<_> = node.extensions.iter().map(|ext| ext.namespace).collect();
        assert_eq!(
            namespaces,
            ["shared"],
            "delivery has no Discovery extensions"
        );
        for module in node.extensions[0]
            .package
            .nodes
            .iter()
            .flat_map(|n| n.modules)
        {
            assert!(
                matches!(
                    (module.export)(),
                    adam::Export::Extension(_) | adam::Export::Instructions(_)
                ),
                "shared extension adds only instructions: {}",
                module.logical_path
            );
        }
        // The minion has no shell, file tools, child agents, web fetches or Chief's catalog:
        // the coding session does all the work on the code. Foundry, 12 November 2026: a
        // minion told not to work in its shell spent 18 of 26 model calls there.
        for prohibited in [
            "bash",
            "agent",
            "read_file",
            "write_file",
            "web_fetch",
            "system",
        ] {
            let path = format!("tools/{prohibited}.rs");
            assert!(
                !node
                    .modules
                    .iter()
                    .any(|module| module.logical_path == path),
                "{path}"
            );
        }
    }

    #[test]
    fn a_thread_minion_serves_its_binding_health() {
        assert!(super::serves_minion_health(
            ADAM_MANIFEST.nodes[0].modules.iter().map(|m| (m.export)())
        ));
    }
}

/// Whether a manifest's exports serve `GET` on the minion health route
/// (`system_agent::minion::HEALTH_PATH`), which answers the loaded binding.
#[cfg(test)]
fn serves_minion_health(mut exports: impl Iterator<Item = adam::Export>) -> bool {
    exports.any(|export| {
        let adam::Export::Channel(channel) = export else {
            return false;
        };
        channel.describe().routes.iter().any(|route| {
            route.path == system_agent::minion::HEALTH_PATH
                && route.method == adam::channel::ChannelRouteMethod::Get
        })
    })
}
