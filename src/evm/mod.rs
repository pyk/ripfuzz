//! revm-native EVM chain abstraction.
//!
//! `evm::Chain` owns EVM state and executes raw transactions. It does not know
//! about fuzzer concepts (invariants, corpus calls, labels, or contract setup).
//! Those concerns live in the caller.
//!
//! Responsibilities:
//! 1. Own EVM state: [`BlockEnv`](revm::context::BlockEnv),
//!    [`CfgEnv`](revm::context::CfgEnv), and a [`Database`].
//! 2. Execute raw transactions: [`Chain::deploy`], [`Chain::call`],
//!    [`Chain::transact`].
//! 3. Return pure data structures for traces; never format or print them.

pub use chain::ChainConfig;
pub use chain::DEFAULT_DEPLOYER;
pub use chain::{
    Chain, DeployInput, DeployLibraryInput, DeployLibraryOutput, DeployOutput, ExecOutput, Linker,
    SetupInput, SetupOutput, Transaction,
};
pub use cheatcode::CheatcodeConfig;
pub use coverage::{
    CoverageId, CoverageReport, CoverageReporter, CoverageSummary, CoverageUpdate, CoverageWriter,
    ExecutionContractCoverage, ExecutionCoverage, LcovSummary, SharedCoverage,
};
pub use forkdb::ForkDBConfig;
pub use forkdb::MockTransport;
pub use forkdb::RpcStats;
pub use result::TransactionResult;
pub use trace::{
    AddressLabel, CallContext, CallData, CallFrame, CallFrameKind, CallKind, CallResult,
    CreatedContract, DecodedLogEvent, DecodedRevert, DecodedValue, EventData, Evmole,
    ExecutionTraceWriter, StorageChange, StorageChangeData, StorageChangeInfo, StorageType, Trace,
    TraceContext, TraceData, TraceDataDisplay, TraceDisplay, TraceFiles,
};

mod chain;
mod cheatcode;
mod coverage;
mod database;
pub mod forkdb;
mod result;
mod specs;
mod trace;
