# Delivery preparation qualification source

Publish this directory as the root of an authorized fixture repository, with its
lockfiles, tool pins, and `.gitignore` unchanged. Pin each provider fixture to
an exact clean commit in the private release configuration. Link it through normal Source selection. It has
four independent workspaces and no Dagger recipe or Releases enrollment.

Run `python3 qualification.py --phase cold --platform linux/arm64` in the first
fresh Delivery thread before the release-owned preparation controller starts.
The production runner waits for cold receipts from both source-provider fixtures
in every enrolled tenant before starting that scoped controller. After preparation
completes, run the same command with `--phase warm` in a second fresh thread. Use
`linux/amd64` for hosted qualification. The release smoke owns thread creation,
source identity, receipt authority, startup-inclusive timing, and cleanup.

The script checks actual tool/compiler behavior and prints one compact
`DEPENDENCY_PREPARATION_PROOF=` JSON record only after all checks pass. Warm runs
require four successful receipts and use offline Python/npm installation. Python
builds a native extension; npm runs and verifies its installation script in each
thread checkout; Rust checks real sccache hits using its Unix socket;
Go must invoke no compiler after restoration. Timings inside the proof cover each
install/test operation. Disk measurements count allocated regular-file blocks,
without counting hardlinks twice. Receipt `artifact_bytes` describe the staged
files, not a separately measured network transfer. These per-operation metrics
do not include source cloning or thread startup; the public smoke records and
compares those end-to-end timings separately. A failed assertion does not emit a
success record. The runner must record this exact command and the clean source
revision through normal runtime validation, not copy a locally generated proof.
