use super::*;
const RESERVE: u64 = 512 * 1024 * 1024;
fn expected() -> Platform {
    Platform {
        os: super::super::host_os().into(),
        architecture: std::env::consts::ARCH.into(),
    }
}
fn tar(files: &[(&str, &[u8])]) -> Vec<u8> {
    let mut b = tar::Builder::new(Vec::new());
    for (name, data) in files {
        let mut h = tar::Header::new_gnu();
        h.set_size(data.len() as u64);
        h.set_mode(0o600);
        h.set_cksum();
        b.append_data(&mut h, *name, *data).expect("tar");
    }
    b.into_inner().expect("tar")
}
fn gzip(path: &Path, bytes: &[u8]) {
    let output = File::create(path).expect("gzip file");
    let mut child = Command::new("gzip")
        .arg("-c")
        .stdin(Stdio::piped())
        .stdout(output)
        .spawn()
        .expect("gzip");
    let mut input = child.stdin.take().expect("stdin");
    input.write_all(bytes).expect("gzip input");
    drop(input);
    assert!(child.wait().expect("gzip exit").success());
}
fn fixture(
    bytes: &[u8],
    limits: Limits,
    free: u64,
) -> (tempfile::TempDir, Result<BTreeMap<String, String>>) {
    let t = tempfile::tempdir().expect("temp");
    let root = t.path().canonicalize().expect("canonical");
    let archive = root.join("input.gz");
    let out = root.join("output");
    paths::private_directory(&out).expect("output");
    gzip(&archive, bytes);
    let result = bounded_stream(&archive, &expected(), Some(&out), limits, &|_| Ok(free));
    (t, result)
}
fn empty_output(t: &tempfile::TempDir) {
    assert_eq!(
        fs::read_dir(t.path().join("output"))
            .expect("output")
            .count(),
        0
    );
}
#[test]
fn oversized_header_fails_before_extraction() {
    let mut h = tar::Header::new_gnu();
    h.set_path("large").expect("path");
    h.set_size(1025);
    h.set_mode(0o600);
    h.set_cksum();
    let (t, result) = fixture(
        h.as_bytes(),
        Limits {
            file_bytes: 1024,
            ..Limits::DEFAULT
        },
        u64::MAX,
    );
    assert!(result.is_err());
    empty_output(&t);
}
#[test]
fn aggregate_declared_sizes_and_entry_count_fail_before_extraction() {
    let bytes = tar(&[("a", &[1u8; 600]), ("b", &[2u8; 600])]);
    for limits in [
        Limits {
            file_bytes: 1000,
            ..Limits::DEFAULT
        },
        Limits {
            entries: 1,
            ..Limits::DEFAULT
        },
    ] {
        let (t, result) = fixture(&bytes, limits, u64::MAX);
        assert!(result.is_err());
        empty_output(&t);
    }
}
#[test]
fn actual_decompressed_bytes_and_trailing_zero_padding_are_bounded() {
    let bytes = tar(&[("data", &[7u8; 1000])]);
    let (t, result) = fixture(
        &bytes,
        Limits {
            stream_bytes: 1100,
            ..Limits::DEFAULT
        },
        u64::MAX,
    );
    assert!(result.is_err());
    empty_output(&t);
    let mut padded = tar(&[("data", b"small")]);
    padded.extend(vec![0; 32768]);
    let (t, result) = fixture(
        &padded,
        Limits {
            padding_bytes: 1024,
            ..Limits::DEFAULT
        },
        u64::MAX,
    );
    assert!(result.is_err());
    empty_output(&t);
}
#[test]
fn disk_reserve_is_checked_before_any_extracted_file_is_created() {
    let bytes = tar(&[("data", b"small")]);
    let (t, result) = fixture(&bytes, Limits::DEFAULT, RESERVE + 4);
    assert!(result.is_err());
    empty_output(&t);
}
#[test]
fn metadata_allocations_are_bounded_and_legacy_long_paths_still_work() {
    let name = format!("package/{}file", "directory/".repeat(15));
    let bytes = tar(&[(&name, b"content")]);
    let (t, result) = fixture(
        &bytes,
        Limits {
            entry_metadata_bytes: 32,
            ..Limits::DEFAULT
        },
        u64::MAX,
    );
    assert!(result.is_err());
    empty_output(&t);
    let (t, result) = fixture(&bytes, Limits::DEFAULT, u64::MAX);
    let result = result.expect("legacy GNU long name");
    assert!(result.contains_key(&name));
    assert_eq!(
        fs::read(t.path().join("output").join(name)).expect("file"),
        b"content"
    );
}

#[test]
fn pax_size_overrides_metadata_aggregates_and_corrupt_streams_fail_before_write() {
    let mut builder = tar::Builder::new(Vec::new());
    builder
        .append_pax_extensions([("size", b"2048".as_slice())])
        .expect("pax");
    let mut h = tar::Header::new_gnu();
    h.set_size(5);
    h.set_mode(0o600);
    h.set_cksum();
    builder
        .append_data(&mut h, "data", b"small".as_slice())
        .expect("file");
    let bytes = builder.into_inner().expect("tar");
    let (t, result) = fixture(&bytes, Limits::DEFAULT, u64::MAX);
    assert!(result.is_err());
    empty_output(&t);
    let mut builder = tar::Builder::new(Vec::new());
    for _ in 0..2 {
        builder
            .append_pax_extensions([("comment", [b'x'; 32].as_slice())])
            .expect("pax");
    }
    let mut h = tar::Header::new_gnu();
    h.set_size(1);
    h.set_mode(0o600);
    h.set_cksum();
    builder
        .append_data(&mut h, "data", b"x".as_slice())
        .expect("file");
    let bytes = builder.into_inner().expect("tar");
    let (t, result) = fixture(
        &bytes,
        Limits {
            metadata_bytes: 60,
            ..Limits::DEFAULT
        },
        u64::MAX,
    );
    assert!(result.is_err());
    empty_output(&t);
    let mut bytes = tar(&[("data", b"small")]);
    bytes.extend_from_slice(b"not padding");
    let (t, result) = fixture(&bytes, Limits::DEFAULT, u64::MAX);
    assert!(result.is_err());
    empty_output(&t);
}
#[test]
fn space_is_rechecked_before_each_file_write() {
    use std::cell::Cell;
    let t = tempfile::tempdir().expect("temp");
    let root = t.path().canonicalize().expect("canonical");
    let archive = root.join("input.gz");
    let out = root.join("output");
    paths::private_directory(&out).expect("out");
    gzip(&archive, &tar(&[("data", b"small")]));
    let calls = Cell::new(0);
    let result = bounded_stream(&archive, &expected(), Some(&out), Limits::DEFAULT, &|_| {
        let count = calls.get();
        calls.set(count + 1);
        Ok(if count < 2 { u64::MAX } else { RESERVE })
    });
    assert!(result.is_err());
    assert_eq!(
        fs::metadata(out.join("data"))
            .expect("created empty file")
            .len(),
        0
    );
    assert!(calls.get() >= 3);
}
#[test]
fn valid_bounded_pax_path_remains_supported() {
    let path = "package/long-path/file";
    let mut builder = tar::Builder::new(Vec::new());
    builder
        .append_pax_extensions([("path", path.as_bytes())])
        .expect("pax");
    let mut h = tar::Header::new_gnu();
    h.set_size(7);
    h.set_mode(0o600);
    h.set_cksum();
    builder
        .append_data(&mut h, "fallback", b"content".as_slice())
        .expect("file");
    let (t, result) = fixture(
        &builder.into_inner().expect("tar"),
        Limits::DEFAULT,
        u64::MAX,
    );
    assert!(result.expect("pax").contains_key(path));
    assert_eq!(
        fs::read(t.path().join("output").join(path)).expect("file"),
        b"content"
    );
}

#[test]
fn pax_metadata_does_not_consume_filesystem_entry_budget() {
    let mut builder = tar::Builder::new(Vec::new());
    builder
        .append_pax_extensions([("mtime", b"1793142000.5".as_slice())])
        .expect("pax header");
    let mut header = tar::Header::new_gnu();
    header.set_size(7);
    header.set_mode(0o600);
    header.set_cksum();
    builder
        .append_data(&mut header, "data", b"content".as_slice())
        .expect("file");
    let (temporary, result) = fixture(
        &builder.into_inner().expect("tar"),
        Limits {
            entries: 1,
            ..Limits::DEFAULT
        },
        u64::MAX,
    );
    assert!(
        result
            .expect("one file with PAX metadata is one filesystem entry")
            .contains_key("data")
    );
    assert_eq!(
        fs::read(temporary.path().join("output/data")).expect("data"),
        b"content"
    );
}

#[test]
fn raw_headers_and_metadata_entries_stay_independently_bounded() {
    let mut builder = tar::Builder::new(Vec::new());
    builder
        .append_pax_extensions([("mtime", b"1793142000.5".as_slice())])
        .expect("pax header");
    let mut header = tar::Header::new_gnu();
    header.set_size(7);
    header.set_mode(0o600);
    header.set_cksum();
    builder
        .append_data(&mut header, "data", b"content".as_slice())
        .expect("file");
    let bytes = builder.into_inner().expect("tar");
    for limits in [
        Limits {
            raw_entries: 1,
            ..Limits::DEFAULT
        },
        Limits {
            extension_entries: 0,
            ..Limits::DEFAULT
        },
    ] {
        let (temporary, result) = fixture(&bytes, limits, u64::MAX);
        assert!(result.is_err());
        empty_output(&temporary);
    }
}

#[test]
fn darwin_metadata_allowance_does_not_change_linux_or_filesystem_limits() {
    let linux = Limits::for_platform(&Platform {
        os: "linux".into(),
        architecture: "x86_64".into(),
    });
    let darwin = Limits::for_platform(&Platform {
        os: "darwin".into(),
        architecture: "arm64".into(),
    });
    assert_eq!(linux.raw_entries, 100_000);
    assert_eq!(darwin.raw_entries, 200_000);
    assert_eq!(darwin.entries, linux.entries);
    assert_eq!(darwin.extension_entries, linux.extension_entries);
    assert_eq!(darwin.metadata_bytes, linux.metadata_bytes);
    assert_eq!(darwin.entry_metadata_bytes, linux.entry_metadata_bytes);
    assert_eq!(darwin.stream_bytes, linux.stream_bytes);
    assert_eq!(darwin.file_bytes, linux.file_bytes);
}
