//! `clean` CLI command implementation.

use std::fs;
use std::io::ErrorKind;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result};
use clap::Parser;
use tracing::info;

use crate::cli::display_path;
use crate::logger::Logger;

/// Remove generated artifacts from the `.ripfuzz` directory.
#[derive(Debug, Parser)]
pub struct Command {
    /// Project root directory.
    #[arg(long, default_value = ".", value_name = "PATH")]
    pub root: PathBuf,

    /// Suppress terminal log output.
    #[arg(short = 'q', long)]
    pub quiet: bool,

    /// Log verbosity level.
    #[arg(long, default_value = "info", value_name = "LEVEL")]
    pub log_level: tracing::Level,
}

impl Command {
    /// Run the `clean` command.
    pub fn run(&self) -> Result<()> {
        // 1. Initialize logging without a log file so cleaning does not create
        //    new `.ripfuzz` state.
        Logger::new()
            .with_root(&self.root)
            .with_quiet(self.quiet)
            .with_level(self.log_level)
            .disable_log_file()
            .init()?;

        // 2. Remove generated artifacts while keeping the solc binary cache
        //    and fetched dependencies.
        Cleaner::new(&self.root).run()
    }
}

/// Removes generated files from a project's `.ripfuzz` directory.
#[derive(Debug)]
struct Cleaner {
    root: PathBuf,
}

impl Cleaner {
    /// Names of the `.ripfuzz` entries that cleaning preserves.
    const PRESERVED: [&str; 2] = ["bin", "dependencies"];

    fn new(root: impl AsRef<Path>) -> Self {
        Self {
            root: root.as_ref().to_path_buf(),
        }
    }

    fn run(&self) -> Result<()> {
        // 1. Locate `.ripfuzz` and stop when there is nothing to clean.
        let dir = self.root.join(".ripfuzz");
        let entries = match fs::read_dir(&dir) {
            Ok(entries) => entries,
            Err(err) if err.kind() == ErrorKind::NotFound => {
                info!("nothing to clean in {}", display_path(&self.root, &dir));
                return Ok(());
            }
            Err(err) => {
                return Err(err).with_context(|| format!("failed to read {}", dir.display()));
            }
        };

        // 2. Remove every entry except the solc binary cache and fetched
        //    dependencies.
        for entry in entries {
            let entry = entry.with_context(|| format!("failed to read {}", dir.display()))?;
            let name = entry.file_name();
            if Self::PRESERVED
                .iter()
                .any(|preserved| name.to_str() == Some(*preserved))
            {
                continue;
            }

            let path = entry.path();
            let file_type = entry
                .file_type()
                .with_context(|| format!("failed to inspect {}", path.display()))?;
            if file_type.is_dir() {
                fs::remove_dir_all(&path)
                    .with_context(|| format!("failed to remove {}", path.display()))?;
            } else {
                fs::remove_file(&path)
                    .with_context(|| format!("failed to remove {}", path.display()))?;
            }
        }

        // 3. Report the cleaned directory.
        info!("cleaned {}", display_path(&self.root, &dir));
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use std::fs;
    #[cfg(unix)]
    use std::os::unix::fs::symlink;

    use super::*;

    /// Writes an artifact at `path` under `root` and returns its full path.
    fn write(root: impl AsRef<Path>, path: impl AsRef<Path>) -> PathBuf {
        let path = root.as_ref().join(path);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(&path, "artifact").unwrap();
        path
    }

    #[test]
    fn cleaner_removes_generated_entries_and_preserves_caches() {
        // 1. Populate `.ripfuzz` with caches, dependencies, and generated
        //    artifacts.
        let dir = tempfile::tempdir().unwrap();
        let solc = write(dir.path(), ".ripfuzz/bin/solc-0.8.36");
        let dependency = write(dir.path(), ".ripfuzz/dependencies/lib/src/std.sol");
        let solc_out = write(dir.path(), ".ripfuzz/solc/Harness.sol/Harness.json");
        let cache = write(dir.path(), ".ripfuzz/cache/rpc.json");
        let corpus = write(dir.path(), ".ripfuzz/corpus/Harness.sol/Harness/entry.json");
        let coverage = write(dir.path(), ".ripfuzz/coverage/lcov.info");
        let logs = write(dir.path(), ".ripfuzz/logs/run.log");
        let stats = write(dir.path(), ".ripfuzz/stats/run.json");
        let traces = write(dir.path(), ".ripfuzz/traces/run.log");
        let stray = write(dir.path(), ".ripfuzz/stray.txt");

        // 2. Clean the project root.
        Cleaner::new(dir.path()).run().unwrap();

        // 3. Assert cached inputs survive and generated artifacts are gone.
        assert!(solc.is_file());
        assert!(dependency.is_file());
        for path in [
            solc_out, cache, corpus, coverage, logs, stats, traces, stray,
        ] {
            assert!(!path.exists(), "{} should be removed", path.display());
        }
        assert!(dir.path().join(".ripfuzz").is_dir());
    }

    #[test]
    fn cleaner_is_a_no_op_without_a_ripfuzz_directory() {
        let dir = tempfile::tempdir().unwrap();

        Cleaner::new(dir.path()).run().unwrap();

        assert!(!dir.path().join(".ripfuzz").exists());
    }

    #[cfg(unix)]
    #[test]
    fn cleaner_removes_symlinks_without_following_them() {
        // 1. Point a `.ripfuzz` symlink at a directory outside the project.
        let dir = tempfile::tempdir().unwrap();
        let target = dir.path().join("outside");
        fs::create_dir_all(&target).unwrap();
        let kept = target.join("keep.txt");
        fs::write(&kept, "keep").unwrap();
        fs::create_dir_all(dir.path().join(".ripfuzz")).unwrap();
        let link = dir.path().join(".ripfuzz/link");
        symlink(&target, &link).unwrap();

        // 2. Clean the project root.
        Cleaner::new(dir.path()).run().unwrap();

        // 3. Assert the link is gone and its target is untouched.
        assert!(!link.exists());
        assert!(kept.is_file());
    }

    #[test]
    fn command_does_not_create_ripfuzz_state_when_there_is_nothing_to_clean() {
        let dir = tempfile::tempdir().unwrap();

        Command {
            root: dir.path().to_path_buf(),
            quiet: true,
            log_level: tracing::Level::INFO,
        }
        .run()
        .unwrap();

        assert!(!dir.path().join(".ripfuzz").exists());
    }

    #[test]
    fn command_cleans_the_configured_root() {
        // 1. Create a project under a non-current root.
        let dir = tempfile::tempdir().unwrap();
        let solc = write(dir.path(), ".ripfuzz/bin/solc-0.8.36");
        let artifact = write(dir.path(), ".ripfuzz/solc/Harness.sol/Harness.json");

        // 2. Run clean with the root flag.
        Command {
            root: dir.path().to_path_buf(),
            quiet: true,
            log_level: tracing::Level::INFO,
        }
        .run()
        .unwrap();

        // 3. Assert the root was cleaned and no log directory remains.
        assert!(solc.is_file());
        assert!(!artifact.exists());
        assert!(!dir.path().join(".ripfuzz/logs").exists());
    }
}
