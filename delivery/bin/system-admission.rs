//! Private registry admission API.
fn main() {
    let arguments: Vec<_> = std::env::args().skip(1).collect();
    if arguments == ["--version"] {
        println!("system-admission {}", env!("CARGO_PKG_VERSION"));
        return;
    }
    if arguments == ["--help"] {
        println!("Usage: system-admission serve --config PATH");
        return;
    }
    if arguments.len() != 3 || arguments[0] != "serve" || arguments[1] != "--config" {
        eprintln!("Usage: system-admission serve --config PATH");
        std::process::exit(2);
    }
    if system_setup::registry_admission::serve(std::path::Path::new(&arguments[2])).is_err() {
        eprintln!("Registry admission service failed; inspect private installation configuration");
        std::process::exit(1);
    }
}
