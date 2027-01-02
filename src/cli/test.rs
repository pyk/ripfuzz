//! `test` CLI command implementation.

use std::path::PathBuf;
use std::time::{Duration, Instant};

use anyhow::{Context, Result, bail};
use clap::Parser;
use revm::primitives::Bytes;
use tracing::{error, info, warn};

use crate::cli::{HarnessId, RunId, display_path};
use crate::compilers::solc::Solc;
use crate::config::{Config, TestConfig};
use crate::evm::{
    Chain, ChainConfig, CoverageReporter, CoverageWriter, ExecutionTraceWriter, ForkDBConfig,
    SetupInput, SharedCoverage, TraceContext, Transaction,
};
use crate::logger::Logger;
use crate::tester::{
    BrokenInvariant, BrokenInvariantReporter, BrokenInvariantStats, Corpus, ErrorResolver, Fuzzer,
    Replayer, RpcSummary, SharedBrokenInvariants, Shrinker, Stats, StatsMetadata, StatsWriter,
    StopOnPanic, StopOnRevert, TestHarness,
};

/// Find broken invariants.
#[derive(Debug, Parser)]
pub struct Command {
    /// Path to harness to run.
    #[arg(value_name = "HARNESS")]
    pub harness: HarnessId,

    /// Path to the ripfuzz config file.
    #[arg(long, default_value = "ripfuzz.toml", value_name = "PATH")]
    pub config: PathBuf,

    /// Project root directory.
    #[arg(long, default_value = ".", value_name = "PATH")]
    pub root: PathBuf,

    /// Number of threads to utilize.
    ///
    /// Defaults to `test.threads` in `ripfuzz.toml`, or available parallelism.
    #[arg(long, value_name = "THREADS")]
    pub threads: Option<usize>,

    /// Maximum number of sequences to fuzz, split across all threads.
    ///
    /// Defaults to `test.max_fuzz_runs` in `ripfuzz.toml`, or `100000`.
    #[arg(long, value_name = "RUNS")]
    pub max_fuzz_runs: Option<u64>,

    /// Maximum number of shrink attempts, split across all threads.
    ///
    /// Defaults to `test.max_shrink_runs` in `ripfuzz.toml`, or `10000`.
    #[arg(long, value_name = "RUNS")]
    pub max_shrink_runs: Option<u64>,

    /// Maximum number of handler calls per sequence.
    ///
    /// Defaults to `test.max_calls` in `ripfuzz.toml`, or `8`.
    #[arg(long, value_name = "COUNT")]
    pub max_calls: Option<usize>,

    /// Stop fuzzing after this many seconds.
    ///
    /// Defaults to `test.timeout` in `ripfuzz.toml`, or no timeout.
    #[arg(long, value_name = "SECONDS")]
    pub timeout: Option<u64>,

    /// Stop fuzzing after this many distinct broken invariants.
    ///
    /// Defaults to `test.max_failures` in `ripfuzz.toml`, or `256`.
    #[arg(long, value_name = "COUNT")]
    pub max_failures: Option<usize>,

    /// Stop fuzzing on the first reverted call.
    ///
    /// Without a value, any revert stops the campaign. With a `0x`-prefixed
    /// 4-byte selector, only reverts starting with that selector stop it.
    /// Defaults to `test.stop_on_revert` in `ripfuzz.toml`.
    #[arg(long, num_args = 0..=1, default_missing_value = "any", value_name = "SELECTOR")]
    pub stop_on_revert: Option<StopOnRevert>,

    /// Stop fuzzing on the first panicking call.
    ///
    /// Without a value, any Solidity panic stops the campaign. With a panic
    /// code in decimal or `0x`-prefixed hex, only panics with that code stop
    /// it (e.g. `0x01` for failed assertions). Defaults to
    /// `test.stop_on_panic` in `ripfuzz.toml`.
    #[arg(long, num_args = 0..=1, default_missing_value = "any", value_name = "CODE")]
    pub stop_on_panic: Option<StopOnPanic>,

    /// Directory to load and save the corpus.
    ///
    /// Defaults to `test.corpus_dir` in `ripfuzz.toml`, or `.ripfuzz/corpus`.
    #[arg(long, value_name = "PATH")]
    pub corpus_dir: Option<PathBuf>,

    /// Suppress terminal log output.
    #[arg(short = 'q', long)]
    pub quiet: bool,

    /// Log verbosity level.
    #[arg(long, default_value = "info", value_name = "LEVEL")]
    pub log_level: tracing::Level,
}

impl Command {
    fn resolved(&self, config: &Config) -> TestConfig {
        let mut options = config.test.clone();
        if let Some(threads) = self.threads {
            options.threads = threads;
        }
        if let Some(max_fuzz_runs) = self.max_fuzz_runs {
            options.max_fuzz_runs = max_fuzz_runs;
        }
        if let Some(max_shrink_runs) = self.max_shrink_runs {
            options.max_shrink_runs = max_shrink_runs;
        }
        if let Some(max_calls) = self.max_calls {
            options.max_calls = max_calls;
        }
        if self.timeout.is_some() {
            options.timeout = self.timeout;
        }
        if let Some(max_failures) = self.max_failures {
            options.max_failures = max_failures;
        }
        if self.stop_on_revert.is_some() {
            options.stop_on_revert = self.stop_on_revert;
        }
        if self.stop_on_panic.is_some() {
            options.stop_on_panic = self.stop_on_panic;
        }
        if let Some(corpus_dir) = &self.corpus_dir {
            options.corpus_dir = corpus_dir.clone();
        }
        options
    }

    /// Run the `test` command and return the shrunk broken invariants.
    pub fn run(&self) -> Result<Vec<BrokenInvariant>> {
        // 1. Mint the run id shared by every per-run artifact, then initialize
        //    logging. Quiet mode writes the file layer only, so a subscriber
        //    installed by an earlier caller (e.g. a test binary) cannot leak
        //    events into the terminal.
        let run = RunId::new();
        Logger::new()
            .with_root(&self.root)
            .with_quiet(self.quiet)
            .with_level(self.log_level)
            .with_run_id(&run)
            .init()?;

        // 2. Load configuration relative to the project root and apply CLI
        //    overrides on top of the `[test]` section.
        let root = self.root.clone();
        let config = Config::new().with_root(&root).load(&self.config)?;
        let options = self.resolved(&config);

        // 3. Compile the harness via Solc relative to the project root.
        let remappings = config.compile_remappings();
        let solc_output = Solc::new()
            .with_version(&config.solc.version)
            .with_root(&root)
            .with_target(&self.harness.path)
            .with_name(&self.harness.name)
            .with_out(&config.solc.out)
            .with_evm_version(config.solc.evm_version)
            .with_optimizer(config.solc.optimizer, config.solc.optimizer_runs)
            .with_via_ir(config.solc.via_ir)
            .with_remappings(remappings)
            .compile()?;
        if config.solc.show_warning {
            for warning in solc_output.warnings() {
                warn!("{warning}");
            }
        }

        // 4. Validate the compiled output against the test harness rules.
        let test_harness = TestHarness::try_from(&solc_output)?;

        // 5. Create the test chain the harness will be deployed to.
        //
        //    Forks share the on-disk RPC cache with other commands, and a
        //    conservative batch rate limit keeps default campaigns under
        //    public-provider quotas.
        let fork_defaults = ForkDBConfig::new("")
            .cache_dir(root.join(".ripfuzz").join("cache"))
            .rate_limit(Some(10));
        let chain_config = ChainConfig::new(&root)
            .with_fork_defaults(fork_defaults)
            .coverage(true);
        let mut chain = Chain::new(chain_config)?;

        // 6. Label the trace context from the compilation output and the chain,
        //    and create the writer that saves execution traces under the root.
        let mut trace_context = TraceContext::from(&solc_output);
        let labels = chain.labels().clone();
        for (address, label) in labels {
            trace_context = trace_context.with_label(address, label);
        }
        let trace_writer = ExecutionTraceWriter::new(&root)
            .with_trace_context(trace_context.clone())
            .with_run_id(&run);

        // 7. Create the shared coverage map so the deployment and setup calls
        //    below seed the baseline the fuzzers measure new edges against.
        let coverage = SharedCoverage::new();

        // 8. Deploy the harness contract.
        info!("deploying harness");
        let deployment = chain.deploy(&test_harness)?;
        if !deployment.result.success {
            let files = trace_writer.write(&deployment.trace)?;
            error!(
                "execution trace: {} and {}",
                files.log.display(),
                files.json.display()
            );
            bail!(
                "harness contract `{}` deployment failed",
                test_harness.id().name
            );
        }
        let address = deployment
            .address
            .context("deployment succeeded but created_address is missing")?;
        coverage.merge(&deployment.coverage);
        info!("harness deployed at {address}");

        // 9. Run the setup function if the harness defines one.
        // checkrs: allow(nested_if_let)
        if let Some(setup) = test_harness.setup() {
            let setup_input = SetupInput::new(address)
                .calldata(Bytes::from(setup.selector().as_slice().to_vec()));
            let setup_output = chain.setup(setup_input)?;
            if !setup_output.result.success {
                let files = trace_writer.write(&setup_output.trace)?;
                error!(
                    "execution trace: {} and {}",
                    files.log.display(),
                    files.json.display()
                );
                bail!("harness contract `{}` setup failed", test_harness.id().name);
            }
            coverage.merge(&setup_output.coverage);
            info!("setup executed for {} at {address}", test_harness.id());
        }

        // 10. Load the persisted corpus so mutations start from known sequences.
        //     The compilation output feeds literal extraction for argument
        //     generation.
        let corpus = Corpus::new()
            .with_root(&root)
            .with_dir(&options.corpus_dir)
            .with_harness(&self.harness)
            .with_handlers(test_harness.handlers().to_vec())
            .with_solc_output(&solc_output);
        info!("loading corpus {}", display_path(&root, &corpus.path()?));
        let loaded = corpus.load()?;
        let entries = match loaded {
            1 => "1 corpus entry".to_string(),
            n => format!("{n} corpus entries"),
        };
        info!("replaying {entries}");

        // 11. Replay the loaded corpus so the fuzzers start from the coverage
        //     the sequences bring. Entries that no longer execute cleanly are
        //     dropped.
        let seed = jiff::Timestamp::now().as_nanosecond() as u64;
        let deployer = chain.deployer();
        let (corpus, _) = Replayer::new()
            .with_chain(chain.clone())
            .with_target(address)
            .with_deployer(deployer)
            .with_coverage(coverage.clone())
            .replay(corpus)?;
        info!("corpus loaded & replayed");

        // 12. Fuzz for broken invariants within the stop conditions.
        let fuzz_started = Instant::now();
        let shared_broken_invariants = SharedBrokenInvariants::new(options.max_failures);
        let fuzzer = Fuzzer::new()
            .with_chain(chain.clone())
            .with_target(address)
            .with_deployer(deployer)
            .with_handlers(test_harness.handlers().to_vec())
            .with_invariants(test_harness.invariants().to_vec())
            .with_corpus(corpus.clone())
            .with_coverage(coverage.clone())
            .with_broken_invariants(shared_broken_invariants)
            .with_threads(options.threads)
            .with_max_runs(options.max_fuzz_runs)
            .with_max_calls(options.max_calls)
            .with_timeout(options.timeout.map(Duration::from_secs))
            .with_stop_on_revert(options.stop_on_revert)
            .with_stop_on_panic(options.stop_on_panic)
            .with_seed(seed);
        let output = match fuzzer.run() {
            Ok(output) => output,
            Err(err) => {
                // Best-effort save so the corpus survives a failed campaign.
                if let Err(save_err) = corpus.save() {
                    warn!("corpus save failed: {save_err:#}");
                }
                return Err(err);
            }
        };

        let fuzz_duration = fuzz_started.elapsed();

        // 13. Shrink every broken invariant's sequence while the broken invariant
        //     still reproduces.
        let mut broken_invariants = output.broken_invariants;
        if !broken_invariants.is_empty() {
            broken_invariants = Shrinker::new()
                .with_chain(chain.clone())
                .with_target(address)
                .with_deployer(deployer)
                .with_threads(options.threads)
                .with_max_runs(options.max_shrink_runs)
                .with_timeout(options.timeout.map(Duration::from_secs))
                .with_seed(seed)
                .shrink(&broken_invariants)?;
        }

        // 14. Save the corpus for the next campaign.
        corpus.save()?;
        let entries = match corpus.len() {
            1 => "1 entry".to_string(),
            n => format!("{n} entries"),
        };
        info!(
            "corpus saved: {entries} to {}",
            display_path(&root, &corpus.path()?)
        );

        // 15. Re-run every broken invariant on a traced chain clone and save its
        //     execution traces under `.ripfuzz/traces`, logging both paths
        //     relative to the root.
        //
        //     The trigger call runs last and its state is discarded, so the
        //     optional summary call still reports on the pre-trigger state.
        let reporter = BrokenInvariantReporter::new(&root)
            .with_chain(&chain)
            .with_trace_context(&trace_context)
            .with_address(address)
            .with_summary(test_harness.summary())
            .with_run_id(&run);
        let mut broken_invariant_entries = Vec::with_capacity(broken_invariants.len());
        for broken in &broken_invariants {
            let files = reporter.report(broken)?;
            broken_invariant_entries.push(BrokenInvariantStats::new(broken, &files.log));
        }

        // 16. Run the summary function when no broken invariant was found so the
        //     campaign still reports its final state.
        if broken_invariants.is_empty()
            && let Some(summary) = test_harness.summary()
        {
            let summary_calldata = Bytes::from(summary.selector().as_slice().to_vec());
            let mut summary_chain = chain.clone();
            summary_chain.set_trace(true);
            let summary_tx = Transaction::new(address).calldata(summary_calldata);
            let summary_output = summary_chain.exec(std::slice::from_ref(&summary_tx))?;
            let trace = summary_output.trace.context("summary call trace missing")?;
            info!("\n{}", trace.display_logs_with(&trace_context));
            let files = trace_writer.write(&trace)?;
            info!(
                "execution trace for {} saved to {} and {}",
                test_harness.id(),
                display_path(&root, &files.log),
                display_path(&root, &files.json)
            );
        }

        // 17. Write the campaign coverage report and snapshot its totals.
        info!("generating coverage report");
        let coverage_summary = coverage.summary();
        let report = CoverageReporter::new()
            .solc_output(&solc_output)
            .shared_coverage(coverage)
            .base_project_path(&root)
            .build();
        let lcov_summary = report.summary();
        let coverage_file = CoverageWriter::new(&root)
            .with_run_id(&run)
            .write(&report)?;
        info!(
            "coverage report saved to {}",
            display_path(&root, &coverage_file)
        );

        // 18. Save the fuzzing statistics report under `.ripfuzz/stats`.
        //     Custom error selectors resolve to their Solidity names from
        //     the compilation output so reverts stay easy to debug.
        let mut handler_entries = output.stats.handler_stats(test_harness.handlers());
        let mut system_invariant_entries = output.stats.invariant_stats(test_harness.invariants());
        let error_resolver = ErrorResolver::from_solc_output(&solc_output);
        error_resolver.resolve(&mut handler_entries);
        error_resolver.resolve(&mut system_invariant_entries);
        let metadata = StatsMetadata {
            harness: test_harness.id().name.clone(),
            address: address.to_string(),
            chain_id: chain.cfg_env().chain_id,
            seed,
            threads: options.threads,
            max_runs: options.max_fuzz_runs,
            max_calls: options.max_calls,
            timeout_secs: options.timeout,
            duration_secs: fuzz_duration.as_secs_f64(),
            total_sequences: output.runs,
            total_handler_calls: handler_entries.iter().map(|entry| entry.calls()).sum(),
            total_invariant_checks: system_invariant_entries
                .iter()
                .map(|entry| entry.calls())
                .sum(),
            broken_invariants: broken_invariants.len(),
            rpc: RpcSummary::new()
                .with_hits(
                    handler_entries
                        .iter()
                        .map(|entry| entry.rpc().hits())
                        .sum::<u64>()
                        + system_invariant_entries
                            .iter()
                            .map(|entry| entry.rpc().hits())
                            .sum::<u64>(),
                )
                .with_misses(
                    handler_entries
                        .iter()
                        .map(|entry| entry.rpc().misses())
                        .sum::<u64>()
                        + system_invariant_entries
                            .iter()
                            .map(|entry| entry.rpc().misses())
                            .sum::<u64>(),
                )
                .with_wait_ns(
                    handler_entries
                        .iter()
                        .map(|entry| entry.rpc().wait_ns())
                        .sum::<u64>()
                        + system_invariant_entries
                            .iter()
                            .map(|entry| entry.rpc().wait_ns())
                            .sum::<u64>(),
                ),
            coverage: coverage_summary,
            lcov: lcov_summary,
        };
        let stats = Stats::new()
            .with_metadata(metadata)
            .with_handlers_stats(handler_entries)
            .with_system_invariants_stats(system_invariant_entries)
            .with_broken_invariants_stats(broken_invariant_entries);
        let stats_file = StatsWriter::new()
            .with_root(&root)
            .with_stats(stats)
            .with_run_id(&run)
            .write()?;
        info!(
            "fuzzing statistics saved to {}",
            display_path(&root, &stats_file)
        );

        Ok(broken_invariants)
    }
}
