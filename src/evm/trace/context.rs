//! Trace context for formatting and decoding raw execution traces.
//!
//! [`TraceContext`] collects ABIs and address labels from solc output,
//! then provides lookup methods used by [`Trace::display_with`](crate::evm::trace::Trace::display_with).

use std::collections::HashMap;

use alloy_dyn_abi::{DynSolEvent, DynSolType, DynSolValue};
use alloy_json_abi::{EventParam, InternalType, JsonAbi, Param};
use alloy_primitives::{B256, FixedBytes, U256, b256, keccak256};
use alloy_sol_types::SolError;
use revm::primitives::{Address, Bytes};
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use solc::ast::{
    ContractDefinition, ContractDefinitionNode, ElementaryType, FunctionDefinition, SourceUnit,
    SourceUnitNode, StorageLocation,
};
use solc::{Bytecode, StandardJSONOutput};

use crate::compilers::solc::SolcOutput;
use crate::evm::chain::DEFAULT_DEPLOYER;
use crate::evm::cheatcode::VM_ADDRESS;
use crate::evm::trace::common_events::CommonEvents;
use crate::evm::trace::evmole::Evmole;
use crate::evm::trace::{MappingSlots, StorageType};

alloy_sol_types::sol! {
    error BrokenInvariantError(string id, string description);
}

/// A single bytecode entry for matching runtime code against artifacts.
#[derive(Debug, Clone)]
struct BytecodeEntry {
    name: String,
    base_hash: B256,
    positions: Vec<(usize, usize)>,
}

/// Context for decoding and formatting a raw [`Trace`](crate::evm::trace::Trace).
///
/// Collects ABIs, address labels, and runtime bytecode hashes from solc
/// output, then provides lookup methods for the trace display logic.
/// A single field within a struct element of an array.
#[derive(Debug, Clone)]
struct StructField {
    name: String,
    slot_offset: usize,
    ty: StorageType,
    bytes: usize,
}

/// Metadata for an array variable so that hashed element slots can be
/// resolved back to `array[index]`.
#[derive(Debug, Clone)]
struct ArrayInfo {
    name: String,
    element_type: StorageType,
    element_slots: usize,
    start_slot: U256,
    /// Fixed length for fixed arrays; `None` for dynamic arrays.
    len: Option<usize>,
    /// Struct field layout when the element type is a struct.
    struct_fields: Option<Vec<StructField>>,
}

/// A single packed variable within a storage slot.
#[derive(Debug, Clone)]
struct StorageEntry {
    offset: usize,
    name: String,
    ty: StorageType,
    bytes: usize,
}

/// A single changed variable resolved from a packed storage slot.
#[derive(Debug)]
pub struct StorageChangeInfo<'a> {
    pub name: String,
    pub ty: &'a StorageType,
    pub offset: usize,
    pub bytes: usize,
}

/// One decoded ABI value with its parameter name, Solidity type, and JSON value.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct DecodedValue {
    /// ABI parameter name, empty when the type is inferred without an ABI.
    pub name: Option<String>,
    /// Solidity type used to decode the value.
    #[serde(rename = "type")]
    pub ty: String,
    /// Structured value, with large integers kept as decimal strings.
    pub value: serde_json::Value,
}

/// Structured revert reason decoded from EVM return data.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum DecodedRevert {
    Error {
        message: String,
    },
    Panic {
        code: String,
        kind: String,
    },
    BrokenInvariant {
        id: String,
        description: String,
    },
    CustomError {
        name: String,
        arguments: Vec<DecodedValue>,
    },
    NoCode {
        address: String,
    },
    Empty,
    Unknown {
        data: String,
    },
}

/// A decoded `Log(...)` cheatcode event.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct DecodedLogEvent {
    pub message: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub value: Option<DecodedValue>,
}

/// Metadata for a mapping variable so that hashed mapping slots can be
/// resolved back to human-readable `mapping[key]` labels.
#[derive(Debug, Clone)]
struct MappingInfo {
    name: String,
    base_slot: U256,
    key_types: Vec<String>,
    value_storage_type: StorageType,
    value_struct_fields: Option<Vec<StructField>>,
    value_element_slots: usize,
}

#[derive(Debug, Clone)]
pub struct TraceContext {
    labels: HashMap<Address, String>,
    abis: Vec<JsonAbi>,
    bytecode_entries: Vec<BytecodeEntry>,
    initcode_entries: Vec<BytecodeEntry>,
    /// Maps 4-byte function selector → [`FunctionDefinition`] from the AST.
    /// Used to decode library internal calls with proper struct resolution.
    ast_functions: HashMap<[u8; 4], FunctionDefinition>,
    /// Maps AST node ID → struct member fields for resolving
    /// [`solc::ast::UserDefinedTypeName`] references.
    struct_field_index: HashMap<i64, Vec<solc::ast::VariableDeclaration>>,
    /// Maps contract name -> (slot -> list of packed variables).
    storage_names: HashMap<String, HashMap<U256, Vec<StorageEntry>>>,
    /// Maps contract name -> list of arrays for element-slot resolution.
    array_info: HashMap<String, Vec<ArrayInfo>>,
    /// Maps contract name -> list of mappings for slot resolution.
    mapping_info: HashMap<String, Vec<MappingInfo>>,
}

impl Default for TraceContext {
    fn default() -> Self {
        let mut labels = HashMap::new();
        labels.insert(VM_ADDRESS, "RipfuzzVM".into());
        labels.insert(DEFAULT_DEPLOYER, "RipfuzzDeployer".into());
        Self {
            labels,
            abis: Vec::new(),
            bytecode_entries: Vec::new(),
            initcode_entries: Vec::new(),
            ast_functions: HashMap::new(),
            struct_field_index: HashMap::new(),
            storage_names: HashMap::new(),
            array_info: HashMap::new(),
            mapping_info: HashMap::new(),
        }
    }
}

impl TraceContext {
    /// Create a [`TraceContext`] with standard-event ABIs and default labels.
    pub fn new() -> Self {
        Self::default().with_abi(CommonEvents::abi())
    }

    /// Build a [`TraceContext`] from a solc standard JSON output.
    ///
    /// Every contract in the compilation unit contributes its ABI, bytecode
    /// entries, AST indexes, and storage layout. Sources without an AST, and
    /// contracts without an ABI or AST definition, are skipped.
    pub fn from_solc_output(output: &StandardJSONOutput) -> Self {
        // 1. Walk each source that has an AST and index its contracts.
        let mut ctx = Self::default();
        let mut bytecode_entries = Vec::new();
        let mut initcode_entries = Vec::new();

        for (source_path, contracts) in &output.contracts {
            let Some(source) = output.sources.get(source_path) else {
                continue;
            };
            let Some(ast) = source.ast.as_ref() else {
                continue;
            };

            collect_struct_defs(ast, &mut ctx.struct_field_index);
            collect_ast_functions(ast, &mut ctx.ast_functions);

            for (contract_name, contract) in contracts {
                // 2. Skip contracts that cannot be classified or decoded.
                let Some(def) = contract_definition(ast, contract_name) else {
                    continue;
                };
                let Some(abi) = contract.abi.as_ref() else {
                    continue;
                };
                let is_library = matches!(def.contract_kind, solc::ast::ContractKind::Library);

                // 3. Index runtime and init bytecode, storage layout, and ABI.
                let evm = contract.evm.as_ref();
                if let Some(entry) = evm.and_then(|evm| {
                    bytecode_entry(contract_name, evm.deployed_bytecode.as_ref(), is_library)
                }) {
                    bytecode_entries.push(entry);
                }
                if let Some(entry) =
                    evm.and_then(|evm| bytecode_entry(contract_name, evm.bytecode.as_ref(), false))
                {
                    initcode_entries.push(entry);
                }

                if let Some(layout) = contract.storage_layout.as_ref()
                    && let Some((names, arrays, mappings)) = parse_storage_layout(layout)
                {
                    // checkrs: allow(clone_in_loops)
                    ctx.storage_names.insert(contract_name.clone(), names);
                    // checkrs: allow(clone_in_loops)
                    ctx.array_info.insert(contract_name.clone(), arrays);
                    // checkrs: allow(clone_in_loops)
                    ctx.mapping_info.insert(contract_name.clone(), mappings);
                }

                ctx.abis.push(retype(abi));
            }
        }

        ctx.bytecode_entries = bytecode_entries;
        ctx.initcode_entries = initcode_entries;
        ctx.abis.push(CommonEvents::abi());
        ctx
    }

    /// Set an address label for formatting.
    pub fn with_label(mut self, address: Address, label: impl Into<String>) -> Self {
        self.labels.insert(address, label.into());
        self
    }

    /// Add an ABI for decoding function calls and revert reasons.
    pub fn with_abi(mut self, abi: JsonAbi) -> Self {
        self.abis.push(abi);
        self
    }

    /// Get the label for an address, if one is registered.
    pub fn get_label(&self, address: &Address) -> Option<&str> {
        self.labels.get(address).map(|s| s.as_str())
    }

    /// Look up a contract name by its runtime bytecode.
    ///
    /// Matches against the bytecode index, masking out library link-reference
    /// positions so that linked and unlinked bytecodes match.
    pub fn resolve_by_bytecode(&self, code: &Bytes) -> Option<&str> {
        let mut masked = code.to_vec();
        for entry in &self.bytecode_entries {
            zero_out_positions(&mut masked, &entry.positions);
            if keccak256(&masked) == entry.base_hash {
                return Some(&entry.name);
            }
            // Restore masked bytes for the next entry.
            for (start, len) in &entry.positions {
                for i in *start..*start + *len {
                    if i < masked.len() {
                        masked[i] = code[i];
                    }
                }
            }
        }
        None
    }

    /// Look up a contract name by its initcode.
    ///
    /// Matches against the initcode index, masking out library link-reference
    /// positions so that linked and unlinked bytecodes match.
    pub fn resolve_by_initcode(&self, code: &Bytes) -> Option<&str> {
        let mut masked = code.to_vec();
        for entry in &self.initcode_entries {
            zero_out_positions(&mut masked, &entry.positions);
            if keccak256(&masked) == entry.base_hash {
                return Some(&entry.name);
            }
            // Restore masked bytes for the next entry.
            for (start, len) in &entry.positions {
                for i in *start..*start + *len {
                    if i < masked.len() {
                        masked[i] = code[i];
                    }
                }
            }
        }
        None
    }

    /// Look up the human-readable name for a storage slot in a contract.
    ///
    /// The `contract_name` is the label or name that was registered for the
    /// contract address (e.g. via bytecode matching or explicit `with_label`).
    ///
    /// Returns `true` if the named contract has any storage layout registered.
    pub fn has_storage(&self, contract_name: &str) -> bool {
        self.storage_names.contains_key(contract_name)
            || self.mapping_info.contains_key(contract_name)
    }

    /// Look up the human-readable name for a storage slot in a contract.
    pub fn resolve_storage_name(
        &self,
        contract_name: &str,
        slot: &U256,
        mapping_slots: Option<&MappingSlots>,
    ) -> Option<String> {
        if let Some(entries) = self
            .storage_names
            .get(contract_name)
            .and_then(|map| map.get(slot))
            && let Some(entry) = entries.first()
        {
            return match entry.ty {
                // Fixed array: base slot is the first element.
                StorageType::Array { len: Some(_), .. } => Some(format!("{}[0]", entry.name)),
                // Dynamic array: base slot holds the length.
                StorageType::Array { len: None, .. } => Some(format!("{}.length", entry.name)),
                _ => Some(entry.name.clone()),
            };
        }
        // Check if the slot belongs to an array element.
        // Pick the array with the largest start_slot that is <= the target
        // slot (most specific match).
        if let Some(arrays) = self.array_info.get(contract_name) {
            let mut best: Option<&ArrayInfo> = None;
            for array in arrays {
                if *slot >= array.start_slot {
                    let offset = slot - array.start_slot;
                    let index = offset / U256::from(array.element_slots);
                    let in_bounds = match array.len {
                        Some(len) => match usize::try_from(index) {
                            Ok(idx) => idx < len,
                            Err(_) => false,
                        },
                        None => {
                            // Guard against mapping slots being misidentified as
                            // dynamic array elements. In practice, dynamic arrays
                            // rarely exceed 10 million elements.
                            let idx = u64::try_from(index).unwrap_or(u64::MAX);
                            idx < 10_000_000
                        }
                    };
                    if !in_bounds {
                        continue;
                    }
                    if best
                        .map(|b| array.start_slot > b.start_slot)
                        .unwrap_or(true)
                    {
                        best = Some(array);
                    }
                }
            }
            if let Some(array) = best {
                let offset = slot - array.start_slot;
                let index = offset / U256::from(array.element_slots);
                let field_offset =
                    u64::try_from(offset % U256::from(array.element_slots)).unwrap_or(0) as usize;
                let name = format!("{}[{}]", array.name, index);
                if let Some(fields) = &array.struct_fields
                    && let Some(field) = fields.iter().find(|f| f.slot_offset == field_offset)
                {
                    return Some(format!("{}.{}", name, field.name));
                }
                return Some(name);
            }
        }
        // Check if the slot belongs to a mapping (or a struct/array inside a mapping).
        if let Some(mapping_slots) = mapping_slots {
            let slot_b256 = B256::from(*slot);

            // Direct mapping slot.
            if let Some(keys) = mapping_slots.key_chain(slot_b256) {
                let base_slot = mapping_slots.base_slot(slot_b256)?;
                let base_u256 = U256::from_be_bytes(base_slot.0);
                for info in self.mapping_info.get(contract_name)? {
                    if info.base_slot == base_u256 {
                        // checkrs: allow(clone_in_loops)
                        let mut label = info.name.clone();
                        for (key, key_type) in keys.iter().zip(info.key_types.iter()) {
                            let key_ty = StorageType::parse(key_type)?;
                            let key_u256 = U256::from_be_bytes(key.0);
                            let key_str = key_ty.format_value(key_u256, 0, 32);
                            label = format!("{}[{}]", label, key_str);
                        }
                        // Dynamic array base slot inside mapping: show length.
                        if let StorageType::Array { len: None, .. } = &info.value_storage_type {
                            return Some(format!("{}.length", label));
                        }
                        // Struct base slot inside mapping: show first field.
                        if let Some(fields) = &info.value_struct_fields
                            && let Some(field) = fields.iter().find(|f| f.slot_offset == 0)
                        {
                            return Some(format!("{}.{}", label, field.name));
                        }
                        return Some(label);
                    }
                }
            }

            // Mapping slot + offset (struct field or fixed array element).
            for m_slot in mapping_slots.keys.keys() {
                let m_u256 = U256::from_be_bytes(m_slot.0);
                if *slot >= m_u256 {
                    let offset = slot - m_u256;
                    let Ok(offset_usize) = usize::try_from(offset) else {
                        continue;
                    };
                    let Some(keys) = mapping_slots.key_chain(*m_slot) else {
                        continue;
                    };
                    let Some(base_slot) = mapping_slots.base_slot(*m_slot) else {
                        continue;
                    };
                    let base_u256 = U256::from_be_bytes(base_slot.0);
                    for info in self.mapping_info.get(contract_name)? {
                        if info.base_slot != base_u256 {
                            continue;
                        }
                        // checkrs: allow(clone_in_loops)
                        let mut label = info.name.clone();
                        for (key, key_type) in keys.iter().zip(info.key_types.iter()) {
                            let key_ty = StorageType::parse(key_type)?;
                            let key_u256 = U256::from_be_bytes(key.0);
                            let key_str = key_ty.format_value(key_u256, 0, 32);
                            label = format!("{}[{}]", label, key_str);
                        }
                        // Struct field inside mapping value (including array fields).
                        if let Some(fields) = &info.value_struct_fields {
                            if let Some(field) =
                                fields.iter().find(|f| f.slot_offset == offset_usize)
                            {
                                if let StorageType::Array { len: Some(_), .. } = &field.ty {
                                    return Some(format!("{}.{}[0]", label, field.name));
                                }
                                return Some(format!("{}.{}", label, field.name));
                            }
                            // Check if offset falls within a struct field that is a fixed array.
                            for field in fields.iter() {
                                if let StorageType::Array {
                                    len: Some(len),
                                    element,
                                } = &field.ty
                                {
                                    let total_slots = field.bytes.div_ceil(32);
                                    if offset_usize >= field.slot_offset
                                        && offset_usize < field.slot_offset + total_slots
                                    {
                                        let slot_index = offset_usize - field.slot_offset;
                                        let element_slots = element.slot_size().div_ceil(32);
                                        let index = if element_slots > 1 {
                                            slot_index / element_slots
                                        } else {
                                            slot_index * (32 / element.slot_size())
                                        };
                                        if index < *len {
                                            return Some(format!(
                                                "{}.{}[{}]",
                                                label, field.name, index
                                            ));
                                        }
                                    }
                                }
                            }
                        }
                        // Fixed array element inside mapping value.
                        if let StorageType::Array { len: Some(len), .. } = &info.value_storage_type
                        {
                            let index = offset_usize / info.value_element_slots;
                            if index < *len {
                                let field_offset = offset_usize % info.value_element_slots;
                                if let Some(fields) = &info.value_struct_fields
                                    && let Some(field) =
                                        fields.iter().find(|f| f.slot_offset == field_offset)
                                {
                                    return Some(format!("{}[{}].{}", label, index, field.name));
                                }
                                return Some(format!("{}[{}]", label, index));
                            }
                        }
                        // Dynamic array length inside mapping value.
                        if let StorageType::Array { len: None, .. } = &info.value_storage_type
                            && offset_usize == 0
                        {
                            return Some(format!("{}.length", label));
                        }
                        break;
                    }
                }
            }

            // Dynamic array element of a mapping slot.
            for m_slot in mapping_slots.keys.keys() {
                let _m_u256 = U256::from_be_bytes(m_slot.0);
                let data_start = U256::from_be_bytes(keccak256(m_slot.0).0);
                if *slot >= data_start {
                    let offset = slot - data_start;
                    let Ok(index) = u64::try_from(offset) else {
                        continue;
                    };
                    if index >= 10_000_000 {
                        continue;
                    }
                    let Some(keys) = mapping_slots.key_chain(*m_slot) else {
                        continue;
                    };
                    let Some(base_slot) = mapping_slots.base_slot(*m_slot) else {
                        continue;
                    };
                    let base_u256 = U256::from_be_bytes(base_slot.0);
                    for info in self.mapping_info.get(contract_name)? {
                        if info.base_slot != base_u256 {
                            continue;
                        }
                        if let StorageType::Array { len: None, .. } = &info.value_storage_type {
                            // checkrs: allow(clone_in_loops)
                            let mut label = info.name.clone();
                            for (key, key_type) in keys.iter().zip(info.key_types.iter()) {
                                let key_ty = StorageType::parse(key_type)?;
                                let key_u256 = U256::from_be_bytes(key.0);
                                let key_str = key_ty.format_value(key_u256, 0, 32);
                                label = format!("{}[{}]", label, key_str);
                            }
                            let field_offset = (index as usize) % info.value_element_slots;
                            if let Some(fields) = &info.value_struct_fields
                                && let Some(field) =
                                    fields.iter().find(|f| f.slot_offset == field_offset)
                            {
                                return Some(format!("{}[{}].{}", label, index, field.name));
                            }
                            return Some(format!("{}[{}]", label, index));
                        }
                        break;
                    }
                }
            }

            // Dynamic array element nested inside a struct field of a
            // top-level array (e.g. `offers[0].offer.market.collateralParams[0]`).
            // These data areas are computed via keccak256(length_slot) with
            // 32-byte input and recorded in array_starts.
            for (data_start, parent_slot) in mapping_slots.array_start_entries() {
                // Skip data starts whose parent is a mapping-slot result
                // (those are already handled by the mapping dynamic-array
                // paths above).
                if mapping_slots.is_mapping_result(parent_slot) {
                    continue;
                }
                let data_start_u256 = U256::from_be_bytes(data_start.0);
                if *slot < data_start_u256 {
                    continue;
                }
                let offset = slot - data_start_u256;
                let Ok(offset_usize) = usize::try_from(offset) else {
                    continue;
                };
                let parent_u256 = U256::from_be_bytes(parent_slot.0);
                // Find which array element the parent slot belongs to.
                let Some(arrays) = self.array_info.get(contract_name) else {
                    continue;
                };
                let mut array_match: Option<(&ArrayInfo, U256)> = None;
                for array in arrays {
                    if parent_u256 >= array.start_slot {
                        let rel = parent_u256 - array.start_slot;
                        let idx = rel / U256::from(array.element_slots);
                        let in_bounds = match array.len {
                            Some(len) => match usize::try_from(idx) {
                                Ok(i) => i < len,
                                Err(_) => false,
                            },
                            None => {
                                let i = u64::try_from(idx).unwrap_or(u64::MAX);
                                i < 10_000_000
                            }
                        };
                        if !in_bounds {
                            continue;
                        }
                        if array_match
                            .as_ref()
                            .map(|(a, _)| array.start_slot > a.start_slot)
                            .unwrap_or(true)
                        {
                            array_match = Some((array, idx));
                        }
                    }
                }
                let Some((array, elem_idx)) = array_match else {
                    continue;
                };
                let field_offset_rel =
                    (parent_u256 - array.start_slot) % U256::from(array.element_slots);
                let field_off = u64::try_from(field_offset_rel).unwrap_or(0) as usize;
                let Some(fields) = &array.struct_fields else {
                    continue;
                };
                let Some(dyn_array_field) = fields.iter().find(|f| f.slot_offset == field_off)
                else {
                    continue;
                };
                if !matches!(dyn_array_field.ty, StorageType::Array { len: None, .. }) {
                    continue;
                }
                let StorageType::Array { element, len: None } = &dyn_array_field.ty else {
                    continue;
                };
                let element_slots = element.slot_size().div_ceil(32);
                let index = offset_usize / element_slots;
                if index >= 10_000_000 {
                    continue;
                }
                let name = format!("{}[{}]", array.name, elem_idx);
                let label = format!("{}.{}", name, dyn_array_field.name);
                return Some(format!("{}[{}]", label, index));
            }
        }
        None
    }

    /// Look up the storage type for a storage slot in a contract.
    pub fn resolve_storage_type(
        &self,
        contract_name: &str,
        slot: &U256,
        mapping_slots: Option<&MappingSlots>,
    ) -> Option<&StorageType> {
        if let Some(entries) = self
            .storage_names
            .get(contract_name)
            .and_then(|map| map.get(slot))
            && let Some(entry) = entries.first()
        {
            return match &entry.ty {
                // Fixed array: base slot is the first element.
                StorageType::Array {
                    element,
                    len: Some(_),
                    ..
                } => Some(element.as_ref()),
                _ => Some(&entry.ty),
            };
        }
        // Check if the slot belongs to an array element.
        // Pick the array with the largest start_slot that is <= the target
        // slot (most specific match).
        if let Some(arrays) = self.array_info.get(contract_name) {
            let mut best: Option<&ArrayInfo> = None;
            for array in arrays {
                if *slot >= array.start_slot {
                    let offset = slot - array.start_slot;
                    let index = offset / U256::from(array.element_slots);
                    let in_bounds = match array.len {
                        Some(len) => match usize::try_from(index) {
                            Ok(idx) => idx < len,
                            Err(_) => false,
                        },
                        None => {
                            // Guard against mapping slots being misidentified as
                            // dynamic array elements. In practice, dynamic arrays
                            // rarely exceed 10 million elements.
                            let idx = u64::try_from(index).unwrap_or(u64::MAX);
                            idx < 10_000_000
                        }
                    };
                    if !in_bounds {
                        continue;
                    }
                    if best
                        .map(|b| array.start_slot > b.start_slot)
                        .unwrap_or(true)
                    {
                        best = Some(array);
                    }
                }
            }
            if let Some(array) = best {
                let offset = slot - array.start_slot;
                let field_offset =
                    u64::try_from(offset % U256::from(array.element_slots)).unwrap_or(0) as usize;
                if let Some(fields) = &array.struct_fields
                    && let Some(field) = fields.iter().find(|f| f.slot_offset == field_offset)
                {
                    return Some(&field.ty);
                }
                return Some(&array.element_type);
            }
        }
        // Check if the slot belongs to a mapping (or a struct/array inside a mapping).
        if let Some(mapping_slots) = mapping_slots {
            let slot_b256 = B256::from(*slot);

            // Direct mapping slot.
            if let Some(_keys) = mapping_slots.key_chain(slot_b256) {
                let base_slot = mapping_slots.base_slot(slot_b256)?;
                let base_u256 = U256::from_be_bytes(base_slot.0);
                for info in self.mapping_info.get(contract_name)? {
                    if info.base_slot == base_u256 {
                        return Some(&info.value_storage_type);
                    }
                }
            }

            // Mapping slot + offset (struct field or fixed array element).
            for m_slot in mapping_slots.keys.keys() {
                let m_u256 = U256::from_be_bytes(m_slot.0);
                if *slot >= m_u256 {
                    let offset = slot - m_u256;
                    let Ok(offset_usize) = usize::try_from(offset) else {
                        continue;
                    };
                    let Some(base_slot) = mapping_slots.base_slot(*m_slot) else {
                        continue;
                    };
                    let base_u256 = U256::from_be_bytes(base_slot.0);
                    for info in self.mapping_info.get(contract_name)? {
                        if info.base_slot != base_u256 {
                            continue;
                        }
                        // Struct field inside mapping value (including array fields).
                        if let Some(fields) = &info.value_struct_fields {
                            if let Some(field) =
                                fields.iter().find(|f| f.slot_offset == offset_usize)
                            {
                                if let StorageType::Array { element, .. } = &field.ty {
                                    return Some(element.as_ref());
                                }
                                return Some(&field.ty);
                            }
                            // Check if offset falls within a struct field that is a fixed array.
                            for field in fields.iter() {
                                if let StorageType::Array { element, .. } = &field.ty {
                                    let total_slots = field.bytes.div_ceil(32);
                                    if offset_usize >= field.slot_offset
                                        && offset_usize < field.slot_offset + total_slots
                                    {
                                        return Some(element.as_ref());
                                    }
                                }
                            }
                        }
                        // Fixed array element inside mapping value.
                        if let StorageType::Array {
                            element,
                            len: Some(_),
                        } = &info.value_storage_type
                        {
                            let field_offset = offset_usize % info.value_element_slots;
                            if let Some(fields) = &info.value_struct_fields
                                && let Some(field) =
                                    fields.iter().find(|f| f.slot_offset == field_offset)
                            {
                                return Some(&field.ty);
                            }
                            return Some(element.as_ref());
                        }
                        // Dynamic array length inside mapping value.
                        if let StorageType::Array { len: None, .. } = &info.value_storage_type
                            && offset_usize == 0
                        {
                            return Some(&info.value_storage_type);
                        }
                        break;
                    }
                }
            }

            // Dynamic array element of a mapping slot.
            for m_slot in mapping_slots.keys.keys() {
                let _m_u256 = U256::from_be_bytes(m_slot.0);
                let data_start = U256::from_be_bytes(keccak256(m_slot.0).0);
                if *slot >= data_start {
                    let offset = slot - data_start;
                    let Ok(index) = u64::try_from(offset) else {
                        continue;
                    };
                    if index >= 10_000_000 {
                        continue;
                    }
                    let Some(base_slot) = mapping_slots.base_slot(*m_slot) else {
                        continue;
                    };
                    let base_u256 = U256::from_be_bytes(base_slot.0);
                    for info in self.mapping_info.get(contract_name)? {
                        if info.base_slot != base_u256 {
                            continue;
                        }
                        if let StorageType::Array {
                            element, len: None, ..
                        } = &info.value_storage_type
                        {
                            let field_offset = (index as usize) % info.value_element_slots;
                            if let Some(fields) = &info.value_struct_fields
                                && let Some(field) =
                                    fields.iter().find(|f| f.slot_offset == field_offset)
                            {
                                return Some(&field.ty);
                            }
                            return Some(element.as_ref());
                        }
                        break;
                    }
                }
            }

            // Dynamic array element nested inside a struct field of a
            // top-level array.
            for (data_start, parent_slot) in mapping_slots.array_start_entries() {
                // Skip data starts whose parent is a mapping slot.
                if mapping_slots.is_mapping_result(parent_slot) {
                    continue;
                }
                let data_start_u256 = U256::from_be_bytes(data_start.0);
                if *slot < data_start_u256 {
                    continue;
                }
                let offset = slot - data_start_u256;
                let Ok(offset_usize) = usize::try_from(offset) else {
                    continue;
                };
                let parent_u256 = U256::from_be_bytes(parent_slot.0);
                let Some(arrays) = self.array_info.get(contract_name) else {
                    continue;
                };
                let mut array_match: Option<(&ArrayInfo, U256)> = None;
                for array in arrays {
                    if parent_u256 >= array.start_slot {
                        let rel = parent_u256 - array.start_slot;
                        let idx = rel / U256::from(array.element_slots);
                        let in_bounds = match array.len {
                            Some(len) => match usize::try_from(idx) {
                                Ok(i) => i < len,
                                Err(_) => false,
                            },
                            None => {
                                let i = u64::try_from(idx).unwrap_or(u64::MAX);
                                i < 10_000_000
                            }
                        };
                        if !in_bounds {
                            continue;
                        }
                        if array_match
                            .as_ref()
                            .map(|(a, _)| array.start_slot > a.start_slot)
                            .unwrap_or(true)
                        {
                            array_match = Some((array, idx));
                        }
                    }
                }
                let Some((array, _elem_idx)) = array_match else {
                    continue;
                };
                let field_offset_rel =
                    (parent_u256 - array.start_slot) % U256::from(array.element_slots);
                let field_off = u64::try_from(field_offset_rel).unwrap_or(0) as usize;
                let Some(fields) = &array.struct_fields else {
                    continue;
                };
                let Some(dyn_array_field) = fields.iter().find(|f| f.slot_offset == field_off)
                else {
                    continue;
                };
                if !matches!(dyn_array_field.ty, StorageType::Array { len: None, .. }) {
                    continue;
                }
                let StorageType::Array { element, len: None } = &dyn_array_field.ty else {
                    continue;
                };
                let element_slots = element.slot_size().div_ceil(32);
                let index = offset_usize / element_slots;
                if index >= 10_000_000 {
                    continue;
                }
                return Some(element.as_ref());
            }
        }
        None
    }

    /// Resolve all packed variables that changed within a storage slot.
    ///
    /// Returns a list of [`StorageChangeInfo`] for every variable whose
    /// extracted value differs between `old_value` and `new_value`.
    pub fn resolve_storage_changes(
        &self,
        contract_name: &str,
        slot: &U256,
        old_value: U256,
        new_value: U256,
        _mapping_slots: Option<&MappingSlots>,
    ) -> Vec<StorageChangeInfo<'_>> {
        let mut changes = Vec::new();
        if let Some(map) = self.storage_names.get(contract_name)
            && let Some(entries) = map.get(slot)
        {
            for entry in entries {
                let old_extracted = if entry.offset == 0 && entry.bytes >= 32 {
                    old_value
                } else {
                    let shifted = old_value >> (entry.offset * 8);
                    let mask = (U256::from(1) << (entry.bytes * 8)) - U256::from(1);
                    shifted & mask
                };
                let new_extracted = if entry.offset == 0 && entry.bytes >= 32 {
                    new_value
                } else {
                    let shifted = new_value >> (entry.offset * 8);
                    let mask = (U256::from(1) << (entry.bytes * 8)) - U256::from(1);
                    shifted & mask
                };
                if old_extracted != new_extracted {
                    let name = match entry.ty {
                        StorageType::Array { len: Some(_), .. } => {
                            format!("{}[0]", entry.name)
                        }
                        StorageType::Array { len: None, .. } => {
                            format!("{}.length", entry.name)
                        }
                        _ => {
                            // checkrs: allow(clone_in_loops)
                            entry.name.clone()
                        }
                    };
                    changes.push(StorageChangeInfo {
                        name,
                        ty: &entry.ty,
                        offset: entry.offset,
                        bytes: entry.bytes,
                    });
                }
            }
        }
        changes
    }
}

/// Walk a [`solc::ast::SourceUnit`] tree to collect all public/external
/// [`FunctionDefinition`]s keyed by their 4-byte selector.
fn collect_ast_functions(
    ast: &solc::ast::SourceUnit,
    out: &mut HashMap<[u8; 4], FunctionDefinition>,
) {
    for node in &ast.nodes {
        if let SourceUnitNode::ContractDefinition(def) = node {
            collect_contract_functions(def, out);
        }
    }
}

fn collect_contract_functions(
    def: &solc::ast::ContractDefinition,
    out: &mut HashMap<[u8; 4], FunctionDefinition>,
) {
    for node in &def.nodes {
        if let ContractDefinitionNode::FunctionDefinition(func) = node
            && let Some(ref selector_str) = func.function_selector
        {
            let selector_str = selector_str.strip_prefix("0x").unwrap_or(selector_str);
            if let Ok(selector_bytes) = hex::decode(selector_str)
                && selector_bytes.len() == 4
            {
                let mut key = [0u8; 4];
                key.copy_from_slice(&selector_bytes);
                // checkrs: allow(clone_in_loops)
                out.entry(key).or_insert_with(|| func.clone());
            }
        }
    }
}

/// Walk a [`solc::ast::SourceUnit`] tree to collect all struct member fields
/// keyed by AST node ID.
fn collect_struct_defs(
    ast: &solc::ast::SourceUnit,
    out: &mut HashMap<i64, Vec<solc::ast::VariableDeclaration>>,
) {
    for node in &ast.nodes {
        if let SourceUnitNode::ContractDefinition(def) = node {
            collect_contract_structs(def, out);
        }
    }
}

fn collect_contract_structs(
    def: &solc::ast::ContractDefinition,
    out: &mut HashMap<i64, Vec<solc::ast::VariableDeclaration>>,
) {
    for node in &def.nodes {
        if let ContractDefinitionNode::StructDefinition(s) = node {
            // checkrs: allow(clone_in_loops)
            out.entry(s.id).or_insert_with(|| s.members.clone());
        }
    }
}

/// Convert an AST type name to a [`DynSolType`] for ABI decoding.
///
/// * `storage_location` indicates whether the parameter is `storage`,
///   `memory`, or `calldata`. Storage pointers are encoded as `uint256`
///   (the storage slot); memory/calldata structs are decoded as tuples.
/// * `struct_index` maps AST node IDs to struct member definitions
///   for resolving [`solc::ast::UserDefinedTypeName`] references.
fn ast_type_to_dyn_sol_type(
    ty: &solc::ast::TypeName,
    storage_location: &StorageLocation,
    struct_index: &HashMap<i64, Vec<solc::ast::VariableDeclaration>>,
) -> DynSolType {
    let is_storage = matches!(storage_location, StorageLocation::Storage);
    match ty {
        solc::ast::TypeName::ElementaryTypeName(elem) => elementary_to_dyn_sol_type(&elem.name),
        solc::ast::TypeName::Mapping(_) => DynSolType::Uint(256),
        solc::ast::TypeName::UserDefinedTypeName(udt) => {
            if is_storage {
                DynSolType::Uint(256)
            } else if let Some(ref_id) = udt.referenced_declaration
                && let Some(fields) = struct_index.get(&ref_id)
            {
                let field_types: Vec<DynSolType> = fields
                    .iter()
                    .map(|v| {
                        ast_type_to_dyn_sol_type(&v.type_name, &v.storage_location, struct_index)
                    })
                    .collect();
                DynSolType::Tuple(field_types)
            } else {
                DynSolType::Bytes
            }
        }
        solc::ast::TypeName::ArrayTypeName(arr) => {
            if is_storage {
                DynSolType::Uint(256)
            } else if let Some(_length) = &arr.length {
                // Fixed-size arrays: fallback to bytes (extracting the
                // literal length from the AST expression is complex).
                DynSolType::Bytes
            } else {
                // Dynamic arrays: use array type with inner element type.
                let inner =
                    ast_type_to_dyn_sol_type(&arr.base_type, storage_location, struct_index);
                DynSolType::Array(Box::new(inner))
            }
        }
        solc::ast::TypeName::FunctionTypeName(_) => DynSolType::Bytes,
    }
}

/// Map a Solidity [`ElementaryType`] to a [`DynSolType`].
fn elementary_to_dyn_sol_type(ty: &ElementaryType) -> DynSolType {
    match ty {
        ElementaryType::Uint(bits) => DynSolType::Uint(*bits as usize),
        ElementaryType::Int(bits) => DynSolType::Int(*bits as usize),
        ElementaryType::Address | ElementaryType::Payable => DynSolType::Address,
        ElementaryType::Bool => DynSolType::Bool,
        ElementaryType::String => DynSolType::String,
        ElementaryType::Bytes => DynSolType::Bytes,
        ElementaryType::FixedBytes(size) => DynSolType::FixedBytes(*size as usize),
        ElementaryType::Ufixed(_, _) | ElementaryType::Fixed(_, _) => DynSolType::Uint(256),
    }
}

/// Decode a library call using the AST [`FunctionDefinition`] and struct index.
fn decode_ast_call_values<'a>(
    func: &'a FunctionDefinition,
    data: &Bytes,
    struct_index: &HashMap<i64, Vec<solc::ast::VariableDeclaration>>,
    labels: &HashMap<Address, String>,
) -> (&'a str, Option<Vec<DecodedValue>>) {
    let name = func.name.as_str();
    let args = if data.len() <= 4 {
        Some(Vec::new())
    } else {
        let types: Vec<DynSolType> = func
            .parameters
            .parameters
            .iter()
            .map(|p| ast_type_to_dyn_sol_type(&p.type_name, &p.storage_location, struct_index))
            .collect();
        if types.is_empty() {
            Some(Vec::new())
        } else {
            match DynSolType::Tuple(types.clone()).abi_decode_params(&data[4..]) {
                Ok(DynSolValue::Tuple(values)) => {
                    Some(decode_inferred_values(&values, &types, labels))
                }
                Ok(other) => Some(decode_inferred_values(&[other], &types, labels)),
                Err(_) => None,
            }
        }
    };
    (name, args)
}

impl TraceContext {
    /// Decode a function call into its name and structured parameters.
    pub fn decode_call_values(
        &self,
        data: &Bytes,
        evmole: Option<&Evmole>,
    ) -> (Option<String>, Option<Vec<DecodedValue>>) {
        // 1. Resolve the function selector against the registered ABIs.
        if data.len() < 4 {
            return (None, Some(Vec::new()));
        }
        let sel: [u8; 4] = data[..4].try_into().unwrap_or_default();
        let func = self
            .abis
            .iter()
            .find_map(|abi| abi.function_by_selector(FixedBytes::new(sel)));
        if let Some(func) = func {
            let types: Vec<DynSolType> = func
                .inputs
                .iter()
                .filter_map(|p| DynSolType::parse(&p.selector_type()).ok())
                .collect();
            let args = match DynSolType::Tuple(types).abi_decode_params(&data[4..]) {
                Ok(DynSolValue::Tuple(values)) => {
                    Some(decode_params(&values, &func.inputs, &self.labels))
                }
                Ok(other) => Some(decode_params(&[other], &func.inputs, &self.labels)),
                Err(_) => None,
            };
            return (Some(func.name.clone()), args);
        }

        // 2. Fall back to AST functions for library internal calls.
        if let Some(func) = self.ast_functions.get(&sel) {
            let (name, args) =
                decode_ast_call_values(func, data, &self.struct_field_index, &self.labels);
            return (Some(name.to_owned()), args);
        }

        // 3. Fall back to inferred argument types from evmole.
        if let Some(types) = evmole.and_then(|extracted| extracted.arguments(&sel))
            && let Ok(DynSolValue::Tuple(values)) =
                DynSolType::Tuple(types.to_vec()).abi_decode_params(&data[4..])
        {
            return (
                None,
                Some(decode_inferred_values(&values, types, &self.labels)),
            );
        }
        (None, None)
    }

    /// Decode a function return into structured ABI outputs.
    pub fn decode_return_values(&self, input: &Bytes, output: &Bytes) -> Option<Vec<DecodedValue>> {
        // 1. Require a selector and non-empty return data.
        if input.len() < 4 || output.is_empty() {
            return None;
        }
        let sel: [u8; 4] = input[..4].try_into().unwrap_or_default();

        // 2. Decode the outputs using the ABI entry for the selector.
        for abi in &self.abis {
            if let Some(func) = abi.function_by_selector(FixedBytes::new(sel)) {
                if func.outputs.is_empty() {
                    return Some(Vec::new());
                }
                let types: Vec<DynSolType> = func
                    .outputs
                    .iter()
                    .filter_map(|p| DynSolType::parse(&p.selector_type()).ok())
                    .collect();
                if types.is_empty() {
                    return None;
                }
                return match DynSolType::Tuple(types).abi_decode_params(output) {
                    Ok(DynSolValue::Tuple(values)) => {
                        Some(decode_params(&values, &func.outputs, &self.labels))
                    }
                    Ok(other) => Some(decode_params(&[other], &func.outputs, &self.labels)),
                    Err(_) => None,
                };
            }
        }
        None
    }

    /// Decode an event log into its name and structured parameters.
    pub fn decode_event_values(
        &self,
        log: &revm::primitives::Log,
    ) -> (Option<String>, Option<Vec<DecodedValue>>) {
        // 1. Require a topic0 to identify the event.
        let topics = log.data.topics();
        let Some(topic_0) = topics.first().copied() else {
            return (None, None);
        };

        // 2. Match the event selector against the registered ABIs.
        for abi in &self.abis {
            for event in abi.events() {
                if event.selector() != topic_0 {
                    continue;
                }
                // checkrs: allow(clone_in_loops)
                let name = event.name.clone();
                let indexed: Vec<DynSolType> = event
                    .inputs
                    .iter()
                    .filter(|p| p.indexed)
                    .filter_map(|p| DynSolType::parse(&p.selector_type()).ok())
                    .collect();
                let body: Vec<DynSolType> = event
                    .inputs
                    .iter()
                    .filter(|p| !p.indexed)
                    .filter_map(|p| DynSolType::parse(&p.selector_type()).ok())
                    .collect();
                let Some(dyn_event) =
                    DynSolEvent::new(Some(topic_0), indexed, DynSolType::Tuple(body))
                else {
                    return (Some(name), None);
                };

                // 3. Reassemble indexed and body params in declaration order.
                let Ok(decoded) = dyn_event.decode_log_data(&log.data) else {
                    return (Some(name), None);
                };
                let mut args = Vec::new();
                let mut indexed_idx = 0;
                let mut body_idx = 0;
                for param in &event.inputs {
                    let value = if param.indexed {
                        let value = decoded.indexed.get(indexed_idx);
                        indexed_idx += 1;
                        value
                    } else {
                        let value = decoded.body.get(body_idx);
                        body_idx += 1;
                        value
                    };
                    if let Some(value) = value {
                        args.push(DecodedValue {
                            name: (!param.name().is_empty())
                                .then(|| String::from(param.name.as_str())),
                            ty: param.selector_type().into_owned(),
                            value: json_abi_value(value, param, &self.labels),
                        });
                    }
                }
                return (Some(name), Some(args));
            }
        }
        (None, None)
    }

    /// Decode a `Log(...)` cheatcode event into its message and typed value.
    pub fn decode_log_event_value(&self, log: &revm::primitives::Log) -> Option<DecodedLogEvent> {
        // 1. Match the event topic against known cheatcode log signatures.
        let topics = log.data.topics();
        let topic0 = topics.first().copied()?;
        let data = log.data.data.as_ref();

        const LOG_STRING: B256 =
            b256!("0xcf34ef537ac33ee1ac626ca1587a0a7e8e51561e5514f8cb36afa1c5102b3bab");
        const LOG_STRING_STRING: B256 =
            b256!("0x821f337ab34a905a52ea2a22aa6b9ef872196a034e37c2bc08d88e21d8cece09");
        const LOG_STRING_UINT256: B256 =
            b256!("0xdd970dd9b5bfe707922155b058a407655cb18288b807e2216442bca8ad83d6b5");
        const LOG_STRING_ADDRESS: B256 =
            b256!("0x1dfffa052d4a63bd70f14b863e128979d1c59e3589a0a3beb2633a120047042d");
        const LOG_STRING_BYTES: B256 =
            b256!("0x381e6feca73f11fec6ca464f9d2a06ae1bb0ee33a55355e128d2d3aca53cc5f4");
        const LOG_STRING_BOOL: B256 =
            b256!("0x52dd9d08c343f72c69027ade2a075f6242dba2eeca3a3c61bfd8d00d32f6bd20");

        // 2. Decode a single message or a message plus a typed value.
        if topic0 == LOG_STRING {
            let Ok(DynSolValue::String(message)) = DynSolType::String.abi_decode(data) else {
                return None;
            };
            return Some(DecodedLogEvent {
                message,
                value: None,
            });
        }
        let (ty, ty_name) = match topic0 {
            t if t == LOG_STRING_STRING => (
                DynSolType::Tuple(vec![DynSolType::String, DynSolType::String]),
                "string",
            ),
            t if t == LOG_STRING_UINT256 => (
                DynSolType::Tuple(vec![DynSolType::String, DynSolType::Uint(256)]),
                "uint256",
            ),
            t if t == LOG_STRING_ADDRESS => (
                DynSolType::Tuple(vec![DynSolType::String, DynSolType::Address]),
                "address",
            ),
            t if t == LOG_STRING_BYTES => (
                DynSolType::Tuple(vec![DynSolType::String, DynSolType::Bytes]),
                "bytes",
            ),
            t if t == LOG_STRING_BOOL => (
                DynSolType::Tuple(vec![DynSolType::String, DynSolType::Bool]),
                "bool",
            ),
            _ => return None,
        };
        let Ok(DynSolValue::Tuple(values)) = ty.abi_decode_sequence(data) else {
            return None;
        };
        if values.len() != 2 {
            return None;
        }
        let DynSolValue::String(message) = &values[0] else {
            return None;
        };
        Some(DecodedLogEvent {
            message: message.clone(),
            value: Some(DecodedValue {
                name: None,
                ty: ty_name.into(),
                value: json_value(&values[1], &self.labels),
            }),
        })
    }

    /// Decode revert data into a structured reason.
    pub fn decode_revert_value(&self, data: &Bytes) -> DecodedRevert {
        // 1. Treat empty return data as a plain revert.
        if data.is_empty() {
            return DecodedRevert::Empty;
        }
        let sel: [u8; 4] = data[..4].try_into().unwrap_or_default();

        // 2. Decode standard Error(string) and Panic(uint256) reverts.
        if sel == [0x08, 0xc3, 0x79, 0xa0]
            && let Ok(revert) = alloy_sol_types::Revert::abi_decode(data)
        {
            return DecodedRevert::Error {
                message: revert.reason,
            };
        }
        if sel == [0x4e, 0x48, 0x7b, 0x71]
            && let Ok(panic) = alloy_sol_types::Panic::abi_decode(data)
        {
            let kind = match panic.kind() {
                Some(alloy_sol_types::PanicKind::Generic) => "generic panic",
                Some(alloy_sol_types::PanicKind::Assert) => "assertion failed",
                Some(alloy_sol_types::PanicKind::UnderOverflow) => "arithmetic overflow/underflow",
                Some(alloy_sol_types::PanicKind::DivisionByZero) => "division by zero",
                Some(alloy_sol_types::PanicKind::EnumConversionError) => "enum conversion error",
                Some(alloy_sol_types::PanicKind::StorageEncodingError) => "storage encoding error",
                Some(alloy_sol_types::PanicKind::EmptyArrayPop) => "empty array pop",
                Some(alloy_sol_types::PanicKind::ArrayOutOfBounds) => "array out of bounds",
                Some(alloy_sol_types::PanicKind::ResourceError) => "resource error",
                Some(alloy_sol_types::PanicKind::InvalidInternalFunction) => {
                    "invalid internal function"
                }
                Some(kind) => kind.as_str(),
                None => "unknown code",
            }
            .to_owned();
            return DecodedRevert::Panic {
                code: format!("{:#x}", panic.code),
                kind,
            };
        }

        // 3. Decode explicit broken invariant reports.
        if sel == [0xc4, 0xb3, 0xd9, 0x8f]
            && let Ok(broken) = BrokenInvariantError::abi_decode(data)
        {
            return DecodedRevert::BrokenInvariant {
                id: broken.id,
                description: broken.description,
            };
        }

        // 4. Decode custom errors from the registered ABIs.
        let error = self.abis.iter().find_map(|abi| {
            abi.errors()
                .find(|error| error.selector().as_slice() == sel)
        });
        if let Some(error) = error {
            let types: Vec<DynSolType> = error
                .inputs
                .iter()
                .filter_map(|p| DynSolType::parse(&p.selector_type()).ok())
                .collect();
            let args = if types.is_empty() {
                Vec::new()
            } else {
                match DynSolType::Tuple(types).abi_decode_params(&data[4..]) {
                    Ok(DynSolValue::Tuple(values)) => {
                        decode_params(&values, &error.inputs, &self.labels)
                    }
                    Ok(other) => decode_params(&[other], &error.inputs, &self.labels),
                    Err(_) => Vec::new(),
                }
            };
            return DecodedRevert::CustomError {
                name: error.name.clone(),
                arguments: args,
            };
        }

        // 5. Preserve undecodable revert bytes as hex.
        DecodedRevert::Unknown {
            data: format!("0x{}", hex::encode(data)),
        }
    }
}

/// Trait abstracting over ABI parameter types so that [`json_abi_value`]
/// can be reused for both function parameters and event parameters.
pub(super) trait FormatParam {
    fn name(&self) -> &str;
    fn selector_type(&self) -> String;
    fn is_struct(&self) -> bool;
    fn internal_type(&self) -> Option<&InternalType>;
    fn components(&self) -> &[Param];
}

impl FormatParam for Param {
    fn name(&self) -> &str {
        Param::name(self)
    }
    fn selector_type(&self) -> String {
        Param::selector_type(self).into_owned()
    }
    fn is_struct(&self) -> bool {
        Param::is_struct(self)
    }
    fn internal_type(&self) -> Option<&InternalType> {
        Param::internal_type(self)
    }
    fn components(&self) -> &[Param] {
        &self.components
    }
}

impl FormatParam for EventParam {
    fn name(&self) -> &str {
        &self.name
    }
    fn selector_type(&self) -> String {
        EventParam::selector_type(self).into_owned()
    }
    fn is_struct(&self) -> bool {
        EventParam::is_struct(self)
    }
    fn internal_type(&self) -> Option<&InternalType> {
        EventParam::internal_type(self)
    }
    fn components(&self) -> &[Param] {
        &self.components
    }
}

/// Convert a decoded ABI value into structured JSON without display formatting.
fn json_value(v: &DynSolValue, labels: &HashMap<Address, String>) -> Value {
    match v {
        DynSolValue::Bool(b) => Value::Bool(*b),
        DynSolValue::Uint(n, _) => Value::String(n.to_string()),
        DynSolValue::Int(n, _) => Value::String(n.to_string()),
        DynSolValue::Address(a) => json!({
            "address": a.to_checksum(None),
            "label": labels.get(a),
        }),
        DynSolValue::String(s) => Value::String(s.clone()),
        DynSolValue::Bytes(b) => Value::String(format!("0x{}", hex::encode(b))),
        DynSolValue::FixedBytes(b, _) => Value::String(format!("0x{}", hex::encode(b.as_slice()))),
        DynSolValue::Array(arr) | DynSolValue::FixedArray(arr) => {
            Value::Array(arr.iter().map(|item| json_value(item, labels)).collect())
        }
        DynSolValue::Tuple(vals) => {
            Value::Array(vals.iter().map(|item| json_value(item, labels)).collect())
        }
        _ => Value::String(format!("{v:?}")),
    }
}

/// Convert a decoded ABI value using parameter metadata for struct field names.
fn json_abi_value(
    v: &DynSolValue,
    param: &impl FormatParam,
    labels: &HashMap<Address, String>,
) -> Value {
    match v {
        DynSolValue::Tuple(vals) if param.is_struct() => {
            let name = param
                .internal_type()
                .and_then(|it| it.as_struct())
                .map(|(_, n)| n.split('[').next().unwrap_or(n))
                .unwrap_or("tuple");
            let fields: serde_json::Map<String, Value> = vals
                .iter()
                .zip(param.components().iter())
                .map(|(item, field)| (field.name().to_owned(), json_abi_value(item, field, labels)))
                .collect();
            json!({ "type": name, "fields": fields })
        }
        DynSolValue::Array(vals) | DynSolValue::FixedArray(vals) => Value::Array(
            vals.iter()
                .map(|item| json_abi_value(item, param, labels))
                .collect(),
        ),
        DynSolValue::Tuple(vals) => Value::Array(
            vals.iter()
                .zip(param.components().iter())
                .map(|(item, field)| json_abi_value(item, field, labels))
                .collect(),
        ),
        _ => json_value(v, labels),
    }
}

/// Pair decoded values with their ABI parameter definitions.
fn decode_params(
    values: &[DynSolValue],
    params: &[impl FormatParam],
    labels: &HashMap<Address, String>,
) -> Vec<DecodedValue> {
    values
        .iter()
        .zip(params.iter())
        .map(|(value, param)| DecodedValue {
            name: (!param.name().is_empty()).then(|| param.name().to_owned()),
            ty: param.selector_type(),
            value: json_abi_value(value, param, labels),
        })
        .collect()
}

/// Pair inferred values with their Solidity types when no ABI is available.
fn decode_inferred_values(
    values: &[DynSolValue],
    types: &[DynSolType],
    labels: &HashMap<Address, String>,
) -> Vec<DecodedValue> {
    values
        .iter()
        .zip(types.iter())
        .map(|(value, ty)| DecodedValue {
            name: None,
            ty: ty.to_string(),
            value: json_value(value, labels),
        })
        .collect()
}

type SolcLinkReferences = HashMap<String, HashMap<String, Vec<solc::LinkReference>>>;

type StorageLayoutResult = (
    HashMap<U256, Vec<StorageEntry>>,
    Vec<ArrayInfo>,
    Vec<MappingInfo>,
);

/// Parse state-variable names, types, array and mapping metadata from solc
/// `storageLayout` output.
fn parse_storage_layout(layout: &solc::StorageLayout) -> Option<StorageLayoutResult> {
    let types = layout.types.as_ref()?;
    let mut names: HashMap<U256, Vec<StorageEntry>> = HashMap::new();
    let mut arrays = Vec::new();
    let mut mappings = Vec::new();
    for entry in &layout.storage {
        let slot = entry.slot.parse::<U256>().ok()?;
        let ty = StorageType::parse(&entry.r#type)?;
        let offset = usize::try_from(entry.offset).ok()?;
        let bytes = types
            .get(&entry.r#type)
            .and_then(|t| t.number_of_bytes.parse::<usize>().ok())
            .unwrap_or(32);
        names.entry(slot).or_default().push(StorageEntry {
            offset,
            // checkrs: allow(clone_in_loops)
            name: entry.label.clone(),
            // checkrs: allow(clone_in_loops)
            ty: ty.clone(),
            bytes,
        });

        // Build array and mapping metadata.
        match &ty {
            StorageType::Array {
                element,
                len: array_len,
            } => {
                let start_slot = if array_len.is_some() {
                    // Fixed array: elements start at the base slot.
                    slot
                } else {
                    // Dynamic array: elements start at keccak256(base_slot).
                    let mut base_bytes = [0u8; 32];
                    base_bytes.copy_from_slice(&slot.to_be_bytes::<32>());
                    U256::from_be_bytes(keccak256(base_bytes).0)
                };

                let element_slots = element_byte_slots(layout, &entry.r#type);
                let struct_fields = parse_struct_fields(layout, &entry.r#type);
                arrays.push(ArrayInfo {
                    // checkrs: allow(clone_in_loops)
                    name: entry.label.clone(),
                    // checkrs: allow(clone_in_loops)
                    element_type: *element.clone(),
                    element_slots,
                    start_slot,
                    len: *array_len,
                    struct_fields,
                });
            }
            StorageType::Mapping => {
                if let Some(type_info) = types.get(&entry.r#type)
                    && type_info.key.is_some()
                {
                    let key_types = resolve_mapping_key_types(layout, &entry.r#type);
                    let value_type = resolve_mapping_value_type(layout, &entry.r#type);
                    let value_storage_type =
                        StorageType::parse(&value_type).unwrap_or(StorageType::Mapping);
                    let value_struct_fields = parse_struct_fields(layout, &value_type);
                    let value_element_slots = element_byte_slots(layout, &value_type);
                    mappings.push(MappingInfo {
                        // checkrs: allow(clone_in_loops)
                        name: entry.label.clone(),
                        base_slot: slot,
                        key_types,
                        value_storage_type,
                        value_struct_fields,
                        value_element_slots,
                    });
                }
            }
            _ => {}
        }
    }
    arrays.sort_by_key(|a| std::cmp::Reverse(a.start_slot));
    Some((names, arrays, mappings)).filter(|(n, _, _)| !n.is_empty())
}

/// Resolve the key type references for a mapping type (including nested mappings).
///
/// Returns the raw `storageLayout` type strings (e.g. `t_address`) so they
/// can be parsed by [`StorageType::parse`].
fn resolve_mapping_key_types(layout: &solc::StorageLayout, type_ref: &str) -> Vec<String> {
    let Some(types) = layout.types.as_ref() else {
        return Vec::new();
    };
    let mut keys = Vec::new();
    let mut current = type_ref;
    while let Some(info) = types.get(current) {
        if info.key.is_none() {
            break;
        }
        if let Some(key) = &info.key {
            // checkrs: allow(clone_in_loops)
            keys.push(key.clone());
        }
        if let Some(value) = &info.value {
            current = value;
        } else {
            break;
        }
    }
    keys
}

/// Resolve the final value type reference for a mapping type (including
/// nested mappings).
///
/// Returns the raw `storageLayout` type string (e.g. `t_uint256`) so it
/// can be parsed by [`StorageType::parse`] and looked up in the `types` map.
fn resolve_mapping_value_type(layout: &solc::StorageLayout, type_ref: &str) -> String {
    let Some(types) = layout.types.as_ref() else {
        return type_ref.to_owned();
    };
    let mut current = type_ref;
    while let Some(info) = types.get(current) {
        if info.key.is_none() {
            return current.into();
        }
        if let Some(value) = &info.value {
            current = value;
        } else {
            return current.into();
        }
    }
    current.into()
}

/// Compute how many 32-byte slots a single array element occupies.
///
/// Looks up the array's `base` type in the `storageLayout` types map and
/// uses the base type's `numberOfBytes`.
fn element_byte_slots(layout: &solc::StorageLayout, array_type_name: &str) -> usize {
    let Some(types) = layout.types.as_ref() else {
        return 1;
    };
    let info = types.get(array_type_name);
    let base_type = info.and_then(|t| t.base.as_ref());
    let bytes = base_type
        .and_then(|base| types.get(base))
        .and_then(|t| t.number_of_bytes.parse::<usize>().ok())
        .or_else(|| info.and_then(|t| t.number_of_bytes.parse::<usize>().ok()))
        .unwrap_or(32);
    bytes.div_ceil(32)
}

/// Parse struct field layout for a struct type, or for the base element type
/// of an array.
///
/// Nested struct members are recursively flattened so that every sub-field
/// appears in the returned list with a dot-separated name
/// (e.g. `data.a`) and an absolute `slot_offset` relative to the top-level
/// struct. This allows [`resolve_storage_name`] to match any field offset
/// without needing to recurse at lookup time.
///
/// Returns `None` if the type is not a struct or if member info is
/// unavailable.
fn parse_struct_fields(layout: &solc::StorageLayout, type_name: &str) -> Option<Vec<StructField>> {
    fn collect_fields(
        layout: &solc::StorageLayout,
        type_name: &str,
        prefix: &str,
        base_offset: usize,
    ) -> Option<Vec<StructField>> {
        let types = layout.types.as_ref()?;
        let info = types.get(type_name)?;
        let members = info.members.as_deref().unwrap_or(&[]);
        if members.is_empty() {
            return Some(Vec::new());
        }
        let mut fields = Vec::new();
        for member in members {
            let slot_offset = member.slot.parse::<usize>().ok()?;
            let ty = StorageType::parse(&member.r#type)?;
            let bytes = types
                .get(&member.r#type)
                .and_then(|t| t.number_of_bytes.parse::<usize>().ok())
                .unwrap_or(32);
            let abs_offset = base_offset + slot_offset;
            let name = if prefix.is_empty() {
                // checkrs: allow(clone_in_loops)
                member.label.clone()
            } else {
                format!("{}.{}", prefix, member.label)
            };
            // If the member is itself a struct, recursively flatten its
            // sub-fields so that offsets beyond the struct's base slot can
            // be matched to human-readable names.
            if ty == StorageType::Struct
                && let Some(sub_fields) = collect_fields(layout, &member.r#type, &name, abs_offset)
            {
                fields.extend(sub_fields);
            } else {
                fields.push(StructField {
                    name,
                    slot_offset: abs_offset,
                    ty,
                    bytes,
                });
            }
        }
        Some(fields)
    }

    let types = layout.types.as_ref()?;
    let info = types.get(type_name)?;
    // For array types, look up the base element type; for struct types use
    // the type itself.
    let struct_type_name = info.base.as_deref().unwrap_or(type_name);
    let struct_info = types.get(struct_type_name)?;
    if struct_info
        .members
        .as_ref()
        .is_none_or(|members| members.is_empty())
    {
        return None;
    }
    collect_fields(layout, struct_type_name, "", 0)
}

/// Collect all link-reference positions from a solc link-references map.
fn collect_link_positions(link_refs: &SolcLinkReferences) -> Vec<(usize, usize)> {
    let mut out = Vec::new();
    for libs in link_refs.values() {
        for refs in libs.values() {
            for r in refs {
                out.push((r.start, r.length));
            }
        }
    }
    out
}

/// Zero out the bytes at the given positions in a mutable buffer.
fn zero_out_positions(buf: &mut [u8], positions: &[(usize, usize)]) {
    for (start, len) in positions {
        for i in *start..*start + *len {
            if i < buf.len() {
                buf[i] = 0;
            }
        }
    }
}

/// Parse a bytecode object string, replacing library placeholders at the
/// given link-reference positions with zero bytes.
fn parse_bytecode_with_placeholders(object: &str, link_refs: &SolcLinkReferences) -> Vec<u8> {
    let hex = object.strip_prefix("0x").unwrap_or(object);

    let mut hex_positions = Vec::new();
    for libs in link_refs.values() {
        for refs in libs.values() {
            for r in refs {
                hex_positions.push((r.start * 2, r.length * 2));
            }
        }
    }
    hex_positions.sort_by_key(|(start, _)| *start);

    let mut cleaned = String::new();
    let mut last_end = 0;
    for (start, len) in hex_positions {
        cleaned.push_str(&hex[last_end..start]);
        cleaned.push_str(&"00".repeat(len / 2));
        last_end = start + len;
    }
    cleaned.push_str(&hex[last_end..]);

    hex::decode(cleaned).unwrap_or_default()
}

impl From<&SolcOutput> for TraceContext {
    fn from(solc_output: &SolcOutput) -> Self {
        Self::from_solc_output(&solc_output.output)
    }
}

/// Index one bytecode object for later hash matching.
///
/// Library runtime code starts with `PUSH20 <address>`. That address is filled
/// in at deploy time, so it is masked out. Initcode does not carry that prefix,
/// so `is_library` must be false for it.
fn bytecode_entry(
    name: &str,
    bytecode: Option<&Bytecode>,
    is_library: bool,
) -> Option<BytecodeEntry> {
    // 1. Parse the bytecode object, replacing library placeholders with zeros.
    let bytecode = bytecode?;
    let link_refs = bytecode.link_references.clone().unwrap_or_default();
    let object = bytecode.object.as_deref().unwrap_or("");
    let code = parse_bytecode_with_placeholders(object, &link_refs);
    if code.is_empty() {
        return None;
    }

    // 2. Collect positions that differ between unlinked and deployed code.
    let mut positions = collect_link_positions(&link_refs);
    if let Some(immutables) = bytecode.immutable_references.as_ref() {
        for refs in immutables.values() {
            for r in refs {
                positions.push((r.start, r.length));
            }
        }
    }

    // 3. Mask the library PUSH20 address on runtime bytecode only.
    if is_library && code.first() == Some(&0x73) {
        positions.push((1, 20));
    }

    // 4. Hash the masked bytes so linked and unlinked copies match.
    let mut masked = code;
    zero_out_positions(&mut masked, &positions);
    Some(BytecodeEntry {
        name: name.to_owned(),
        base_hash: keccak256(&masked),
        positions,
    })
}

/// Find the named contract definition in a source AST.
fn contract_definition<'a>(ast: &'a SourceUnit, name: &str) -> Option<&'a ContractDefinition> {
    ast.nodes.iter().find_map(|node| match node {
        SourceUnitNode::ContractDefinition(def) if def.name == name => Some(def),
        _ => None,
    })
}

/// Convert a solc ABI into [`JsonAbi`].
///
/// The two type families share their serialized layouts, so a JSON round trip
/// preserves every field without hand-written conversions. Returns the default
/// value when the round trip fails.
fn retype<T: serde::Serialize, U: DeserializeOwned + Default>(value: &T) -> U {
    let json = serde_json::to_value(value).unwrap_or_default();
    serde_json::from_value(json).unwrap_or_default()
}

#[cfg(test)]
mod tests {

    use alloy_primitives::{Address, B256, U256, keccak256};
    use revm::primitives::{Bytes, Log, LogData};
    use serde_json::json;

    use crate::cli::HarnessId;
    use crate::compilers::solc::{Solc, SolcOutput};
    use crate::evm::cheatcode::VM_ADDRESS;

    use super::{DecodedValue, TraceContext};

    fn compile_fixture(root: &str, target: &str) -> SolcOutput {
        let id = HarnessId::try_from(target).unwrap();
        let tmp = tempfile::tempdir().unwrap();
        Solc::new()
            .with_version("0.8.36")
            .with_root(root)
            .with_target(&id.path)
            .with_name(&id.name)
            .with_out(tmp.path().join("out"))
            .compile()
            .unwrap()
    }

    fn compile_linked_counter() -> SolcOutput {
        compile_fixture(
            "fixtures/evm/trace-context",
            "LinkedCounter.sol:LinkedCounter",
        )
    }

    fn deployed_object(output: &SolcOutput) -> String {
        output
            .contract()
            .unwrap()
            .evm
            .as_ref()
            .unwrap()
            .deployed_bytecode
            .as_ref()
            .unwrap()
            .object
            .clone()
            .unwrap()
    }

    /// Replace the MathLib placeholder with a dummy address, as a linker would.
    fn link_dummy(object: &str) -> Bytes {
        let hash = keccak256("MathLib.sol:MathLib".as_bytes());
        let placeholder = format!("__${}$__", &alloy_primitives::hex::encode(hash)[..34]);
        let linked = object.replace(&placeholder, &"ab".repeat(20));
        let cleaned = linked.trim_start_matches("0x");
        Bytes::from(hex::decode(cleaned).unwrap())
    }

    #[test]
    fn linked_bytecode_matches_unlinked_artifact() {
        let solc_output = compile_linked_counter();
        let ctx = TraceContext::from(&solc_output);

        let runtime = link_dummy(&deployed_object(&solc_output));
        assert!(
            !runtime.is_empty(),
            "runtime bytecode must not be empty after linking"
        );

        let name = ctx.resolve_by_bytecode(&runtime);
        assert_eq!(
            name,
            Some("LinkedCounter"),
            "linked runtime must match unlinked solc bytecode"
        );
    }

    #[test]
    fn unknown_bytecode_returns_none() {
        let ctx = TraceContext::from(&compile_linked_counter());

        let unknown = Bytes::from(vec![0xde, 0xad, 0xbe, 0xef]);
        assert_eq!(
            ctx.resolve_by_bytecode(&unknown),
            None,
            "unknown bytecode must not match"
        );
    }

    #[test]
    fn vm_address_is_labeled_by_default() {
        let ctx = TraceContext::new();
        assert_eq!(ctx.get_label(&VM_ADDRESS), Some("RipfuzzVM"));

        let ctx = TraceContext::from(&compile_linked_counter());
        assert_eq!(ctx.get_label(&VM_ADDRESS), Some("RipfuzzVM"));
    }

    /// An event not declared in any project artifact must still decode when
    /// it is a standard ERC20 event (the fallback common-events set).
    #[test]
    fn common_events_decode_undeclared_transfer() {
        let ctx = TraceContext::new();

        let topic0 = keccak256("Transfer(address,address,uint256)");
        let from = Address::repeat_byte(0x11);
        let to = Address::repeat_byte(0x22);
        let mut from_topic = [0u8; 32];
        from_topic[12..].copy_from_slice(from.as_slice());
        let mut to_topic = [0u8; 32];
        to_topic[12..].copy_from_slice(to.as_slice());
        let data = U256::from(1000).to_be_bytes::<32>();
        let log = Log {
            address: Address::ZERO,
            data: LogData::new(
                vec![topic0, B256::from(from_topic), B256::from(to_topic)],
                Bytes::from(data.to_vec()),
            )
            .unwrap(),
        };
        let (name, args) = ctx.decode_event_values(&log);
        assert_eq!(name.as_deref(), Some("Transfer"));
        assert_eq!(
            args,
            Some(vec![
                DecodedValue {
                    name: Some("from".into()),
                    ty: "address".into(),
                    value: json!({
                        "address": from.to_checksum(None),
                        "label": null,
                    }),
                },
                DecodedValue {
                    name: Some("to".into()),
                    ty: "address".into(),
                    value: json!({
                        "address": to.to_checksum(None),
                        "label": null,
                    }),
                },
                DecodedValue {
                    name: Some("value".into()),
                    ty: "uint256".into(),
                    value: json!("1000"),
                },
            ])
        );
    }

    /// An event outside the common set stays raw when no artifact declares it.
    #[test]
    fn unknown_event_stays_raw() {
        let ctx = TraceContext::new();

        let log = Log {
            address: Address::ZERO,
            data: LogData::new(vec![keccak256("Mystery(uint256)")], Bytes::from(vec![0x42]))
                .unwrap(),
        };

        let (name, args) = ctx.decode_event_values(&log);
        assert_eq!(name, None);
        assert_eq!(args, None);
    }
}
