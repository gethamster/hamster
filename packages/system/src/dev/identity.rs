//! The stack's own Zitadel. The installation identity helper provisions it on the first start
//! (a dedicated database in the stack's PostgreSQL, one container on loopback) and starts it
//! again on later starts. Its settings are loaded into this process's environment for every
//! service; settings already in the shell or `.env` select another identity service instead.
use super::{
    layout::{Layout, ports, slot},
    login, services,
};
use anyhow::{Context, Result, bail};
use std::{env, process::Command};

/// The Zitadel container; the helper's user-defined network shared with
/// PostgreSQL has the same name.
pub fn container() -> String {
    slot().container("identity")
}
const REQUIRED: [&str; 4] = [
    "SYSTEM_RUNTIME_IDENTITY_FILE",
    "SYSTEM_STUDIO_IDENTITY_FILE",
    "SYSTEM_OWNER_IDENTITY_FILE",
    "SYSTEM_POLICY_IDENTITY_FILE",
];

/// OpenShell accepts a plain-HTTP OIDC issuer only on a numeric loopback address.
pub fn issuer() -> String {
    format!("http://127.0.0.1:{}", ports().identity)
}

/// Provision or start the identity service unless one is already configured, then load it.
pub fn ensure(layout: &Layout) -> Result<()> {
    if REQUIRED.iter().all(|name| env::var_os(name).is_some()) {
        return Ok(());
    }
    eprintln!("==> Start the identity service (Zitadel)");
    let (name, postgres) = (container(), services::postgres());
    network(&name, &postgres)?;
    let state = layout.path("identity");
    // The helper imports its sibling modules, so it runs with its own directory on the path.
    let output = Command::new("python3")
        .arg(layout.system.join("apps/studio/deploy/identity/run.py"))
        .arg("--state-dir")
        .arg(&state)
        .args([
            "--postgres-container",
            &postgres,
            "--postgres-admin-user",
            "supabuild",
            "--network",
            &name,
            "--studio-origin",
            &login::origin(),
            "--issuer",
            &issuer(),
            "--port",
            &ports().identity.to_string(),
            "--name",
            &name,
            "--apply",
        ])
        .output()
        .context("running the identity helper (python3)")?;
    if !output.status.success() {
        bail!(
            "the identity service did not start: {}",
            String::from_utf8_lossy(&output.stderr).trim()
        );
    }
    let backend = state.join("backend.env");
    // Values already in the environment win, as for `.env`.
    dotenvy::from_path(&backend).with_context(|| format!("reading {}", backend.display()))?;
    for name in REQUIRED {
        anyhow::ensure!(
            env::var_os(name).is_some(),
            "the identity service did not provide {name}"
        );
    }
    Ok(())
}

fn network(network: &str, postgres: &str) -> Result<()> {
    if services::docker(&["network", "inspect", network]).is_err() {
        create_network(network)?;
    }
    let networks: serde_json::Value = serde_json::from_str(&services::docker(&[
        "container",
        "inspect",
        "--format",
        "{{json .NetworkSettings.Networks}}",
        postgres,
    ])?)?;
    // A recreated PostgreSQL container starts on the default bridge only.
    if networks.get(network).is_none() {
        services::docker(&["network", "connect", network, postgres])?;
    }
    Ok(())
}

/// Creates the identity network. Docker picks the subnet from its default pools;
/// on a machine whose pools are used up by old networks, the first free
/// `10.231.x.0/24` is used instead.
fn create_network(network: &str) -> Result<()> {
    let Err(error) = services::docker(&["network", "create", network]) else {
        return Ok(());
    };
    if !format!("{error:#}").contains("all predefined address pools") {
        return Err(error);
    }
    let subnet = free_subnet(&used_subnets()?).context(
        "Docker's address pools are full and no 10.231.x.0/24 subnet is free; \
         remove unused networks with `docker network prune`",
    )?;
    services::docker(&["network", "create", "--subnet", &subnet, network])?;
    Ok(())
}

/// The IPv4 subnets of all existing Docker networks.
fn used_subnets() -> Result<Vec<String>> {
    let ids = services::docker(&["network", "ls", "-q"])?;
    let mut args = vec![
        "network",
        "inspect",
        "--format",
        "{{range .IPAM.Config}}{{.Subnet}} {{end}}",
    ];
    args.extend(ids.lines().filter(|id| !id.is_empty()));
    Ok(services::docker(&args)?
        .split_whitespace()
        .map(str::to_owned)
        .collect())
}

// ponytail: scans one /16 of private space; widen the range if a machine fills it.
fn free_subnet(used: &[String]) -> Option<String> {
    let used: Vec<(u32, u32)> = used.iter().filter_map(|cidr| parse_cidr(cidr)).collect();
    (0..=255u32)
        .map(|third| (u32::from_be_bytes([10, 231, third as u8, 0]), 24))
        .find(|candidate| !used.iter().any(|taken| overlaps(*candidate, *taken)))
        .map(|(start, _)| format!("{}/24", std::net::Ipv4Addr::from(start)))
}

/// An IPv4 CIDR as (network address, prefix length); IPv6 and malformed values are None.
fn parse_cidr(cidr: &str) -> Option<(u32, u32)> {
    let (address, prefix) = cidr.split_once('/')?;
    let address: std::net::Ipv4Addr = address.parse().ok()?;
    let prefix: u32 = prefix.parse().ok().filter(|p| *p <= 32)?;
    Some((u32::from(address), prefix))
}

fn overlaps((a, a_prefix): (u32, u32), (b, b_prefix): (u32, u32)) -> bool {
    let prefix = a_prefix.min(b_prefix);
    let mask = if prefix == 0 {
        0
    } else {
        u32::MAX << (32 - prefix)
    };
    a & mask == b & mask
}

#[cfg(test)]
mod subnet_tests {
    use super::*;

    fn used(cidrs: &[&str]) -> Vec<String> {
        cidrs.iter().map(|c| (*c).to_owned()).collect()
    }

    #[test]
    fn the_first_free_subnet_skips_every_overlap() {
        assert_eq!(free_subnet(&[]).as_deref(), Some("10.231.0.0/24"));
        // .0 taken exactly, .1 covered by a wider /23 that starts at .0, .2 taken.
        let taken = used(&[
            "10.231.0.0/24",
            "10.231.0.0/23",
            "10.231.2.0/24",
            "fd00::/64",
        ]);
        assert_eq!(free_subnet(&taken).as_deref(), Some("10.231.3.0/24"));
    }

    #[test]
    fn a_wider_network_that_covers_the_range_leaves_nothing() {
        assert_eq!(free_subnet(&used(&["10.0.0.0/8"])), None);
        assert_eq!(free_subnet(&used(&["10.231.0.0/16"])), None);
    }

    #[test]
    fn malformed_and_ipv6_subnets_are_ignored() {
        assert_eq!(parse_cidr("fd00::/64"), None);
        assert_eq!(parse_cidr("10.0.0.0/33"), None);
        assert_eq!(parse_cidr("garbage"), None);
        assert_eq!(
            parse_cidr("10.231.7.0/24"),
            Some((u32::from_be_bytes([10, 231, 7, 0]), 24))
        );
    }

    /// Creates and removes a real network; run with --ignored where Docker's pools are full.
    #[test]
    #[ignore = "needs Docker"]
    fn a_network_is_created_when_the_default_pools_are_full() {
        let name = "system-dev-subnet-probe";
        let _ = services::docker(&["network", "rm", name]);
        create_network(name).expect("network created");
        let subnet = services::docker(&[
            "network",
            "inspect",
            "--format",
            "{{range .IPAM.Config}}{{.Subnet}}{{end}}",
            name,
        ])
        .expect("inspect");
        services::docker(&["network", "rm", name]).expect("cleanup");
        println!("created on {subnet}");
    }
}
