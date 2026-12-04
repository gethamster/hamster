//! The address of this machine on the container network that thread sandboxes use, where
//! Studio opens its Git-only listener. On a Mac that is the host side of the container
//! runtime's VM bridge (OrbStack's `bridge100`); on Linux, Docker's `docker0`. A LAN, VPN
//! or Thunderbolt interface is never chosen, so Our Git is not opened to other machines.
use std::{net::Ipv4Addr, process::Command};

/// The bridge address, or `None` when this machine has none (for example Docker Desktop on
/// a Mac, whose VM has no host-side bridge): Studio then runs without the Git listener.
pub(super) fn address() -> Option<Ipv4Addr> {
    if cfg!(target_os = "macos") {
        let output = run("/sbin/ifconfig", &[])?;
        mac_bridge(&output)
    } else {
        ["/usr/sbin/ip", "/sbin/ip", "/usr/bin/ip", "/bin/ip"]
            .iter()
            .find_map(|ip| run(ip, &["-4", "-o", "addr", "show", "dev", "docker0"]))
            .and_then(|output| docker0(&output))
    }
}

fn run(program: &str, args: &[&str]) -> Option<String> {
    let output = Command::new(program).args(args).output().ok()?;
    output
        .status
        .success()
        .then(|| String::from_utf8_lossy(&output.stdout).into_owned())
}

/// The private IPv4 address of the first `bridgeN` interface with N of 100 or more in
/// `ifconfig` output. macOS numbers the bridges it makes for virtual machines from 100;
/// `bridge0` is the Thunderbolt bridge, which can face other machines.
fn mac_bridge(ifconfig: &str) -> Option<Ipv4Addr> {
    let mut bridge = false;
    for line in ifconfig.lines() {
        if !line.starts_with(char::is_whitespace) {
            let name = line.split(':').next().unwrap_or_default();
            bridge = name
                .strip_prefix("bridge")
                .and_then(|number| number.parse::<u32>().ok())
                .is_some_and(|number| number >= 100);
            continue;
        }
        let mut words = line.split_whitespace();
        if bridge
            && words.next() == Some("inet")
            && let Some(Ok(address)) = words.next().map(str::parse::<Ipv4Addr>)
            && address.is_private()
        {
            return Some(address);
        }
    }
    None
}

/// The private IPv4 address in `ip -4 -o addr show dev docker0` output.
fn docker0(output: &str) -> Option<Ipv4Addr> {
    output.lines().find_map(|line| {
        let mut words = line.split_whitespace();
        words.find(|word| *word == "inet")?;
        let address: Ipv4Addr = words.next()?.split('/').next()?.parse().ok()?;
        address.is_private().then_some(address)
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_mac_uses_only_a_virtual_machine_bridge() {
        let ifconfig = "lo0: flags=8049<UP,LOOPBACK,RUNNING,MULTICAST> mtu 16384
\tinet 127.0.0.1 netmask 0xff000000
en0: flags=8863<UP,BROADCAST,SMART,RUNNING,SIMPLEX,MULTICAST> mtu 1500
\tinet 192.168.1.14 netmask 0xffffff00 broadcast 192.168.1.255
bridge0: flags=8863<UP,BROADCAST,SMART,RUNNING,SIMPLEX,MULTICAST> mtu 1500
\tinet 169.254.10.2 netmask 0xffff0000
\tinet 10.1.1.1 netmask 0xffffff00
utun3: flags=8051<UP,POINTOPOINT,RUNNING,MULTICAST> mtu 1380
\tinet 100.64.0.2 --> 100.64.0.2 netmask 0xffffffff
bridge100: flags=8a63<UP,BROADCAST,SMART,RUNNING,ALLMULTI,SIMPLEX,MULTICAST> mtu 1500
\tinet6 fe80::1%bridge100 prefixlen 64 scopeid 0x13
\tinet 192.168.139.3 netmask 0xfffffe00 broadcast 192.168.139.255
";
        assert_eq!(mac_bridge(ifconfig), Some(Ipv4Addr::new(192, 168, 139, 3)));
        let lan_only = "en0: flags=8863<UP> mtu 1500\n\tinet 192.168.1.14 netmask 0xffffff00\nbridge0: flags=8863<UP> mtu 1500\n\tinet 10.1.1.1 netmask 0xffffff00\n";
        assert_eq!(mac_bridge(lan_only), None);
        assert_eq!(mac_bridge(""), None);
    }

    #[test]
    fn linux_uses_docker0() {
        let output = "4: docker0    inet 172.17.0.1/16 brd 172.17.255.255 scope global docker0\\       valid_lft forever preferred_lft forever\n";
        assert_eq!(docker0(output), Some(Ipv4Addr::new(172, 17, 0, 1)));
        assert_eq!(docker0(""), None);
        assert_eq!(
            docker0("4: docker0    inet 8.8.8.8/16 scope global docker0\n"),
            None
        );
    }
}
