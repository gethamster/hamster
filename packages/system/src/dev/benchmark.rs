//! Compare a disposable buffered small-file workload on two filesystems.
use anyhow::{Context, Result, ensure};
use serde::Serialize;
use serde_json::{Value, json};
use std::{
    fs,
    path::{Component, Path, PathBuf},
    time::Instant,
};

const FILE_COUNT: usize = 2_000;
const FILE_BYTES: usize = 4_096;
const PAYLOAD_BYTE: u8 = 42;
const ROUNDS: usize = 5;

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct Measurement {
    milliseconds: f64,
    files_read: usize,
    bytes_read: usize,
    metadata_checks: usize,
    files_removed: usize,
}

/// Measure buffered local I/O; this does not measure durable write throughput.
pub fn run(baseline: &Path, volume: &Path) -> Result<Value> {
    validate_directory(baseline)?;
    validate_directory(volume)?;
    ensure!(
        baseline != volume,
        "benchmark requires two different directories"
    );
    super::volume::require_mount(volume)?;
    let measurements = (0..ROUNDS)
        .map(|round| {
            super::volume::require_mount(volume)?;
            if round % 2 == 0 {
                Ok((measure(baseline, FILE_COUNT)?, measure(volume, FILE_COUNT)?))
            } else {
                let volume_measurement = measure(volume, FILE_COUNT)?;
                Ok((measure(baseline, FILE_COUNT)?, volume_measurement))
            }
        })
        .collect::<Result<Vec<_>>>()?;
    let baseline_samples: Vec<_> = measurements.iter().map(|pair| &pair.0).collect();
    let volume_samples: Vec<_> = measurements.iter().map(|pair| &pair.1).collect();
    let baseline_median = measurement_median(&baseline_samples)?;
    let volume_median = measurement_median(&volume_samples)?;
    ensure!(volume_median > 0.0, "benchmark timer did not advance");
    Ok(json!({
        "schemaVersion": 1,
        "workload": {
            "operations": ["create", "write", "read", "stat", "delete"],
            "filesPerRound": FILE_COUNT, "bytesPerFile": FILE_BYTES,
            "rounds": ROUNDS, "buffered": true, "fsync": false,
            "executionOrder": "alternating; baseline first on even-numbered rounds",
            "interpretation": "Warm buffered small-file workload only; not a durable-write or application-build guarantee."
        },
        "baseline": {"path": baseline, "samples": baseline_samples, "medianMs": baseline_median},
        "volume": {"path": volume, "samples": volume_samples, "medianMs": volume_median},
        "baselineOverVolumeRatio": baseline_median / volume_median
    }))
}

fn validate_directory(path: &Path) -> Result<()> {
    ensure!(
        path.is_absolute()
            && !path
                .components()
                .any(|component| matches!(component, Component::ParentDir)),
        "benchmark directories must be absolute and contain no parent traversal"
    );
    ensure!(
        path.is_dir() && path.canonicalize()? == path,
        "benchmark directories must exist and contain no symlink components"
    );
    Ok(())
}

fn measurement_median(measurements: &[&Measurement]) -> Result<f64> {
    median(
        &measurements
            .iter()
            .map(|measurement| measurement.milliseconds)
            .collect::<Vec<_>>(),
    )
}

fn median(samples: &[f64]) -> Result<f64> {
    ensure!(
        !samples.is_empty()
            && samples
                .iter()
                .all(|sample| sample.is_finite() && *sample >= 0.0),
        "benchmark requires finite nonnegative samples"
    );
    let mut sorted = samples.to_vec();
    sorted.sort_by(f64::total_cmp);
    let middle = sorted.len() / 2;
    Ok(if sorted.len().is_multiple_of(2) {
        (sorted[middle - 1] + sorted[middle]) / 2.0
    } else {
        sorted[middle]
    })
}

fn measure(root: &Path, count: usize) -> Result<Measurement> {
    let temporary = tempfile::Builder::new()
        .prefix(".system-io-benchmark-")
        .tempdir_in(root)
        .context("cannot create benchmark directory")?;
    let started = Instant::now();
    let paths = write_files(temporary.path(), count)?;
    verify_files(&paths)?;
    for path in &paths {
        fs::remove_file(path).context("cannot delete benchmark file")?;
    }
    let milliseconds = started.elapsed().as_secs_f64() * 1_000.0;
    temporary
        .close()
        .context("cannot clean benchmark directory")?;
    Ok(Measurement {
        milliseconds,
        files_read: count,
        bytes_read: count * FILE_BYTES,
        metadata_checks: count,
        files_removed: count,
    })
}

fn write_files(root: &Path, count: usize) -> Result<Vec<PathBuf>> {
    let payload = [PAYLOAD_BYTE; FILE_BYTES];
    (0..count)
        .map(|index| {
            let path = root.join(format!("file-{index:05}"));
            fs::write(&path, payload).context("cannot write benchmark file")?;
            Ok(path)
        })
        .collect()
}

fn verify_files(paths: &[PathBuf]) -> Result<()> {
    for path in paths {
        let contents = fs::read(path).context("cannot read benchmark file")?;
        ensure!(
            contents == [PAYLOAD_BYTE; FILE_BYTES],
            "benchmark file contents changed"
        );
        let metadata = fs::metadata(path).context("cannot stat benchmark file")?;
        ensure!(
            metadata.is_file() && metadata.len() == FILE_BYTES as u64,
            "benchmark file metadata changed"
        );
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{fs, os::unix::fs::symlink};

    #[test]
    fn median_uses_middle_value_without_changing_samples() {
        let samples = [8.0, 1.0, 3.0, 6.0, 2.0];
        assert_eq!(median(&samples).unwrap(), 3.0);
        assert_eq!(samples, [8.0, 1.0, 3.0, 6.0, 2.0]);
        assert_eq!(median(&[8.0, 1.0, 3.0, 6.0]).unwrap(), 4.5);
        assert!(median(&[]).is_err());
        assert!(median(&[f64::NAN]).is_err());
        assert!(median(&[-1.0]).is_err());
    }

    #[test]
    fn workload_reads_checks_and_removes_every_file() {
        let temporary = tempfile::tempdir().unwrap();
        let root = temporary.path().canonicalize().unwrap();
        let measurement = measure(&root, 5).unwrap();
        assert_eq!(measurement.files_read, 5);
        assert_eq!(measurement.bytes_read, 5 * FILE_BYTES);
        assert_eq!(measurement.metadata_checks, 5);
        assert_eq!(measurement.files_removed, 5);
        assert!(measurement.milliseconds > 0.0);
        assert_eq!(fs::read_dir(root).unwrap().count(), 0);
    }

    #[test]
    fn verification_detects_changed_contents_and_missing_files() {
        let temporary = tempfile::tempdir().unwrap();
        let paths = write_files(temporary.path(), 2).unwrap();
        fs::write(&paths[0], vec![1_u8; FILE_BYTES]).unwrap();
        assert!(verify_files(&paths).is_err());
        fs::write(&paths[0], vec![PAYLOAD_BYTE; FILE_BYTES]).unwrap();
        fs::remove_file(&paths[1]).unwrap();
        assert!(verify_files(&paths).is_err());
    }

    #[test]
    fn directory_validation_rejects_aliases_and_non_directories() {
        let temporary = tempfile::tempdir().unwrap();
        let root = temporary.path().canonicalize().unwrap();
        let directory = root.join("directory");
        fs::create_dir(&directory).unwrap();
        validate_directory(&directory).unwrap();
        symlink(&directory, root.join("link")).unwrap();
        assert!(validate_directory(&root.join("link")).is_err());
        assert!(validate_directory(&root.join("missing")).is_err());
        assert!(validate_directory(Path::new("relative")).is_err());
        assert!(validate_directory(&directory.join("..")).is_err());
        fs::write(root.join("file"), b"data").unwrap();
        assert!(validate_directory(&root.join("file")).is_err());
    }
}
