use std::path::Path;

#[test]
fn helper_build_context_contains_compiled_catalog_inputs() {
    let recipe = include_str!("../../../delivery/containers/delivery-tools/Dockerfile");
    let copies: Vec<_> = recipe
        .lines()
        .filter_map(|line| line.strip_prefix("COPY "))
        .filter(|line| !line.starts_with("--from="))
        .map(|line| line.split_whitespace().collect::<Vec<_>>())
        .collect();
    for input in [
        "distribution/catalogs/component-catalog.v1.json",
        "distribution/catalogs/legacy-bindings.v1.json",
    ] {
        assert!(
            Path::new(env!("SYSTEM_REPOSITORY_ROOT"))
                .join(input)
                .is_file()
        );
        assert!(
            copies.iter().any(|copy| {
                let destination = copy.last().unwrap().trim_start_matches("./");
                copy[..copy.len() - 1].iter().any(|source| {
                    let source = source.trim_start_matches("./");
                    input == source && destination == source
                        || input.starts_with(&format!("{source}/")) && destination == source
                })
            }),
            "compiled input {input} is absent or relocated in the helper build context"
        );
    }
}
