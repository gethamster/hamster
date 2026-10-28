//! Conservative startup budgets for the complete 1–2 GiB native tenant catalog.
use super::*;
pub(super) fn configure(catalog: &mut Catalog) -> Result<()> {
    if let Some(postgres) = catalog.profile.services.get_mut("postgres") {
        for setting in [
            "shared_buffers=16MB",
            "work_mem=1MB",
            "maintenance_work_mem=16MB",
            "max_connections=20",
            "max_wal_size=128MB",
            "min_wal_size=32MB",
            "max_parallel_workers=0",
            "max_parallel_workers_per_gather=0",
        ] {
            if !postgres
                .arguments
                .windows(2)
                .any(|args| args == ["-c", setting])
            {
                postgres.arguments.extend(["-c".into(), setting.into()]);
            }
        }
    }
    if let Some(mongo) = catalog.profile.services.get_mut("mongodb") {
        if let Some(index) = mongo
            .arguments
            .iter()
            .position(|v| v == "--wiredTigerCacheSizeGB")
        {
            let value = mongo
                .arguments
                .get_mut(index + 1)
                .context("MongoDB cache option missing value")?;
            *value = "0.25".into();
        } else {
            mongo
                .arguments
                .extend(["--wiredTigerCacheSizeGB".into(), "0.25".into()]);
        }
    }
    for name in ["clickstack", "clickstack-api"] {
        if let Some(service) = catalog.profile.services.get_mut(name) {
            let options = service
                .environment
                .entry("NODE_OPTIONS".into())
                .or_default();
            *options = node_heap_options(options);
        }
    }
    if let Some(rustfs) = catalog.profile.services.get_mut("rustfs") {
        for (key, value) in [
            ("RUSTFS_RUNTIME_WORKER_THREADS", "2"),
            ("RUSTFS_RUNTIME_MAX_BLOCKING_THREADS", "8"),
            ("RUSTFS_RUNTIME_FSYNC_BLOCKING_THREADS", "2"),
            ("RUSTFS_OBJECT_DATA_CACHE_MAX_BYTES", "16777216"),
        ] {
            rustfs.environment.insert(key.into(), value.into());
        }
    }
    let logger = regex::Regex::new(r"(?s)<logger>.*?</logger>")?;
    for file in catalog
        .files
        .iter_mut()
        .filter(|f| f.path == "config/clickhouse.xml")
    {
        if file.content.contains("<!-- system-native-tiny -->") {
            continue;
        }
        file.content=logger.replace(&file.content,"<logger><level>warning</level><console>true</console><log remove=\"true\"/><errorlog remove=\"true\"/></logger>").into_owned();
        file.content=file.content.replace("<profiles><default/>","<profiles><default><max_memory_usage>134217728</max_memory_usage><max_threads>2</max_threads></default>");
        ensure!(
            file.content.contains("</clickhouse>"),
            "ClickHouse native configuration root missing"
        );
        let settings = "<!-- system-native-tiny --><max_server_memory_usage>268435456</max_server_memory_usage><mark_cache_size>8388608</mark_cache_size><uncompressed_cache_size>8388608</uncompressed_cache_size><max_thread_pool_size>256</max_thread_pool_size><background_pool_size>2</background_pool_size><background_schedule_pool_size>2</background_schedule_pool_size><background_buffer_flush_schedule_pool_size>1</background_buffer_flush_schedule_pool_size><background_message_broker_schedule_pool_size>1</background_message_broker_schedule_pool_size><background_distributed_schedule_pool_size>1</background_distributed_schedule_pool_size><merge_tree><number_of_free_entries_in_pool_to_lower_max_size_of_merge>0</number_of_free_entries_in_pool_to_lower_max_size_of_merge><number_of_free_entries_in_pool_to_execute_mutation>0</number_of_free_entries_in_pool_to_execute_mutation><number_of_free_entries_in_pool_to_execute_optimize_entire_partition>0</number_of_free_entries_in_pool_to_execute_optimize_entire_partition></merge_tree>";
        file.content = file
            .content
            .replace("</clickhouse>", &format!("{settings}</clickhouse>"));
        file.overwrite = true;
    }
    Ok(())
}

fn node_heap_options(options: &str) -> String {
    const PREVIOUS: &str = " --max-old-space-size=64 --max-semi-space-size=4";
    const CURRENT: &str = " --max-old-space-size=128 --max-semi-space-size=4";
    if options.ends_with(CURRENT) {
        return options.to_owned();
    }
    // Only replace the suffix owned by this installer; preserve all unrelated bytes.
    let retained = options.strip_suffix(PREVIOUS).unwrap_or(options);
    format!("{retained}{CURRENT}")
}

#[cfg(test)]
mod tests {
    use super::*;
    fn fixture() -> Result<Catalog> {
        let artifact = json!({"archive":"a.tar.gz","sha256":"1".repeat(64),"bytes":1,"platform":{"os":"linux","architecture":"x86_64"},"sourceCommit":"2".repeat(40)});
        let service = json!({"artifact":"a","role":"service","executable":"a","arguments":[],"ports":{},"stateDirectories":[],"environment":{},"inheritEnvironment":[]});
        let mut services = serde_json::Map::new();
        for name in [
            "postgres",
            "mongodb",
            "clickstack",
            "clickstack-api",
            "rustfs",
        ] {
            services.insert(name.into(), service.clone());
        }
        let catalog: Catalog = serde_json::from_value(
            json!({"schemaVersion":1,"profile":{"schemaVersion":1,"name":"tiny","artifacts":{"a":artifact},"services":services},"order":["postgres","mongodb","clickstack","clickstack-api","rustfs"],"files":[{"path":"config/clickhouse.xml","content":"<clickhouse><logger><log>file.log</log></logger><profiles><default/></profiles></clickhouse>"}]}),
        )?;
        Ok(catalog)
    }
    #[test]
    fn keeps_every_service_and_bounds_database_caches() -> Result<()> {
        let mut catalog = fixture()?;
        let count = catalog.profile.services.len();
        configure(&mut catalog)?;
        configure(&mut catalog)?;
        assert_eq!(catalog.profile.services.len(), count);
        assert!(
            catalog.profile.services["postgres"]
                .arguments
                .contains(&"shared_buffers=16MB".into())
        );
        assert_eq!(
            catalog.profile.services["mongodb"].arguments,
            vec!["--wiredTigerCacheSizeGB", "0.25"]
        );
        assert!(
            catalog.profile.services["clickstack-api"].environment["NODE_OPTIONS"]
                .contains("--max-old-space-size=128")
        );
        assert_eq!(
            catalog.profile.services["rustfs"].environment["RUSTFS_OBJECT_DATA_CACHE_MAX_BYTES"],
            "16777216"
        );
        let xml = &catalog.files[0].content;
        assert!(xml.contains("<mark_cache_size>8388608</mark_cache_size>"));
        assert!(xml.contains("<max_server_memory_usage>268435456</max_server_memory_usage>"));
        assert!(!xml.contains("file.log"));
        Ok(())
    }
    #[test]
    fn clickhouse_global_pool_keeps_headroom_above_pinned_background_workers() -> Result<()> {
        let mut catalog = fixture()?;
        configure(&mut catalog)?;
        let xml = &catalog.files[0].content;
        let pool = |name: &str, upstream_default: usize| -> Result<usize> {
            let expression = regex::Regex::new(&format!(r"<{name}>([0-9]+)</{name}>"))?;
            expression
                .captures(xml)
                .map_or(Ok(upstream_default), |captures| Ok(captures[1].parse()?))
        };
        // ClickHouse 20fcd0f7: schedule pools start min(cap, initial) workers
        // plus one delayed executor; local workers occupy global slots until shutdown.
        let initial = pool("background_schedule_pool_initial_size", 16)?;
        let mut resident_workers = 0;
        for (name, default) in [
            ("background_schedule_pool_size", 512),
            ("background_buffer_flush_schedule_pool_size", 16),
            ("background_message_broker_schedule_pool_size", 16),
            ("background_distributed_schedule_pool_size", 16),
            ("background_streaming_schedule_pool_size", 16),
        ] {
            resident_workers += pool(name, default)?.min(initial) + 1;
        }
        for (name, default) in [
            ("background_pool_size", 16),
            ("background_move_pool_size", 8),
            ("background_fetches_pool_size", 16),
            ("background_common_pool_size", 8),
        ] {
            resident_workers += pool(name, default)?;
        }
        let global = pool("max_thread_pool_size", 10_000)?;
        assert!(
            global >= 2 * resident_workers && global <= 256,
            "global pool {global} must leave startup/query headroom beyond {resident_workers} resident workers while remaining bounded"
        );
        Ok(())
    }

    #[test]
    fn node_heap_upgrade_migrates_owned_suffix_preserving_unrelated_bytes() -> Result<()> {
        let old = " --max-old-space-size=64 --max-semi-space-size=4";
        let current = " --max-old-space-size=128 --max-semi-space-size=4";
        let quoted =
            r#"  --require "/opt/with  --max-old-space-size=64 spaces/a.js"  --trace-warnings "#;
        for (original, prefix) in [
            (String::new(), ""),
            (old.into(), ""),
            (format!("--enable-source-maps{old}"), "--enable-source-maps"),
            (format!("{quoted}{old}"), quoted),
            (quoted.into(), quoted),
            (current.into(), ""),
            (format!("{quoted}{current}"), quoted),
        ] {
            let mut catalog = fixture()?;
            for name in ["clickstack", "clickstack-api"] {
                catalog
                    .profile
                    .services
                    .get_mut(name)
                    .unwrap()
                    .environment
                    .insert("NODE_OPTIONS".into(), original.clone());
            }
            let before = catalog.profile.services.len();
            configure(&mut catalog)?;
            let configured = catalog.profile.services.clone();
            configure(&mut catalog)?;
            assert_eq!(catalog.profile.services.len(), before);
            for name in ["clickstack", "clickstack-api"] {
                let expected = format!("{prefix}{current}");
                assert_eq!(
                    catalog.profile.services[name].environment["NODE_OPTIONS"], expected,
                    "{name}, original {original:?}"
                );
                assert_eq!(
                    catalog.profile.services[name].environment["NODE_OPTIONS"],
                    configured[name].environment["NODE_OPTIONS"],
                    "managed suffix must be idempotent"
                );
            }
        }
        Ok(())
    }
}
