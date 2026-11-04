//! v1 scanners: small lexical readers of common declarations. Each one is replaceable
//! by a parser later without changing the `Inventory` it fills.
use crate::{Anchor, InventoryBuilder, Scanner, Tree, text};
use regex::Regex;
use std::sync::LazyLock;

/// Every v1 scanner, in a stable order.
pub fn default_scanners() -> Vec<Box<dyn Scanner>> {
    vec![
        Box::new(Cargo),
        Box::new(Npm),
        Box::new(RustPubItems),
        Box::new(TsExports),
        Box::new(AxumRoutes),
        Box::new(NextRoutes),
        Box::new(OpenApi),
        Box::new(SqlMigrations),
        Box::new(Env),
        Box::new(Clap),
        Box::new(MarkdownHeadings),
    ]
}

fn regex(pattern: &str) -> Regex {
    Regex::new(pattern).expect("static scanner pattern")
}

fn files_with<'a>(files: &'a [String], suffixes: &'a [&str]) -> impl Iterator<Item = &'a String> {
    files
        .iter()
        .filter(move |p| suffixes.iter().any(|s| p.ends_with(s)))
}

fn file_name(path: &str) -> &str {
    path.rsplit('/').next().unwrap_or(path)
}

pub struct Cargo;
impl Scanner for Cargo {
    fn name(&self) -> &'static str {
        "cargo"
    }
    fn scan(&self, tree: &dyn Tree, files: &[String], out: &mut InventoryBuilder) {
        static NAME: LazyLock<Regex> =
            LazyLock::new(|| regex(r#"(?ms)^\[package\][^\[]*?^name\s*=\s*"([^"]+)""#));
        for path in files.iter().filter(|p| file_name(p) == "Cargo.toml") {
            if let Some(name) =
                text(tree, path).and_then(|t| NAME.captures(&t).map(|c| c[1].to_owned()))
            {
                out.anchor(Anchor::Pkg { name });
            }
        }
    }
}

pub struct Npm;
impl Scanner for Npm {
    fn name(&self) -> &'static str {
        "npm"
    }
    fn scan(&self, tree: &dyn Tree, files: &[String], out: &mut InventoryBuilder) {
        for path in files.iter().filter(|p| file_name(p) == "package.json") {
            let Some(json) =
                text(tree, path).and_then(|t| serde_json::from_str::<serde_json::Value>(&t).ok())
            else {
                continue;
            };
            if let Some(name) = json["name"].as_str().filter(|n| !n.is_empty()) {
                out.anchor(Anchor::Pkg {
                    name: name.to_owned(),
                });
            }
        }
    }
}

pub struct RustPubItems;
impl Scanner for RustPubItems {
    fn name(&self) -> &'static str {
        "rust_pub_items"
    }
    fn scan(&self, tree: &dyn Tree, files: &[String], out: &mut InventoryBuilder) {
        static ITEM: LazyLock<Regex> = LazyLock::new(|| {
            regex(
                r"(?m)^\s*pub(?:\([^)]*\))?\s+(?:async\s+)?(?:struct|enum|trait|type|fn|const|mod)\s+([A-Za-z_][A-Za-z0-9_]*)",
            )
        });
        for path in files_with(files, &[".rs"]) {
            let Some(source) = text(tree, path) else {
                continue;
            };
            out.anchor(Anchor::Code {
                path: path.clone(),
                symbol: None,
            });
            for item in ITEM.captures_iter(&source) {
                out.anchor(Anchor::Code {
                    path: path.clone(),
                    symbol: Some(item[1].to_owned()),
                });
            }
        }
    }
}

pub struct TsExports;
impl Scanner for TsExports {
    fn name(&self) -> &'static str {
        "ts_exports"
    }
    fn scan(&self, tree: &dyn Tree, files: &[String], out: &mut InventoryBuilder) {
        static EXPORT: LazyLock<Regex> = LazyLock::new(|| {
            regex(
                r"(?m)^\s*export\s+(?:default\s+)?(?:declare\s+)?(?:abstract\s+)?(?:async\s+)?(?:class|function\*?|const|let|interface|type|enum)\s+([A-Za-z_$][A-Za-z0-9_$]*)",
            )
        });
        for path in files_with(files, &[".ts", ".tsx", ".js", ".jsx", ".mjs"]) {
            let Some(source) = text(tree, path) else {
                continue;
            };
            out.anchor(Anchor::Code {
                path: path.clone(),
                symbol: None,
            });
            for item in EXPORT.captures_iter(&source) {
                out.anchor(Anchor::Code {
                    path: path.clone(),
                    symbol: Some(item[1].to_owned()),
                });
            }
        }
    }
}

pub struct AxumRoutes;
impl Scanner for AxumRoutes {
    fn name(&self) -> &'static str {
        "axum_routes"
    }
    fn scan(&self, tree: &dyn Tree, files: &[String], out: &mut InventoryBuilder) {
        static ROUTE: LazyLock<Regex> = LazyLock::new(|| regex(r#"\.route\(\s*"(/[^"]*)"\s*,"#));
        static METHOD: LazyLock<Regex> =
            LazyLock::new(|| regex(r"\b(get|post|put|patch|delete|head|options|any)\s*\("));
        for path in files_with(files, &[".rs"]) {
            let Some(source) = text(tree, path) else {
                continue;
            };
            let starts: Vec<(usize, String)> = ROUTE
                .captures_iter(&source)
                .map(|c| (c.get(0).map_or(0, |m| m.end()), c[1].to_owned()))
                .collect();
            for (i, (start, route)) in starts.iter().enumerate() {
                let end = starts
                    .get(i + 1)
                    .map_or(source.len(), |next| next.0)
                    .min(start + 400);
                let mut end = end.min(source.len());
                while !source.is_char_boundary(end) {
                    end -= 1;
                }
                for method in METHOD.captures_iter(&source[*start..end]) {
                    out.anchor(Anchor::Route {
                        method: method[1].to_ascii_uppercase(),
                        path: route.clone(),
                    });
                }
            }
        }
    }
}

pub struct NextRoutes;
impl Scanner for NextRoutes {
    fn name(&self) -> &'static str {
        "next_routes"
    }
    fn scan(&self, tree: &dyn Tree, files: &[String], out: &mut InventoryBuilder) {
        static HANDLER: LazyLock<Regex> = LazyLock::new(|| {
            regex(
                r"(?m)^\s*export\s+(?:async\s+)?(?:function|const)\s+(GET|POST|PUT|PATCH|DELETE|HEAD|OPTIONS)\b",
            )
        });
        let route = |segments: &[&str]| {
            let kept: Vec<&str> = segments
                .iter()
                .copied()
                .filter(|s| !(s.starts_with('(') && s.ends_with(')')))
                .collect();
            format!("/{}", kept.join("/"))
        };
        for path in files {
            let parts: Vec<&str> = path.split('/').collect();
            let Some(app) = parts.iter().position(|p| *p == "app" || *p == "pages") else {
                continue;
            };
            let (dirs, file) = (&parts[app + 1..parts.len() - 1], parts[parts.len() - 1]);
            let stem = file.rsplit_once('.').map_or(file, |(s, _)| s);
            let ext_ok = [".tsx", ".ts", ".jsx", ".js"]
                .iter()
                .any(|e| file.ends_with(e));
            if !ext_ok {
                continue;
            }
            if parts[app] == "app" && stem == "page" {
                out.anchor(Anchor::Route {
                    method: "GET".into(),
                    path: route(dirs),
                });
            } else if parts[app] == "app" && stem == "route" {
                if let Some(source) = text(tree, path) {
                    for handler in HANDLER.captures_iter(&source) {
                        out.anchor(Anchor::Route {
                            method: handler[1].to_owned(),
                            path: route(dirs),
                        });
                    }
                }
            } else if parts[app] == "pages" && !stem.starts_with('_') {
                let mut segments: Vec<&str> = dirs.to_vec();
                if stem != "index" {
                    segments.push(stem);
                }
                out.anchor(Anchor::Route {
                    method: "GET".into(),
                    path: route(&segments),
                });
            }
        }
    }
}

pub struct OpenApi;
impl Scanner for OpenApi {
    fn name(&self) -> &'static str {
        "openapi"
    }
    fn scan(&self, tree: &dyn Tree, files: &[String], out: &mut InventoryBuilder) {
        static PATH: LazyLock<Regex> = LazyLock::new(|| regex(r#"^  ["']?(/[^"':]*)["']?:\s*$"#));
        static METHOD: LazyLock<Regex> =
            LazyLock::new(|| regex(r"^    (get|post|put|patch|delete|head|options):\s*$"));
        for path in files.iter().filter(|p| {
            let name = file_name(p);
            name.starts_with("openapi") && (name.ends_with(".yaml") || name.ends_with(".yml"))
        }) {
            let Some(source) = text(tree, path) else {
                continue;
            };
            let mut current: Option<String> = None;
            let mut in_paths = false;
            for line in source.lines() {
                if !line.starts_with(' ') {
                    in_paths = line.trim_end() == "paths:";
                    current = None;
                    continue;
                }
                if !in_paths {
                    continue;
                }
                if let Some(c) = PATH.captures(line) {
                    current = Some(c[1].to_owned());
                } else if let (Some(route), Some(m)) = (&current, METHOD.captures(line)) {
                    out.anchor(Anchor::Route {
                        method: m[1].to_ascii_uppercase(),
                        path: route.clone(),
                    });
                }
            }
        }
    }
}

pub struct SqlMigrations;
impl Scanner for SqlMigrations {
    fn name(&self) -> &'static str {
        "sql_migrations"
    }
    fn scan(&self, tree: &dyn Tree, files: &[String], out: &mut InventoryBuilder) {
        static CREATE: LazyLock<Regex> = LazyLock::new(|| {
            regex(
                r#"(?is)create\s+table\s+(?:if\s+not\s+exists\s+)?(?:[a-z_]+\.)?"?([a-z_][a-z0-9_]*)"?\s*\("#,
            )
        });
        static ADD: LazyLock<Regex> = LazyLock::new(|| {
            regex(
                r#"(?i)alter\s+table\s+(?:if\s+exists\s+)?(?:[a-z_]+\.)?"?([a-z_][a-z0-9_]*)"?\s+add\s+column\s+(?:if\s+not\s+exists\s+)?"?([a-z_][a-z0-9_]*)"?"#,
            )
        });
        static COLUMN: LazyLock<Regex> =
            LazyLock::new(|| regex(r#"^\s*"?([a-z_][a-z0-9_]*)"?\s+[a-z]"#));
        const NOT_COLUMNS: &[&str] = &[
            "primary",
            "unique",
            "constraint",
            "foreign",
            "check",
            "exclude",
            "like",
            "key",
            "index",
        ];
        for path in files_with(files, &[".sql"]) {
            let Some(source) = text(tree, path) else {
                continue;
            };
            let lower = source.to_lowercase();
            for create in CREATE.captures_iter(&lower) {
                let table = create[1].to_owned();
                out.anchor(Anchor::Table {
                    table: table.clone(),
                    column: None,
                });
                let body_start = create.get(0).map_or(0, |m| m.end());
                let mut depth = 1usize;
                let mut end = body_start;
                for (i, c) in lower[body_start..].char_indices() {
                    match c {
                        '(' => depth += 1,
                        ')' => {
                            depth -= 1;
                            if depth == 0 {
                                end = body_start + i;
                                break;
                            }
                        }
                        _ => {}
                    }
                }
                for line in lower[body_start..end].split(',') {
                    if let Some(c) = COLUMN.captures(line.trim_start_matches(['\n', ' ']))
                        && !NOT_COLUMNS.contains(&&c[1])
                    {
                        out.anchor(Anchor::Table {
                            table: table.clone(),
                            column: Some(c[1].to_owned()),
                        });
                    }
                }
            }
            for add in ADD.captures_iter(&lower) {
                out.anchor(Anchor::Table {
                    table: add[1].to_owned(),
                    column: Some(add[2].to_owned()),
                });
            }
        }
    }
}

pub struct Env;
impl Scanner for Env {
    fn name(&self) -> &'static str {
        "env"
    }
    fn scan(&self, tree: &dyn Tree, files: &[String], out: &mut InventoryBuilder) {
        static READ: LazyLock<Regex> = LazyLock::new(|| {
            regex(
                r#"(?:env::var(?:_os)?\(\s*"|process\.env\.|process\.env\[\s*["']|os\.environ(?:\.get)?\(?\[?\s*["']|getenv\(\s*["'])([A-Z][A-Z0-9_]{1,63})"#,
            )
        });
        for path in files_with(files, &[".rs", ".ts", ".tsx", ".js", ".mjs", ".py", ".go"]) {
            let Some(source) = text(tree, path) else {
                continue;
            };
            for read in READ.captures_iter(&source) {
                out.anchor(Anchor::Env {
                    name: read[1].to_owned(),
                });
            }
        }
    }
}

pub struct Clap;
impl Scanner for Clap {
    fn name(&self) -> &'static str {
        "clap"
    }
    fn scan(&self, tree: &dyn Tree, files: &[String], out: &mut InventoryBuilder) {
        static COMMAND: LazyLock<Regex> = LazyLock::new(|| {
            regex(r#"(?:#\[command\([^)]*\bname\s*=\s*"|Command::new\(\s*")([a-z][a-z0-9_-]*)""#)
        });
        for path in files_with(files, &[".rs"]) {
            let Some(source) = text(tree, path) else {
                continue;
            };
            for command in COMMAND.captures_iter(&source) {
                out.anchor(Anchor::Cli {
                    name: command[1].to_owned(),
                });
            }
        }
    }
}

pub struct MarkdownHeadings;
impl Scanner for MarkdownHeadings {
    fn name(&self) -> &'static str {
        "markdown_headings"
    }
    fn scan(&self, tree: &dyn Tree, files: &[String], out: &mut InventoryBuilder) {
        const PER_FILE: usize = 40;
        for path in files_with(files, &[".md", ".mdx"]) {
            let Some(source) = text(tree, path) else {
                continue;
            };
            out.anchor(Anchor::Doc {
                path: path.clone(),
                heading: None,
            });
            let mut fenced = false;
            let headings = source
                .lines()
                .filter(|line| {
                    if line.trim_start().starts_with("```") {
                        fenced = !fenced;
                    }
                    !fenced
                })
                .filter_map(|line| {
                    let hashes = line.chars().take_while(|c| *c == '#').count();
                    (1..=3)
                        .contains(&hashes)
                        .then(|| line[hashes..].trim())
                        .filter(|h| !h.is_empty())
                })
                .take(PER_FILE)
                .map(str::to_owned)
                .collect::<Vec<_>>();
            for heading in headings {
                out.anchor(Anchor::Doc {
                    path: path.clone(),
                    heading: Some(heading),
                });
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use crate::*;

    fn tree(files: &[(&str, &str)]) -> MemoryTree {
        MemoryTree {
            files: files
                .iter()
                .map(|(p, c)| ((*p).to_owned(), c.as_bytes().to_vec()))
                .collect(),
        }
    }

    fn inventory(files: &[(&str, &str)]) -> Inventory {
        scan("acme/app", "abc123", &tree(files), &default_scanners())
    }

    fn has(inventory: &Inventory, anchor: &str) -> bool {
        inventory
            .anchors
            .contains(&anchor.parse::<Anchor>().unwrap())
    }

    #[test]
    fn reads_packages_types_tables_routes_settings_and_docs() {
        let inv = inventory(&[
            (
                "Cargo.toml",
                "[package]\nname = \"briefs-api\"\nversion = \"0.1.0\"\n",
            ),
            (
                "web/package.json",
                r#"{"name":"briefs-web","version":"1.0.0"}"#,
            ),
            (
                "src/brief.rs",
                "pub struct Brief { id: u64 }\npub(crate) async fn split_into_tasks() {}\nfn private() {}\n",
            ),
            (
                "src/routes.rs",
                "Router::new()\n  .route(\"/api/briefs\", get(list).post(create))\n  .route(\"/api/briefs/:id/tasks\", get(tasks));\nlet url = std::env::var(\"DATABASE_URL\");\n",
            ),
            (
                "web/src/task.ts",
                "export interface Task { id: string }\nexport default function TaskList() {}\nconst x = process.env.API_ORIGIN;\n",
            ),
            (
                "web/app/briefs/[id]/page.tsx",
                "export default function Page() {}",
            ),
            (
                "web/app/api/tasks/route.ts",
                "export async function POST() {}\n",
            ),
            (
                "db/migrations/0001.sql",
                "CREATE TABLE briefs (\n  id uuid PRIMARY KEY,\n  title text NOT NULL,\n  status text,\n  CONSTRAINT x CHECK (status <> '')\n);\nCREATE TABLE IF NOT EXISTS public.tasks (id uuid, brief_id uuid REFERENCES briefs(id));\nALTER TABLE tasks ADD COLUMN done boolean;\n",
            ),
            (
                "api/openapi.yaml",
                "openapi: 3.0.0\npaths:\n  /v1/briefs:\n    get:\n      summary: List\n    post:\n      summary: Create\ncomponents: {}\n",
            ),
            (
                "src/cli.rs",
                "#[command(name = \"seed-briefs\")]\nstruct Seed;\n",
            ),
            (
                "docs/briefs.md",
                "# Briefs\n\n## Writing a brief\n```\n# not a heading\n```\n",
            ),
            ("node_modules/x/index.js", "export const Ignored = 1;"),
        ]);
        for anchor in [
            "pkg:briefs-api",
            "pkg:briefs-web",
            "code:src/brief.rs#Brief",
            "code:src/brief.rs#split_into_tasks",
            "route:GET /api/briefs",
            "route:POST /api/briefs",
            "route:GET /api/briefs/:id/tasks",
            "env:DATABASE_URL",
            "env:API_ORIGIN",
            "code:web/src/task.ts#Task",
            "code:web/src/task.ts#TaskList",
            "route:GET /briefs/[id]",
            "route:POST /api/tasks",
            "table:briefs",
            "table:briefs.title",
            "table:tasks.brief_id",
            "table:tasks.done",
            "route:GET /v1/briefs",
            "route:POST /v1/briefs",
            "cli:seed-briefs",
            "doc:docs/briefs.md#Writing a brief",
        ] {
            assert!(has(&inv, anchor), "missing {anchor}");
        }
        assert!(!has(&inv, "code:src/brief.rs#private"));
        assert!(!has(&inv, "table:briefs.constraint"));
        assert!(!has(&inv, "doc:docs/briefs.md#not a heading"));
        assert!(!inv.paths.iter().any(|p| p.contains("node_modules")));
        assert!(inv.names("Brief") && inv.names("briefs") && inv.names("Task list"));
        assert!(!inv.names("Pitch"));
        assert_eq!(
            inv.resolve(&"code:src/brief.rs".parse().unwrap()),
            Resolution::Resolved
        );
        assert_eq!(
            inv.resolve(&"table:pitches".parse().unwrap()),
            Resolution::Dangling
        );
        let candidates: Vec<String> = inv
            .candidates("brief", 50)
            .iter()
            .map(|a| a.to_string())
            .collect();
        assert!(candidates.contains(&"table:briefs".to_owned()));
        assert!(candidates.contains(&"code:src/brief.rs#Brief".to_owned()));
    }

    #[test]
    fn a_bounded_tree_says_it_is_incomplete() {
        let files: Vec<(String, String)> = (0..=MAX_FILES)
            .map(|i| (format!("f{i}.txt"), String::new()))
            .collect();
        let tree = MemoryTree {
            files: files
                .into_iter()
                .map(|(p, c)| (p, c.into_bytes()))
                .collect(),
        };
        let inv = scan("r", "c", &tree, &default_scanners());
        assert_eq!(inv.incomplete, vec!["files".to_owned()]);
        assert_eq!(inv.paths.len(), MAX_FILES);
    }
}
