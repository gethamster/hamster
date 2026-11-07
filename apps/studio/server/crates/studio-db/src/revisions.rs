//! Recognized source-only revisions of previously applied migration files.
//!
//! Receipt checksums stay in the database. Only an exact recorded previous/current
//! source pair may reuse a prior receipt, and a shipped migration is revised only
//! for a change no new migration can make (its SQL would fail on fresh installs, or
//! produce schema or data that no new migration can correct) or for a terminology
//! change. Each revision needs one row per released receipt, so avoid comment-only
//! rewording otherwise: each edit adds a row and rewrites the current checksum on
//! every row for that file. `scripts/migrations.py guard` checks each edited file's
//! base→head pair; keeping a row for every older released receipt, and the reason
//! for the revision, is on the author (apps/studio/AGENTS.md, Database).

use sqlx::migrate::Migration;

const REVISIONS: &str = include_str!("../migration_revisions.csv");

fn hexadecimal(bytes: &[u8]) -> String {
    bytes.iter().map(|byte| format!("{byte:02x}")).collect()
}

pub(super) fn accepts(history: &str, migration: &Migration, receipt: &[u8]) -> bool {
    if migration.checksum.as_ref() == receipt {
        return true;
    }
    let current = hexadecimal(&migration.checksum);
    let previous = hexadecimal(receipt);
    REVISIONS.lines().skip(1).any(|row| {
        let columns: Vec<_> = row.split(',').collect();
        if columns.len() != 3 {
            return false;
        }
        let Some((directory, name)) = columns[0].split_once('/') else {
            return false;
        };
        let version = name.split('_').next().and_then(|value| value.parse().ok());
        directory == history
            && version == Some(migration.version)
            && columns[1] == previous
            && columns[2] == current
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use sqlx::migrate::MigrationType;
    use std::collections::BTreeSet;

    pub(super) fn decode(value: &str) -> Vec<u8> {
        value
            .as_bytes()
            .as_chunks::<2>()
            .0
            .iter()
            .map(|pair| u8::from_str_radix(std::str::from_utf8(pair).unwrap(), 16).unwrap())
            .collect()
    }

    #[test]
    fn previous_receipts_require_exact_history_version_and_current_source() {
        let mut seen = BTreeSet::new();
        for row in REVISIONS.lines().skip(1) {
            let columns: Vec<_> = row.split(',').collect();
            assert_eq!(columns.len(), 3);
            assert_eq!(columns[1].len(), 96);
            assert_eq!(columns[2].len(), 96);
            // A file revised twice after two releases has a row per released receipt.
            assert!(seen.insert((columns[0], columns[1])));
            let (history, file) = columns[0].split_once('/').unwrap();
            let version = file.split('_').next().unwrap().parse().unwrap();
            let source = std::fs::read_to_string(
                std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join(columns[0]),
            )
            .unwrap();
            let mut migration = Migration::new(
                version,
                "fixture".into(),
                MigrationType::Simple,
                source.into(),
                false,
            );
            assert_eq!(hexadecimal(&migration.checksum), columns[2]);
            let receipt = decode(columns[1]);
            assert!(accepts(history, &migration, &receipt));
            assert!(!accepts("unrecognized", &migration, &receipt));
            migration.version += 1;
            assert!(!accepts(history, &migration, &receipt));
            migration.version -= 1;
            migration.checksum = vec![0; 48].into();
            assert!(!accepts(history, &migration, &receipt));
        }
    }
}
