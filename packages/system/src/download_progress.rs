//! Download status goes to stderr so command results on stdout remain usable.
use std::{
    io::{self, IsTerminal, Write},
    time::{Duration, Instant},
};

pub(crate) struct DownloadProgress<W, S = io::Stderr> {
    output: W,
    status: S,
    label: String,
    total: Option<u64>,
    downloaded: u64,
    last_report: Instant,
    terminal: bool,
}

impl<W: Write> DownloadProgress<W> {
    pub(crate) fn new(output: W, label: &str, total: Option<u64>) -> Self {
        let status = io::stderr();
        let terminal = status.is_terminal();
        Self::with_status(output, status, label, total, terminal)
    }
}

impl<W: Write, S: Write> DownloadProgress<W, S> {
    fn with_status(output: W, status: S, label: &str, total: Option<u64>, terminal: bool) -> Self {
        let mut progress = Self {
            output,
            status,
            // Show only the asset name, never signed URLs or local private paths.
            label: label
                .split(['?', '#'])
                .next()
                .unwrap_or("asset")
                .rsplit('/')
                .next()
                .unwrap_or("asset")
                .chars()
                .filter(|c| !c.is_control())
                .collect(),
            total: total.filter(|total| *total > 0),
            downloaded: 0,
            last_report: Instant::now(),
            terminal,
        };
        progress.report(false);
        progress
    }

    fn report(&mut self, complete: bool) {
        let prefix = if complete {
            "Downloaded"
        } else {
            "Downloading"
        };
        let amount = match self.total {
            Some(total) => format!(
                "{} / {} bytes ({:.0}%)",
                self.downloaded,
                total,
                (self.downloaded as f64 / total as f64 * 100.0).min(100.0)
            ),
            None => format!("{} bytes", self.downloaded),
        };
        if self.terminal {
            let _ = write!(self.status, "\r\x1b[2K{prefix} {}: {amount}", self.label);
            if complete {
                let _ = writeln!(self.status);
            }
        } else {
            let _ = writeln!(self.status, "{prefix} {}: {amount}", self.label);
        }
        let _ = self.status.flush();
        self.last_report = Instant::now();
    }

    pub(crate) fn finish(mut self) -> io::Result<()> {
        self.output.flush()?;
        self.report(true);
        Ok(())
    }
}

impl<W: Write, S: Write> Write for DownloadProgress<W, S> {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        let written = self.output.write(bytes)?;
        self.downloaded += written as u64;
        if self.last_report.elapsed() >= Duration::from_secs(1) {
            self.report(false);
        }
        Ok(written)
    }

    fn flush(&mut self) -> io::Result<()> {
        self.output.flush()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn progress_keeps_payload_separate_and_reports_known_and_unknown_sizes() {
        for total in [None, Some(7)] {
            let mut output = Vec::new();
            let mut status = Vec::new();
            let mut progress = DownloadProgress::with_status(
                &mut output,
                &mut status,
                "https://private/asset.tar.gz?token=private",
                total,
                false,
            );
            progress.write_all(b"payload").unwrap();
            progress.finish().unwrap();
            assert_eq!(output, b"payload");
            let status = String::from_utf8(status).unwrap();
            assert!(status.starts_with("Downloading asset.tar.gz: 0"));
            assert!(status.contains("Downloaded asset.tar.gz: 7"));
            assert_eq!(status.contains("(100%)"), total.is_some());
            assert!(!status.contains("private"));
            assert!(!status.contains('\r'));
        }
    }
    #[test]
    fn partial_writes_count_only_delivered_bytes_and_report_during_download() {
        struct Partial;
        impl Write for Partial {
            fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
                Ok(bytes.len().min(2))
            }
            fn flush(&mut self) -> io::Result<()> {
                Ok(())
            }
        }
        let mut status = Vec::new();
        let mut progress =
            DownloadProgress::with_status(Partial, &mut status, "asset", Some(7), false);
        progress.last_report = Instant::now() - Duration::from_secs(2);
        assert_eq!(progress.write(b"payload").unwrap(), 2);
        progress.finish().unwrap();
        let status = String::from_utf8(status).unwrap();
        assert!(status.contains("Downloading asset: 2 / 7 bytes (29%)"));
        assert!(status.contains("Downloaded asset: 2 / 7 bytes (29%)"));
    }
}
