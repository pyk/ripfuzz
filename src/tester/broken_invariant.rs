//! Broken invariants discovered during fuzzing, the shared, deduplicated
//! collection that tracks them across fuzzer threads, and the reporter that
//! re-runs a broken invariant and saves its execution trace.
//!
//! A broken invariant is an explicit `BrokenInvariantError` revert emitted by
//! a handler call or by an `invariant_*` call checked after each handler call.
//!
//! ```rust,no_run
//! use ripfuzz::tester::{BrokenInvariant, Sequence};
//!
//! # let sequence = Sequence::empty();
//! let broken = BrokenInvariant::new()
//!     .with_calls(sequence)
//!     .with_id("INV-001")
//!     .with_description("total exceeded 100");
//! println!("{}", broken.reason_display());
//! ```

use std::collections::HashSet;
use std::path::{Path, PathBuf, absolute};
use std::sync::Arc;

use alloy_json_abi::Function;
use alloy_primitives::Address;
use anyhow::{Context, Result};
use parking_lot::Mutex;
use revm::primitives::Bytes;
use serde::{Deserialize, Serialize};
use tracing::info;

use crate::cli::RunId;
use crate::evm::{Chain, ExecutionTraceWriter, Trace, TraceContext, TraceFiles, Transaction};
use crate::tester::Sequence;

/// The scope of a broken invariant report.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum BrokenInvariantLevel {
    /// Reported inside a handler call.
    Function,
    /// Reported by an `invariant_*` check.
    System,
}

/// One broken invariant: the calls that reproduce it, ending with the
/// reverting call, and the explicit metadata.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct BrokenInvariant {
    sequence: Sequence,
    id: String,
    description: String,
    level: Option<BrokenInvariantLevel>,
    source: Option<String>,
}

impl BrokenInvariant {
    /// Create an empty broken invariant.
    pub fn new() -> Self {
        Self::default()
    }

    /// Set the broken invariant id, the dedup key of the collection.
    pub fn with_id(mut self, id: &str) -> Self {
        self.id = id.to_owned();
        self
    }

    /// Set the broken invariant description.
    pub fn with_description(mut self, description: &str) -> Self {
        self.description = description.to_owned();
        self
    }

    /// Set the calls that reproduce the broken invariant, ending with the
    /// reverting call.
    pub fn with_calls(mut self, sequence: Sequence) -> Self {
        self.sequence = sequence;
        self
    }

    /// Set the broken invariant scope.
    pub fn with_level(mut self, level: BrokenInvariantLevel) -> Self {
        self.level = Some(level);
        self
    }

    /// Set the function that reported the broken invariant.
    pub fn with_source(mut self, source: &str) -> Self {
        self.source = Some(source.to_owned());
        self
    }

    /// The calls that reproduce the broken invariant, ending with the
    /// reverting call.
    pub fn sequence(&self) -> &Sequence {
        &self.sequence
    }

    /// The broken invariant id.
    pub fn id(&self) -> &str {
        &self.id
    }

    /// The broken invariant description.
    pub fn description(&self) -> &str {
        &self.description
    }

    /// The broken invariant scope, when the finding is an explicit
    /// `BrokenInvariantError` report.
    pub fn level(&self) -> Option<BrokenInvariantLevel> {
        self.level
    }

    /// The function that reported the broken invariant.
    pub fn source(&self) -> Option<&str> {
        self.source.as_deref()
    }

    /// The human-readable reason, preferring description over id.
    pub fn reason_display(&self) -> String {
        if !self.description.is_empty() {
            return self.description.clone();
        }
        self.id.clone()
    }

    /// The key that identifies a distinct broken invariant: the `id` alone.
    pub fn key(&self) -> String {
        self.id.clone()
    }
}

/// Shared, deduplicated collection of broken invariants across fuzzer
/// threads.
#[derive(Debug, Clone)]
pub struct SharedBrokenInvariants {
    inner: Arc<Mutex<Inner>>,
    max: usize,
}

/// The guarded collection state.
#[derive(Debug, Default)]
struct Inner {
    broken_invariants: Vec<BrokenInvariant>,
    keys: HashSet<String>,
}

impl SharedBrokenInvariants {
    /// Create a collection that holds up to `max` distinct broken invariants.
    pub fn new(max: usize) -> Self {
        Self {
            inner: Arc::new(Mutex::new(Inner::default())),
            max,
        }
    }

    /// Lock the collection state.
    fn lock(&self) -> parking_lot::MutexGuard<'_, Inner> {
        self.inner.lock()
    }

    /// Add a broken invariant when its id is new, returning whether it was
    /// added as a distinct id.
    ///
    /// A later sequence with the same id replaces the stored one when it is
    /// strictly shorter, so the campaign keeps the best reproduction found
    /// during fuzzing. Replacement does not count as a new id.
    pub fn try_add(&self, broken: &BrokenInvariant) -> bool {
        let mut inner = self.lock();

        // 1. Replace a known id when the candidate is strictly shorter.
        if let Some(existing) = inner
            .broken_invariants
            .iter_mut()
            .find(|item| item.id() == broken.id())
        {
            if broken.sequence().len() < existing.sequence().len() {
                *existing = broken.clone();
            }
            return false;
        }

        // 2. Reject a new id when the collection is full.
        if inner.broken_invariants.len() >= self.max {
            return false;
        }

        // 3. Insert the new id.
        inner.keys.insert(broken.key());
        inner.broken_invariants.push(broken.clone());
        true
    }

    /// Whether the collection reached its capacity.
    pub fn is_full(&self) -> bool {
        self.lock().broken_invariants.len() >= self.max
    }

    /// The number of broken invariants collected so far.
    pub fn len(&self) -> usize {
        self.lock().broken_invariants.len()
    }

    /// Whether no broken invariant has been collected yet.
    pub fn is_empty(&self) -> bool {
        self.lock().broken_invariants.is_empty()
    }

    /// Snapshot all broken invariants in discovery order.
    pub fn all(&self) -> Vec<BrokenInvariant> {
        self.lock().broken_invariants.clone()
    }
}

/// Re-runs a broken invariant on a traced chain clone and saves its
/// execution trace under `{root}/.ripfuzz/traces`.
///
/// The re-run transaction batch is the broken invariant's sequence, whose
/// last call is the reverting trigger, plus the optional summary call.
///
/// ```rust,no_run
/// use ripfuzz::tester::{BrokenInvariant, BrokenInvariantReporter};
/// use ripfuzz::evm::{Chain, ChainConfig, TraceContext};
///
/// # let chain = Chain::empty(ChainConfig::default());
/// # let broken = BrokenInvariant::new().with_id("INV-001");
/// let trace_context = TraceContext::new();
/// let reporter = BrokenInvariantReporter::new(std::path::Path::new("."))
///     .with_chain(&chain)
///     .with_trace_context(&trace_context)
///     .with_address(chain.deployer());
/// reporter.report(&broken).unwrap();
/// ```
#[derive(Debug)]
pub struct BrokenInvariantReporter {
    root: PathBuf,
    chain: Option<Chain>,
    trace_context: Option<TraceContext>,
    address: Option<Address>,
    summary: Option<Function>,
    run_id: Option<RunId>,
}

impl BrokenInvariantReporter {
    /// Create a reporter that saves traces under the project root.
    pub fn new(root: &Path) -> Self {
        Self {
            root: root.to_path_buf(),
            chain: None,
            trace_context: None,
            address: None,
            summary: None,
            run_id: None,
        }
    }

    /// Set the chain the broken invariant is re-run on.
    pub fn with_chain(mut self, chain: &Chain) -> Self {
        self.chain = Some(chain.clone());
        self
    }

    /// Set the trace context used to format the saved trace.
    pub fn with_trace_context(mut self, trace_context: &TraceContext) -> Self {
        self.trace_context = Some(trace_context.clone());
        self
    }

    /// Set the address the sequence calls are sent to.
    pub fn with_address(mut self, address: Address) -> Self {
        self.address = Some(address);
        self
    }

    /// Set the optional summary call appended after the sequence.
    pub fn with_summary(mut self, summary: Option<&Function>) -> Self {
        self.summary = summary.cloned();
        self
    }

    /// Name traces after the run so artifacts of one campaign share their
    /// filename stem. Without it each trace gets a timestamped id.
    pub fn with_run_id(mut self, run_id: &RunId) -> Self {
        self.run_id = Some(run_id.clone());
        self
    }

    /// Re-run the broken invariant on a traced chain clone, save its
    /// execution traces, and return their paths relative to the root.
    pub fn report(&self, broken: &BrokenInvariant) -> Result<TraceFiles> {
        // 1. Require the execution context.
        let chain = self
            .chain
            .as_ref()
            .context("chain not set, call BrokenInvariantReporter::new().with_chain(..)")?;
        let trace_context = self.trace_context.as_ref().context(
            "trace context not set, call BrokenInvariantReporter::new().with_trace_context(..)",
        )?;
        let address = self
            .address
            .context("address not set, call BrokenInvariantReporter::new().with_address(..)")?;

        // 2. Build the traced re-run with the sequence and the summary.
        let deployer = chain.deployer();
        let mut rerun_chain = chain.clone();
        rerun_chain.set_trace(true);
        let mut transactions: Vec<Transaction> = broken.sequence().transactions(address, deployer);
        if let Some(summary) = &self.summary {
            transactions.push(
                Transaction::new(address)
                    .calldata(Bytes::from(summary.selector().as_slice().to_vec())),
            );
        }

        // 3. Execute the re-run, the reverting trigger is expected and
        //    does not invalidate the logs of the calls before it.
        let output = rerun_chain.exec(&transactions)?;

        // 4. Save the execution traces for offline analysis.
        let trace = output
            .trace
            .context("broken invariant re-run trace missing")?;
        let files = self.save_trace(trace_context, &trace)?;
        info!(
            "broken invariant {} saved to {} and {}",
            broken.id(),
            files.log.display(),
            files.json.display()
        );
        Ok(files)
    }

    /// Save both execution traces under `{root}/.ripfuzz/traces` and return
    /// their paths relative to the root for logging.
    fn save_trace(&self, trace_context: &TraceContext, trace: &Trace) -> Result<TraceFiles> {
        // 1. Write the execution traces through the shared trace writer.
        let mut writer =
            ExecutionTraceWriter::new(&self.root).with_trace_context(trace_context.clone());
        if let Some(run) = &self.run_id {
            writer = writer.with_run_id(run);
        }
        let files = writer.write(trace)?;

        // 2. Return the paths relative to the root so logs stay portable.
        //    The writer returns absolute paths, so the root is absolutized
        //    before stripping.
        let root = absolute(&self.root)?;
        Ok(TraceFiles {
            log: files
                .log
                .strip_prefix(&root)
                .unwrap_or(&files.log)
                .to_path_buf(),
            json: files
                .json
                .strip_prefix(&root)
                .unwrap_or(&files.json)
                .to_path_buf(),
        })
    }
}

#[cfg(test)]
mod tests {
    use alloy_dyn_abi::DynSolValue;
    use alloy_json_abi::Function;

    use super::*;
    use crate::tester::Call;

    fn call(name: &str) -> Call {
        Call::new(Function::parse(name).unwrap(), DynSolValue::Tuple(vec![]))
    }

    fn broken_with_calls(id: &str, names: &[&str]) -> BrokenInvariant {
        BrokenInvariant::new()
            .with_calls(Sequence::new(names.iter().map(|name| call(name)).collect()))
            .with_id(id)
            .with_description("desc")
    }

    fn broken_with_id(id: &str) -> BrokenInvariant {
        BrokenInvariant::new()
            .with_calls(Sequence::empty())
            .with_id(id)
            .with_description("desc")
    }

    #[test]
    fn reason_display_prefers_description() {
        let broken = BrokenInvariant::new()
            .with_id("ID-001")
            .with_description("my desc");

        assert_eq!(broken.reason_display(), "my desc");
    }

    #[test]
    fn reason_display_falls_back_to_id() {
        let broken = BrokenInvariant::new().with_id("ID-001");

        assert_eq!(broken.reason_display(), "ID-001");
    }

    #[test]
    fn try_add_deduplicates_by_id() {
        let broken_invariants = SharedBrokenInvariants::new(8);
        let first = broken_with_id("ID-001");
        let same = BrokenInvariant::new()
            .with_id("ID-001")
            .with_description("other");

        assert!(broken_invariants.try_add(&first));
        assert!(!broken_invariants.try_add(&same));
        assert_eq!(broken_invariants.len(), 1);
    }

    #[test]
    fn try_add_replaces_a_longer_sequence_with_the_same_id() {
        let broken_invariants = SharedBrokenInvariants::new(8);
        let long = broken_with_calls("ID-001", &["a()", "b()", "c()"]);
        let short = broken_with_calls("ID-001", &["c()"]);

        assert!(broken_invariants.try_add(&long));
        assert!(!broken_invariants.try_add(&short));
        assert_eq!(broken_invariants.len(), 1);
        assert_eq!(broken_invariants.all()[0].sequence().len(), 1);
    }

    #[test]
    fn try_add_keeps_the_shorter_sequence_when_a_longer_duplicate_arrives() {
        let broken_invariants = SharedBrokenInvariants::new(8);
        let short = broken_with_calls("ID-001", &["c()"]);
        let long = broken_with_calls("ID-001", &["a()", "b()", "c()"]);

        assert!(broken_invariants.try_add(&short));
        assert!(!broken_invariants.try_add(&long));
        assert_eq!(broken_invariants.len(), 1);
        assert_eq!(broken_invariants.all()[0].sequence().len(), 1);
    }

    #[test]
    fn try_add_keeps_distinct_ids() {
        let broken_invariants = SharedBrokenInvariants::new(8);
        let first = broken_with_id("ID-001");
        let second = BrokenInvariant::new()
            .with_id("ID-002")
            .with_description("desc");

        assert!(broken_invariants.try_add(&first));
        assert!(broken_invariants.try_add(&second));
        assert_eq!(broken_invariants.len(), 2);
    }

    #[test]
    fn try_add_stops_at_capacity() {
        let broken_invariants = SharedBrokenInvariants::new(1);
        let overflow = BrokenInvariant::new().with_id("ID-002");

        assert!(broken_invariants.try_add(&broken_with_id("ID-001")));
        assert!(!broken_invariants.is_empty());
        assert!(broken_invariants.is_full());
        assert!(!broken_invariants.try_add(&overflow));
        assert_eq!(broken_invariants.len(), 1);
    }

    #[test]
    fn all_preserves_discovery_order() {
        let broken_invariants = SharedBrokenInvariants::new(8);
        broken_invariants.try_add(&broken_with_id("ID-001"));
        broken_invariants.try_add(&BrokenInvariant::new().with_id("ID-002"));

        let snapshot = broken_invariants.all();
        assert_eq!(snapshot.len(), 2);
        assert_eq!(snapshot[0].id(), "ID-001");
        assert_eq!(snapshot[1].id(), "ID-002");
    }

    #[test]
    fn key_is_id() {
        let broken = broken_with_id("MY-ID");
        assert_eq!(broken.key(), "MY-ID");
    }
}
