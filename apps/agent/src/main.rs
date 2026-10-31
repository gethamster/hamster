include!(concat!(env!("OUT_DIR"), "/adam_modules.rs"));
mod setup_only;

#[cfg(test)]
mod guidance_tests;

fn main() {
    let arguments: Vec<String> = std::env::args().skip(1).collect();
    // Host-side provider lifecycle for thread minions and team workspaces.
    match arguments.first().map(String::as_str) {
        Some("system-relay") => std::process::exit(system_agent::system_relay::main()),
        Some("minion-owner") => {
            std::process::exit(system_agent::minion_owner::main(&arguments[1..]))
        }
        Some("minion-ingress") => {
            std::process::exit(system_agent::minion_owner::ingress_main(&arguments[1..]))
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
            Err(error) => {
                eprintln!("System startup configuration failed: {error}");
                std::process::exit(2);
            }
        }
        let validation = system_agent::minion::validate_startup()
            .and_then(|_| system_agent::execution::ExecutionConfig::from_env())
            .and_then(|_| {
                system_agent::model_access::install_from_env().map_err(anyhow::Error::msg)
            })
            .and_then(|_| {
                match std::env::var("SYSTEM_AGENT_NATIVE_BUDGETS").as_deref() {
                    Ok("1") => system_agent::budgets::install(),
                    Ok("0") | Err(_) => {}
                    Ok(_) => anyhow::bail!("SYSTEM_AGENT_NATIVE_BUDGETS must be0 or1"),
                }
                Ok(())
            })
            .and_then(|_| system_agent::channels::prewarm::validate_config())
            .and_then(|_| system_agent::channels::observations::validate_spool().map(|_| ()));
        if let Err(error) = validation {
            eprintln!("System startup configuration failed: {error}");
            std::process::exit(2);
        }
    }
    __adam_main();
}

#[cfg(test)]
mod tests {
    use super::ADAM_MANIFEST;

    #[test]
    fn every_linked_agent_has_explicit_scoped_tools_and_shared_policy() {
        let expected = [
            "",
            "subagents/architect",
            "subagents/delivery-steward",
            "subagents/knowledge-curator",
            "subagents/planner",
            "subagents/product-author",
            "subagents/researcher",
        ];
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
            // Chief reads and writes its OKF knowledge tree as files (ADR 0007). Subagents keep the
            // original no-file-tools policy and run in their own sandboxes, which do not hold
            // that tree; giving them file tools is a separate policy decision.
            let file_tools: &[&str] = if node.logical_path.is_empty() {
                &[]
            } else {
                &["read_file", "write_file"]
            };
            for prohibited in ["agent", "bash", "web_fetch"].iter().chain(file_tools) {
                let path = format!("tools/{prohibited}.rs");
                assert!(
                    !node.modules.iter().any(|m| m.logical_path == path),
                    "{path}"
                );
            }
        }
    }
}
