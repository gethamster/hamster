fn main() {
    // SQLx tracks existing files; track the directory so new migrations are embedded too.
    println!("cargo:rerun-if-changed=migrations");
    println!("cargo:rerun-if-changed=legacy_migrations");
}
