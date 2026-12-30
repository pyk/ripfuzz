//! Saving execution traces as timestamped log and JSON files.
//!
//! [`ExecutionTraceWriter`] renders a [`Trace`] through its
//! [`TraceContext`](super::TraceContext) and writes both formats under
//! `{root}/.ripfuzz/traces`, so every command persists traces with the same
//! file naming and error reporting.
//!
//! ```rust,no_run
//! use ripfuzz::evm::{ExecutionTraceWriter, Trace, TraceContext};
//!
//! # let trace: Trace = todo!();
//! let writer = ExecutionTraceWriter::new(std::path::Path::new("."))
//!     .with_trace_context(TraceContext::new());
//! let files = writer.write(&trace).unwrap();
//! println!("execution trace: {} and {}", files.log.display(), files.json.display());
//! ```

use std::fs;
use std::path::{Path, PathBuf, absolute};

use anyhow::{Context, Result};

use crate::cli::RunId;
use crate::evm::{Trace, TraceContext, TraceData};

/// Paths of the two trace files written for one execution.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TraceFiles {
    /// The formatted human-readable `.log` trace.
    pub log: PathBuf,
    /// The structured `.json` trace with the same decoded information.
    pub json: PathBuf,
}

/// Writes execution traces to `{root}/.ripfuzz/traces`.
///
/// Each trace is saved as `{unix-timestamp}-{id}.log` and
/// `{unix-timestamp}-{id}.json`, and both absolute paths are returned so logs
/// and errors can point at them. Commands that mint a run id pass it via
/// `with_run_id` so traces save as `{run}-{id}.log` and `{run}-{id}.json`.
#[derive(Debug, Clone)]
pub struct ExecutionTraceWriter {
    root: PathBuf,
    trace_context: TraceContext,
    run_id: Option<RunId>,
}

impl ExecutionTraceWriter {
    /// Create a writer that saves traces under the project root.
    pub fn new(root: &Path) -> Self {
        Self {
            root: root.to_path_buf(),
            trace_context: TraceContext::new(),
            run_id: None,
        }
    }

    /// Set the trace context used to format and decode saved traces.
    pub fn with_trace_context(mut self, trace_context: TraceContext) -> Self {
        self.trace_context = trace_context;
        self
    }

    /// Name traces after the run so artifacts of one campaign share their
    /// filename stem. Without it each trace gets a timestamped id.
    pub fn with_run_id(mut self, run_id: &RunId) -> Self {
        self.run_id = Some(run_id.clone());
        self
    }

    /// Render and save both trace formats, returning their absolute paths.
    pub fn write(&self, trace: &Trace) -> Result<TraceFiles> {
        // 1. Decode the trace once and render both formats from that data.
        let data = TraceData::new(trace, &self.trace_context);
        let log = data.display().to_string();
        let json =
            serde_json::to_string_pretty(&data).context("failed to serialize execution trace")?;

        // 2. Write both files under the traces directory with a shared stem.
        let trace_dir = self.root.join(".ripfuzz").join("traces");
        fs::create_dir_all(&trace_dir)?;
        let (log_name, json_name) = self.file_names();
        let log_file = trace_dir.join(log_name);
        let json_file = trace_dir.join(json_name);
        fs::write(&log_file, log)
            .with_context(|| format!("failed to write {}", log_file.display()))?;
        fs::write(&json_file, json)
            .with_context(|| format!("failed to write {}", json_file.display()))?;

        // 3. Return the absolute paths so logs and errors can point at them.
        Ok(TraceFiles {
            log: absolute(log_file)?,
            json: absolute(json_file)?,
        })
    }

    /// Trace file names for this writer, without the parent directory.
    fn file_names(&self) -> (String, String) {
        // 1. Share the run stem when the command minted one.
        let stem = match &self.run_id {
            Some(run) => run.to_string(),
            None => jiff::Timestamp::now().as_second().to_string(),
        };
        let id = trace_id();

        // 2. Pair the two formats with the same stem so they stay correlatable.
        (format!("{stem}-{id}.log"), format!("{stem}-{id}.json"))
    }
}

/// Short unique id for a trace file name.
fn trace_id() -> String {
    let uuid: String = uuid::Uuid::new_v4().into();
    uuid.split('-').next().unwrap_or_default().to_owned()
}

#[cfg(test)]
mod tests {
    use std::fs;

    use alloy_primitives::{Address, U256};
    use revm::primitives::Bytes;

    use super::*;
    use crate::evm::trace::{CallFrame, CallFrameKind};

    #[test]
    fn file_names_uses_the_run_stem_when_set() {
        let run = RunId::new();
        let writer = ExecutionTraceWriter::new(Path::new(".")).with_run_id(&run);
        let (log, json) = writer.file_names();
        let log_stem = log.strip_suffix(".log").unwrap();

        assert_eq!(json, format!("{log_stem}.json"));
        assert_eq!(
            log_stem.rsplit_once('-').unwrap().0,
            writer.run_id.unwrap().to_string()
        );
    }

    #[test]
    fn file_names_fall_back_to_a_timestamped_id() {
        let (log, json) = ExecutionTraceWriter::new(Path::new(".")).file_names();
        let log_stem = log.strip_suffix(".log").unwrap();
        let (timestamp, id) = log_stem.split_once('-').unwrap();

        assert_eq!(json, format!("{log_stem}.json"));
        assert!(timestamp.parse::<i64>().is_ok());
        assert_eq!(id.len(), 8);
    }

    #[test]
    fn write_saves_matching_log_and_json_files() {
        let dir = tempfile::tempdir().unwrap();
        let trace = Trace::new(vec![CallFrame {
            depth: 0,
            kind: CallFrameKind::Create,
            address: Some(Address::ZERO),
            code_address: None,
            code_bytes: None,
            caller: Address::ZERO,
            value: U256::ZERO,
            timestamp: U256::ZERO,
            number: U256::ZERO,
            input: Bytes::new(),
            output: Bytes::new(),
            gas_used: 0,
            success: true,
            children: Vec::new(),
            storage_changes: Vec::new(),
            logs: Vec::new(),
        }]);
        let files = ExecutionTraceWriter::new(dir.path()).write(&trace).unwrap();

        assert_eq!(files.log.extension().unwrap(), "log");
        assert_eq!(files.json.extension().unwrap(), "json");
        assert_eq!(
            files.log.with_extension("json"),
            files.json,
            "both files must share the same stem"
        );
        assert!(fs::read_to_string(&files.log).unwrap().contains("→ new"));
        let json: serde_json::Value =
            serde_json::from_str(&fs::read_to_string(&files.json).unwrap()).unwrap();
        assert_eq!(json["calls"][0]["kind"], "create");
    }
}
