//! Whether a repository already has code or settings that export OpenTelemetry. A plain read of
//! the files: it cannot say that the export works, or that it covers the person's application.
use std::collections::BTreeMap;

/// Code that builds or starts an OTLP exporter, in the official libraries.
const STARTS: [&str; 15] = [
    "registerOTel(",
    "new NodeSDK(",
    "OTLPTraceExporter(",
    "OTLPLogExporter(",
    "OTLPSpanExporter(",
    "otlptracehttp.New",
    "otlptracegrpc.New",
    "otlploghttp.New",
    "otlploggrpc.New",
    "OtlpHttpSpanExporter",
    "OtlpGrpcSpanExporter",
    "AddOtlpExporter(",
    "opentelemetry-instrument",
    "opentelemetry-javaagent",
    "auto-instrumentations-node/register",
];
/// Rust's builders have common names, so they count only beside the crate's name.
const RUST_STARTS: [&str; 2] = ["SpanExporter::builder()", "LogExporter::builder()"];
/// The standard settings. An app that names one reads it, whatever library it uses.
const SETTINGS: [&str; 2] = [
    "OTEL_EXPORTER_OTLP_ENDPOINT",
    "OTEL_EXPORTER_OTLP_TRACES_ENDPOINT",
];

const SOURCE: [&str; 18] = [
    "rs", "go", "py", "ts", "tsx", "mts", "js", "jsx", "mjs", "cjs", "rb", "java", "kt", "cs",
    "php", "ex", "exs", "scala",
];
/// Folders whose files do not run as the app.
const NOT_THE_APP: [&str; 13] = [
    "test",
    "tests",
    "__tests__",
    "spec",
    "e2e",
    "fixtures",
    "examples",
    "docs",
    "evals",
    "vendor",
    "node_modules",
    ".agents",
    ".claude",
];

/// Whether a file starts an exporter or names a standard setting.
// ponytail: a word list. A test module inside a source file counts, and a home-made exporter
// does not; the thread's brief checks the code first, so a miss costs a thread, not an exporter.
pub(crate) fn exists(files: &BTreeMap<String, Vec<u8>>) -> bool {
    files
        .iter()
        .filter(|(path, _)| runs(path))
        .any(|(_, body)| {
            let text = String::from_utf8_lossy(body);
            let rust = text.contains("opentelemetry_otlp");
            text.lines().filter(|line| !comment(line)).any(|line| {
                STARTS
                    .iter()
                    .chain(&SETTINGS)
                    .any(|word| line.contains(word))
                    || (rust && RUST_STARTS.iter().any(|word| line.contains(word)))
            })
        })
}

/// Source, and the files that hold a start command. Tests, examples and documents do not count.
fn runs(path: &str) -> bool {
    let (folders, name) = path.rsplit_once('/').unwrap_or(("", path));
    if folders.split('/').any(|part| NOT_THE_APP.contains(&part)) {
        return false;
    }
    if matches!(name, "package.json" | "Procfile") || name.starts_with("Dockerfile") {
        return true;
    }
    let Some((stem, extension)) = name.rsplit_once('.') else {
        return false;
    };
    SOURCE.contains(&extension)
        && !stem.starts_with("test_")
        && !stem.ends_with("_test")
        && !stem.ends_with(".test")
        && !stem.ends_with(".spec")
        && !matches!(stem, "test" | "tests")
}

fn comment(line: &str) -> bool {
    let line = line.trim_start();
    ["//", "#", "/*", "*", "--"]
        .iter()
        .any(|mark| line.starts_with(mark))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn found(path: &str, body: &str) -> bool {
        exists(&BTreeMap::from([(path.into(), body.into())]))
    }

    #[test]
    fn export_code_and_the_standard_setting_are_found() {
        for (path, body) in [
            ("instrumentation.ts", "registerOTel('shop');"),
            ("src/otel.js", "  traceExporter: new OTLPTraceExporter(),"),
            ("app/otel.py", "exporter = OTLPSpanExporter()"),
            ("cmd/main.go", "exp, err := otlptracehttp.New(ctx)"),
            (
                "src/otel.rs",
                "use opentelemetry_otlp::SpanExporter;\nlet e = SpanExporter::builder().with_http();",
            ),
            ("src/config.rs", "env::var(\"OTEL_EXPORTER_OTLP_ENDPOINT\")"),
            (
                "Dockerfile",
                "CMD [\"opentelemetry-instrument\", \"python\"]",
            ),
        ] {
            assert!(found(path, body), "{path}: {body}");
        }
    }

    #[test]
    fn dependencies_documents_tests_and_comments_are_not_export_code() {
        for (path, body) in [
            (
                "package.json",
                "\"@opentelemetry/exporter-trace-otlp-http\": \"^0.5\"",
            ),
            (
                "package.json",
                "\"@opentelemetry/auto-instrumentations-node\": \"^0.5\"",
            ),
            ("bun.lock", "OTEL_EXPORTER_OTLP_ENDPOINT"),
            ("README.md", "Set OTEL_EXPORTER_OTLP_ENDPOINT"),
            ("docs/setup.ts", "OTEL_EXPORTER_OTLP_ENDPOINT"),
            ("tests/otel.ts", "new NodeSDK({})"),
            ("src/otel.test.ts", "new NodeSDK({})"),
            ("pkg/otel_test.go", "otlptracehttp.New(ctx)"),
            ("src/app.ts", "  // new NodeSDK({}) comes later"),
            ("src/log.rs", "SpanExporter::builder()"),
        ] {
            assert!(!found(path, body), "{path}: {body}");
        }
    }
}
