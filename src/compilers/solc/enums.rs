//! Enum definitions extracted from the solc AST.
//!
//! [`EnumVariants`] maps canonical Solidity enum names to their variant counts.
//! Solidity ABI encodes enums as `uint8`, while the valid variant range is
//! only present in the compiler AST.

use std::collections::HashMap;

use alloy_json_abi::InternalType;
use solc::StandardJSONOutput;
use solc::ast::{ContractDefinitionNode, SourceUnitNode};

/// Variant counts of the enums declared in a compilation unit.
#[derive(Debug, Clone, Default)]
pub struct EnumVariants {
    counts: HashMap<String, usize>,
}

impl EnumVariants {
    /// Collect enum definitions from the AST of every source in `output`.
    pub fn from_output(output: &StandardJSONOutput) -> Self {
        let mut out = Self::default();
        for source in output.sources.values() {
            let Some(ast) = source.ast.as_ref() else {
                continue;
            };
            for node in &ast.nodes {
                match node {
                    SourceUnitNode::EnumDefinition(def) => {
                        out.insert(&def.canonical_name, None, &def.name, def.members.len());
                    }
                    SourceUnitNode::ContractDefinition(contract) => {
                        for member in &contract.nodes {
                            if let ContractDefinitionNode::EnumDefinition(def) = member {
                                out.insert(
                                    &def.canonical_name,
                                    Some(&contract.name),
                                    &def.name,
                                    def.members.len(),
                                );
                            }
                        }
                    }
                    _ => {}
                }
            }
        }
        out
    }

    /// Whether no enum definition was collected.
    pub fn is_empty(&self) -> bool {
        self.counts.is_empty()
    }

    /// The number of variants of the enum described by `internal_type`.
    ///
    /// Array suffixes on the `internalType` are stripped before lookup.
    pub fn variant_count(&self, internal_type: &InternalType) -> Option<usize> {
        let InternalType::Enum { contract, ty } = internal_type else {
            return None;
        };
        let name = ty.split('[').next()?;
        let canonical = match contract {
            Some(contract) => format!("{contract}.{name}"),
            None => name.to_owned(),
        };
        self.counts.get(&canonical).copied()
    }

    fn insert(&mut self, canonical: &str, contract: Option<&str>, name: &str, count: usize) {
        let key = if !canonical.is_empty() {
            canonical.to_owned()
        } else if let Some(contract) = contract {
            format!("{contract}.{name}")
        } else {
            name.to_owned()
        };
        self.counts.insert(key, count);
    }
}
