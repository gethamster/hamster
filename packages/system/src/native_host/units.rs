use super::*;
use std::collections::{BTreeMap, BTreeSet};
pub(super) fn names(catalog: &Value) -> Result<Vec<String>> {
    let names = catalog["order"]
        .as_array()
        .context("native catalog order missing")?
        .iter()
        .map(|v| {
            v.as_str()
                .map(str::to_owned)
                .context("invalid catalog service")
        })
        .collect::<Result<Vec<_>>>()?;
    ensure!(
        !names.is_empty()
            && names.iter().all(|s| !s.is_empty()
                && s.len() <= 64
                && s.bytes()
                    .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b"_-".contains(&b))),
        "invalid catalog service name"
    );
    ensure!(
        names.iter().collect::<BTreeSet<_>>().len() == names.len(),
        "duplicate catalog service"
    );
    Ok(names)
}
pub(super) fn render(config: &Config, catalog: &Value) -> Result<BTreeMap<String, String>> {
    config.validate()?;
    let names = names(catalog)?;
    let mut result = BTreeMap::new();
    let state = config.state_dir.display();
    let service_config = config.service_config();
    let cfg = service_config.display();
    for (index, name) in names.iter().enumerate() {
        let after = if index == 0 {
            "After=network-online.target\nWants=network-online.target\n".into()
        } else {
            format!("After=system-native-{}.service\n", names[index - 1])
        };
        result.insert(format!("system-native-{name}.service"),format!("[Unit]\nDescription=System native {name}\n{after}PartOf=system-native.target\nRequiresMountsFor={state}\nConditionPathExists=!{state}/updates/quiesced.json\nStartLimitIntervalSec=300\nStartLimitBurst=5\n\n[Service]\nType=exec\nUser=system\nGroup=system\nUMask=0077\nExecStartPre=/usr/local/bin/system host initialize {name} --config {cfg}\nExecStart=/usr/local/bin/system host exec {name} --config {cfg}\nExecStartPost=/usr/local/bin/system host wait-ready {name} --config {cfg}\nRestart=on-failure\nRestartSec=5s\nTimeoutStartSec=120s\nTimeoutStopSec=45s\nKillSignal=SIGTERM\nKillMode=control-group\nSendSIGKILL=yes\nSlice=system-native.slice\nMemoryAccounting=true\nTasksAccounting=true\nTasksMax=256\nLimitNOFILE=65536\nLimitCORE=0\nNoNewPrivileges=true\nProtectSystem=strict\nProtectHome=true\nPrivateTmp=true\nReadWritePaths={state}\nReadOnlyPaths=/opt/system/prepared {state}/updates {state}/host-catalog.json {state}/host-service.json\nStandardOutput=journal\nStandardError=journal\nLogRateLimitIntervalSec=30s\nLogRateLimitBurst=200\n\n[Install]\nWantedBy=system-native.target\n"));
    }
    result.insert("system-native.slice".into(), "[Unit]\nDescription=System tenant service resource boundary\n\n[Slice]\nMemoryAccounting=true\nMemoryHigh=85%\nMemoryMax=95%\nMemorySwapMax=2G\nTasksMax=4096\n".into());
    let wants = names
        .iter()
        .map(|n| format!("system-native-{n}.service"))
        .collect::<Vec<_>>()
        .join(" ");
    result.insert("system-native.target".into(),format!("[Unit]\nDescription=Complete native System catalog\nWants={wants}\nAfter=network-online.target\n\n[Install]\nWantedBy=multi-user.target\n"));
    result.insert("system-native-update.service".into(),"[Unit]\nDescription=Reconcile signed System desired versions\nAfter=network-online.target\nWants=network-online.target\n\n[Service]\nType=oneshot\nExecStart=/usr/local/bin/system update --poll --host-config /etc/system/host.json\nUMask=0077\nTimeoutStartSec=600\nLimitCORE=0\nStandardOutput=journal\nStandardError=journal\nLogRateLimitIntervalSec=30s\nLogRateLimitBurst=100\n".into());
    result.insert("system-native-update.timer".into(),"[Unit]\nDescription=Check System desired versions\n\n[Timer]\nOnBootSec=45s\nOnUnitActiveSec=60s\nRandomizedDelaySec=15s\nAccuracySec=1s\nPersistent=true\n\n[Install]\nWantedBy=timers.target\n".into());
    result.insert("system-native-os-maintenance.service".into(),"[Unit]\nDescription=System OS security maintenance\nAfter=network-online.target\n\n[Service]\nType=oneshot\nExecStart=/usr/local/bin/system host os-maintenance --config /etc/system/host.json\nUMask=0077\nTimeoutStartSec=3h\nLimitCORE=0\n".into());
    result.insert("system-native-os-maintenance.timer".into(),"[Unit]\nDescription=Daily UTC security maintenance\n\n[Timer]\nOnCalendar=*-*-* 03:00:00 UTC\nRandomizedDelaySec=300s\nPersistent=false\n\n[Install]\nWantedBy=timers.target\n".into());
    Ok(result)
}
