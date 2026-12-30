//! Coverage collection for the EVM chain abstraction.

pub use exec::{ExecutionContractCoverage, ExecutionCoverage};
pub use id::CoverageId;
pub use inspector::Inspector;
pub use reporter::{CoverageReport, CoverageReporter, LcovSummary};
pub use shared::{CoverageSummary, CoverageUpdate, SharedCoverage};
pub use writer::CoverageWriter;

mod edge;
mod exec;
mod id;
mod inspector;
mod reporter;
mod shared;
mod source_map;
mod writer;
