//! `[test]` settings in `ripfuzz.toml` configure a campaign, and CLI flags
//! override them.

use std::fs;
use std::path::PathBuf;

use ripfuzz::cli::test::Command;
use ripfuzz::tester::StopOnPanic;

const HARNESS: &str = "fixtures/tester/stop-on-revert/HarnessWithAssert.sol:HarnessWithAssert";

fn config_file(stop_on_panic: &str) -> (tempfile::TempDir, PathBuf) {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("ripfuzz.toml");
    let content = format!(
        "[solc]\nversion = \"0.8.36\"\n\n[test]\n\
         threads = 1\nmax_fuzz_runs = 64\nmax_shrink_runs = 64\n\
         max_calls = 4\nmax_failures = 8\nstop_on_panic = \"{stop_on_panic}\"\n"
    );
    fs::write(&path, content).unwrap();
    (dir, path)
}

fn command(config: &std::path::Path, stop_on_panic: Option<StopOnPanic>) -> Command {
    let corpus_dir = std::env::temp_dir().join(format!(
        "ripfuzz-test-config-{}-{}",
        std::process::id(),
        fastrand::u64(..)
    ));
    Command {
        harness: HARNESS.parse().unwrap(),
        config: config.to_path_buf(),
        root: PathBuf::from("."),
        threads: None,
        max_fuzz_runs: None,
        max_shrink_runs: None,
        max_calls: None,
        timeout: None,
        max_failures: None,
        stop_on_revert: None,
        stop_on_panic,
        corpus_dir: Some(corpus_dir),
        quiet: true,
        log_level: tracing::Level::INFO,
    }
}

/// The `[test]` section supplies the campaign options when CLI flags are absent.
#[test]
fn test_section_configures_the_campaign() {
    let (_dir, config) = config_file("0x01");
    let broken = command(&config, None)
        .run()
        .expect("campaign must complete");

    assert_eq!(broken.len(), 1);
    assert_eq!(broken[0].id(), "PANIC:0x01");
}

/// A CLI flag takes precedence over the matching `[test]` setting.
#[test]
fn cli_flag_overrides_test_section() {
    let (_dir, config) = config_file("0x01");
    let filter: StopOnPanic = "0x11".parse().unwrap();
    let broken = command(&config, Some(filter))
        .run()
        .expect("campaign must complete");

    assert!(broken.is_empty(), "no finding expected for another code");
}
