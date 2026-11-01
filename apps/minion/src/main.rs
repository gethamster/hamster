//! Thread minion: the delivery agent that runs inside one thread's sandbox.
//! It reuses System's owning client code; its authored definition is separate
//! from Chief and starts only with an owner-prepared minion binding.
include!(concat!(env!("OUT_DIR"), "/adam_modules.rs"));

fn main() {
    if std::env::args().nth(1).as_deref() == Some("system-relay") {
        std::process::exit(system_agent::system_relay::main());
    }
    let serving = std::env::args().nth(1).is_some_and(|command| {
        matches!(
            command.as_str(),
            "serve" | "worker" | "adam-worker" | "invoke" | "adam-invoke"
        )
    });
    if serving {
        let validation = (if system_agent::minion::active() {
            Ok(())
        } else {
            Err(anyhow::anyhow!(
                "The thread minion requires SYSTEM_MINION_CONFIG"
            ))
        })
        .and_then(|_| system_agent::minion::validate_startup())
        .and_then(|_| system_agent::execution::ExecutionConfig::from_env().map(|_| ()))
        .and_then(|_| system_agent::model_access::install_from_env().map_err(anyhow::Error::msg))
        .and_then(|_| system_agent::channels::prewarm::validate_config());
        if let Err(error) = validation {
            eprintln!("Thread minion startup configuration failed: {error}");
            std::process::exit(2);
        }
    }
    __adam_main();
}

#[cfg(test)]
mod tests {
    use super::ADAM_MANIFEST;

    #[test]
    fn minion_is_one_delivery_agent_without_chief_specialists_or_file_tools() {
        let paths: Vec<_> = ADAM_MANIFEST.nodes.iter().map(|n| n.logical_path).collect();
        assert_eq!(paths, [""], "no specialists");
        let node = &ADAM_MANIFEST.nodes[0];
        let module = node
            .modules
            .iter()
            .find(|m| m.logical_path == "agent.rs")
            .expect("authored execution configuration");
        let adam::Export::Agent(config) = (module.export)() else {
            panic!("agent export");
        };
        assert_eq!(config.default_tools, Some(false));
        assert!(node.extensions.is_empty(), "no shared Chief skills");
        for prohibited in [
            "agent",
            "bash",
            "read_file",
            "write_file",
            "web_fetch",
            "system",
        ] {
            let path = format!("tools/{prohibited}.rs");
            assert!(
                !node.modules.iter().any(|m| m.logical_path == path),
                "{path}"
            );
        }
    }
}
