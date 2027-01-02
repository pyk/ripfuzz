//! The statistics report must list every broken invariant as a first-class
//! finding, including function-level reports emitted inside a handler call.

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};

use ripfuzz::cli::test::Command;

const HARNESS: &str =
    "fixtures/tester/function-invariant-stats/HandlerOnlyHarness.sol:HandlerOnlyHarness";

fn command(corpus_dir: &Path) -> Command {
    Command {
        harness: HARNESS.parse().unwrap(),
        config: PathBuf::from("./ripfuzz.toml"),
        root: PathBuf::from("."),
        threads: Some(1),
        max_fuzz_runs: Some(1000),
        max_shrink_runs: Some(128),
        max_calls: Some(4),
        timeout: None,
        max_failures: Some(8),
        stop_on_revert: None,
        stop_on_panic: None,
        corpus_dir: Some(corpus_dir.to_path_buf()),
        quiet: true,
        log_level: tracing::Level::INFO,
    }
}

/// The stats files currently on disk, so one campaign's report can be
/// identified by its difference.
fn stats_files() -> BTreeSet<PathBuf> {
    let Ok(entries) = std::fs::read_dir(".ripfuzz/stats") else {
        return BTreeSet::new();
    };
    entries
        .map(|entry| entry.unwrap().path())
        .filter(|path| {
            path.extension()
                .is_some_and(|extension| extension == "json")
        })
        .collect()
}

/// A handler-only `BrokenInvariantError` must appear in the top-level
/// `broken_invariants` list with its level, source function, and trace path,
/// and the metadata count must match the list length.
#[test]
fn function_level_invariant_is_reported_in_the_stats_list() {
    let before = stats_files();
    let tmp = tempfile::tempdir().unwrap();

    let broken = command(&tmp.path().join("corpus"))
        .run()
        .expect("campaign must complete");
    assert_eq!(broken.len(), 1, "one broken invariant expected");
    assert_eq!(broken[0].id(), "HAN-001");

    let created: Vec<PathBuf> = stats_files().difference(&before).cloned().collect();
    let reports: Vec<(PathBuf, serde_json::Value)> = created
        .into_iter()
        .filter_map(|path| {
            let content = std::fs::read_to_string(&path).unwrap();
            let report: serde_json::Value = serde_json::from_str(&content).unwrap();
            (report["metadata"]["harness"] == "HandlerOnlyHarness").then_some((path, report))
        })
        .collect();
    assert_eq!(reports.len(), 1, "one stats report expected");

    let (stats_file, report) = &reports[0];
    let entries = report["broken_invariants"]
        .as_array()
        .expect("broken_invariants must be a list");
    let count = report["metadata"]["broken_invariants"]
        .as_u64()
        .expect("broken invariant count must be a number");
    assert_eq!(entries.len() as u64, count, "count and list must agree");
    assert_eq!(
        report["system_invariants"],
        serde_json::json!([]),
        "the harness has no system invariants"
    );
    assert_eq!(
        report.get("invariants"),
        None,
        "the old invariants field must be renamed"
    );
    let coverage = &report["metadata"]["coverage"];
    let edges = coverage["edges"].as_u64().expect("edges must be a number");
    let jump_edges = coverage["jump_edges"]
        .as_u64()
        .expect("jump_edges must be a number");
    assert!(edges > 0, "the campaign must hit bytecode edges");
    assert_eq!(
        coverage["hits"].as_u64(),
        Some(edges + jump_edges),
        "hits must equal edges plus jump_edges"
    );
    let lcov = &report["metadata"]["lcov"];
    let lines_found = lcov["lines_found"]
        .as_u64()
        .expect("lines_found must be a number");
    let lines_hit = lcov["lines_hit"]
        .as_u64()
        .expect("lines_hit must be a number");
    assert!(
        lines_found > 0 && lines_hit > 0,
        "lcov must report hit lines"
    );
    assert!(
        lines_hit <= lines_found,
        "hit lines cannot exceed found lines"
    );

    let run_stem = stats_file.file_stem().unwrap().to_str().unwrap();
    let trace_files: Vec<String> = std::fs::read_dir(".ripfuzz/traces")
        .unwrap()
        .map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned())
        .filter(|name| name.starts_with(run_stem))
        .collect();
    assert_eq!(
        trace_files.len(),
        2,
        "one log and one json trace expected for the campaign"
    );
    let log_name = trace_files
        .iter()
        .find(|name| name.ends_with(".log"))
        .expect("trace log must exist");
    assert!(
        trace_files
            .iter()
            .any(|name| name == &format!("{}.json", log_name.trim_end_matches(".log"))),
        "the json trace must share the log stem"
    );

    assert_eq!(
        entries[0],
        serde_json::json!({
            "id": "HAN-001",
            "description": "total reached 10",
            "level": "function",
            "source": "increment",
            "trace": format!(".ripfuzz/traces/{log_name}"),
        })
    );
}
