fn main() {
    // SQLx tracks existing files; track the directory and emit the migration list hash so
    // content-addressed rustc caches (Forge/sccache) also recompile when new migrations arrive.
    println!("cargo:rerun-if-changed=migrations");
    println!("cargo:rerun-if-changed=legacy_migrations");
    let mut names: Vec<String> = std::fs::read_dir("migrations")
        .into_iter()
        .flatten()
        .flatten()
        .filter_map(|e| e.file_name().into_string().ok())
        .collect();
    names.sort();
    println!(
        "cargo:rustc-env=STUDIO_DB_MIGRATION_COUNT={}",
        names.len()
    );
    if let Some(last) = names.last() {
        println!("cargo:rustc-env=STUDIO_DB_MIGRATION_HEAD={last}");
    }
}
