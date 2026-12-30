//! Raw call trace types for the EVM chain.

use std::collections::HashMap;
use std::fmt;

use alloy_dyn_abi::{DynSolType, DynSolValue};
use alloy_primitives::{B256, I256, U256, keccak256};
use revm::interpreter::CallScheme;
use revm::primitives::{Address, Bytes, Log};
use serde_json::Value;

pub use context::{DecodedLogEvent, DecodedRevert, DecodedValue, StorageChangeInfo, TraceContext};
pub use data::{
    AddressLabel, CallContext, CallData, CallKind, CallResult, CreatedContract, EventData,
    StorageChangeData, TraceData, TraceDataDisplay,
};
pub use evmole::Evmole;
pub use inspector::Inspector;
pub use writer::{ExecutionTraceWriter, TraceFiles};

use crate::evm::cheatcode::VM_ADDRESS;

mod common_events;
mod context;
mod data;
mod evmole;
mod inspector;
mod writer;

/// A single storage change recorded during a frame's execution.
#[derive(Debug, Clone)]
pub struct StorageChange {
    pub slot: U256,
    pub old_value: U256,
    pub new_value: U256,
}

/// Format a storage value according to its Solidity type.
/// A strongly typed Solidity storage type derived from the `storageLayout` output.
#[derive(Debug, Clone, PartialEq)]
pub enum StorageType {
    Bool,
    Uint(usize),
    Int(usize),
    Address,
    FixedBytes(usize),
    DynamicBytes,
    String,
    Array {
        element: Box<StorageType>,
        len: Option<usize>,
    },
    Mapping,
    Struct,
}

/// Find the index of the matching closing parenthesis for the first
/// opening parenthesis in `s`, accounting for nested pairs.
fn find_matching_paren(s: &str) -> Option<usize> {
    let mut depth = 1;
    for (i, c) in s.char_indices() {
        match c {
            '(' => depth += 1,
            ')' => {
                depth -= 1;
                if depth == 0 {
                    return Some(i);
                }
            }
            _ => {}
        }
    }
    None
}

impl StorageType {
    /// Parse a `storageLayout` type string into a strongly typed [`StorageType`].
    pub fn parse(type_name: &str) -> Option<Self> {
        let t = type_name;
        if t == "t_bool" {
            return Some(Self::Bool);
        }
        if t == "t_address" {
            return Some(Self::Address);
        }
        if t == "t_bytes_storage" {
            return Some(Self::DynamicBytes);
        }
        if t == "t_string_storage" {
            return Some(Self::String);
        }
        if let Some(bits) = t.strip_prefix("t_uint") {
            let bits = bits.parse::<usize>().ok()?;
            return Some(Self::Uint(bits));
        }
        if let Some(bits) = t.strip_prefix("t_int") {
            let bits = bits.parse::<usize>().ok()?;
            return Some(Self::Int(bits));
        }
        if let Some(sz) = t.strip_prefix("t_bytes") {
            let sz = sz.parse::<usize>().ok()?;
            return Some(Self::FixedBytes(sz));
        }
        if t.starts_with("t_array(") {
            let inner = t.strip_prefix("t_array(")?;
            let end = find_matching_paren(inner)?;
            let element = Self::parse(&inner[..end])?;
            let rest = &inner[end + 1..];
            let len = if rest.starts_with("dyn_") {
                None
            } else {
                let n = rest.split('_').next()?;
                Some(n.parse::<usize>().ok()?)
            };
            return Some(Self::Array {
                element: Box::new(element),
                len,
            });
        }
        if t.starts_with("t_mapping(") {
            return Some(Self::Mapping);
        }
        if t.starts_with("t_struct(") {
            return Some(Self::Struct);
        }
        if t.starts_with("t_contract(") {
            return Some(Self::Address);
        }
        None
    }

    /// Return the byte size of a single value of this type.
    pub fn slot_size(&self) -> usize {
        match self {
            Self::Bool => 1,
            Self::Uint(bits) => bits / 8,
            Self::Int(bits) => bits / 8,
            Self::Address => 20,
            Self::FixedBytes(sz) => *sz,
            Self::DynamicBytes
            | Self::String
            | Self::Array { .. }
            | Self::Mapping
            | Self::Struct => 32,
        }
    }

    /// Extract the bytes belonging to one packed variable from a slot word.
    fn extract_slice(value: U256, offset: usize, bytes: usize) -> U256 {
        if offset == 0 && bytes >= 32 {
            return value;
        }
        let shifted = value >> (offset * 8);
        let mask = (U256::from(1) << (bytes * 8)) - U256::from(1);
        shifted & mask
    }

    /// Solidity type name used for structured JSON and log rendering.
    pub fn type_name(&self) -> String {
        match self {
            Self::Bool => "bool".into(),
            Self::Uint(bits) => format!("uint{bits}"),
            Self::Int(bits) => format!("int{bits}"),
            Self::Address => "address".into(),
            Self::FixedBytes(size) => format!("bytes{size}"),
            Self::DynamicBytes => "bytes".into(),
            Self::String => "string".into(),
            Self::Array { element, len } => {
                let suffix = len.map(|n| n.to_string()).unwrap_or_default();
                format!("{}[{suffix}]", element.type_name())
            }
            Self::Mapping | Self::Struct => "tuple".into(),
        }
    }

    /// Decode one raw storage slot value into a structured JSON value.
    ///
    /// `offset` is the byte offset within the 32-byte word, and `bytes` is the
    /// number of bytes this variable occupies, so that packed storage slots are
    /// decoded correctly. Large integers stay decimal strings.
    pub fn decode_value(&self, value: U256, offset: usize, bytes: usize) -> Value {
        let extracted = Self::extract_slice(value, offset, bytes);
        match self {
            Self::Bool => Value::Bool(!extracted.is_zero()),
            Self::Address => {
                let bytes = extracted.to_be_bytes::<32>();
                Value::String(Address::from_slice(&bytes[12..]).to_checksum(None))
            }
            Self::FixedBytes(_) | Self::DynamicBytes => Value::String(Self::trimmed_hex(extracted)),
            Self::String => {
                let bytes = value.to_be_bytes::<32>();
                let low_byte = bytes[31];
                if low_byte & 1 == 0 {
                    let len = (low_byte / 2) as usize;
                    if len == 0 {
                        return Value::String(String::new());
                    }
                    if let Ok(s) = std::str::from_utf8(&bytes[..len]) {
                        return Value::String(s.to_owned());
                    }
                }
                Value::String(Self::trimmed_hex(U256::from_be_bytes(bytes)))
            }
            Self::Int(bits) => {
                let bits = *bits;
                let signed = if bits < 256 {
                    let mask = U256::from(1).wrapping_shl(bits);
                    let half = U256::from(1).wrapping_shl(bits - 1);
                    if extracted >= half {
                        -(I256::from_raw(mask - extracted))
                    } else {
                        I256::from_raw(extracted)
                    }
                } else {
                    I256::from_raw(extracted)
                };
                Value::String(signed.to_string())
            }
            Self::Uint(_) | Self::Array { .. } | Self::Mapping | Self::Struct => {
                Value::String(extracted.to_string())
            }
        }
    }

    /// Render one raw storage slot value as display text.
    pub fn format_value(&self, value: U256, offset: usize, bytes: usize) -> String {
        match self.decode_value(value, offset, bytes) {
            Value::Bool(flag) => flag.to_string(),
            Value::String(text) if matches!(self, Self::String) && !text.starts_with("0x") => {
                format!("\"{text}\"")
            }
            Value::String(text) => text,
            other => other.to_string(),
        }
    }

    /// Render a 32-byte word as trimmed `0x` prefixed hex.
    fn trimmed_hex(value: U256) -> String {
        let hex_str = hex::encode(value.to_be_bytes::<32>());
        let trimmed = hex_str.trim_start_matches('0');
        if trimmed.is_empty() {
            "0x00".into()
        } else {
            format!("0x{trimmed}")
        }
    }
}

/// Recorded mapping slots for a single contract address.
///
/// Tracks `keccak256(key || base_slot)` results observed during execution
/// so that hashed mapping slots can be resolved back to human-readable
/// `mapping[key]` labels. Also tracks 32-byte `keccak256` results for
/// dynamic array data area starts.
#[derive(Clone, Debug, Default)]
pub struct MappingSlots {
    /// slot -> parent slot
    parent_slots: HashMap<alloy_primitives::B256, alloy_primitives::B256>,
    /// slot -> key
    keys: HashMap<alloy_primitives::B256, alloy_primitives::B256>,
    /// keccak256 result -> (key, parent)
    seen_sha3: HashMap<alloy_primitives::B256, (alloy_primitives::B256, alloy_primitives::B256)>,
    /// keccak256 results from 32-byte inputs, representing dynamic array
    /// data area starts. Maps: data_start -> parent slot (where length is).
    array_starts: HashMap<alloy_primitives::B256, alloy_primitives::B256>,
}

impl MappingSlots {
    /// Record a `keccak256(key || parent)` operation with 64-byte input.
    pub fn record_sha3(
        &mut self,
        result: alloy_primitives::B256,
        key: alloy_primitives::B256,
        parent: alloy_primitives::B256,
    ) {
        self.seen_sha3.insert(result, (key, parent));
    }

    /// Record a dynamic array data area start: `keccak256(parent_slot)`
    /// where `parent_slot` is the storage slot holding the array length.
    /// This is called for 32-byte KECCAK256 inputs.
    pub fn record_array_start(
        &mut self,
        result: alloy_primitives::B256,
        parent: alloy_primitives::B256,
    ) {
        self.array_starts.insert(result, parent);
    }

    /// Try to register a mapping slot. Returns `true` if the slot was
    /// recognised as a mapping entry.
    pub fn insert(&mut self, slot: alloy_primitives::B256) -> bool {
        let Some((key, parent)) = self.seen_sha3.get(&slot).copied() else {
            return false;
        };
        if self.keys.contains_key(&slot) {
            return false;
        }
        self.keys.insert(slot, key);
        self.parent_slots.insert(slot, parent);
        self.insert(parent);
        true
    }

    /// Try to register a mapping slot that is the base of a nearby storage
    /// access. This is needed for struct-valued mappings where the first field
    /// is never touched, so the exact base slot never appears in an `SSTORE`.
    pub fn insert_nearby(&mut self, slot: alloy_primitives::B256) -> bool {
        if self.insert(slot) {
            return true;
        }
        let slot_u256 = U256::from_be_bytes(slot.0);
        for (known_slot, (key, parent)) in &self.seen_sha3 {
            let known_u256 = U256::from_be_bytes(known_slot.0);
            if slot_u256 >= known_u256 {
                let offset = slot_u256 - known_u256;
                if offset < 128 {
                    if !self.keys.contains_key(known_slot) {
                        self.keys.insert(*known_slot, *key);
                        self.parent_slots.insert(*known_slot, *parent);
                        self.insert(*parent);
                    }
                    return true;
                }
            }
        }
        false
    }

    /// Return the chain of keys from outermost to innermost for a mapping
    /// slot, or `None` if the slot is unknown.
    pub fn key_chain(&self, slot: alloy_primitives::B256) -> Option<Vec<alloy_primitives::B256>> {
        if !self.keys.contains_key(&slot) {
            return None;
        }
        let mut current = slot;
        let mut keys = Vec::new();
        while let Some(key) = self.keys.get(&current) {
            keys.push(*key);
            let parent = self.parent_slots.get(&current)?;
            if !self.keys.contains_key(parent) {
                break;
            }
            current = *parent;
        }
        keys.reverse();
        Some(keys)
    }

    /// Return the base slot (the ultimate parent) of a mapping slot chain.
    pub fn base_slot(&self, slot: alloy_primitives::B256) -> Option<alloy_primitives::B256> {
        if !self.keys.contains_key(&slot) {
            return None;
        }
        let mut current = slot;
        while let Some(_key) = self.keys.get(&current) {
            let parent = self.parent_slots.get(&current)?;
            if !self.keys.contains_key(parent) {
                return Some(*parent);
            }
            current = *parent;
        }
        None
    }

    /// Iterate over all recorded array data starts.
    pub fn array_start_entries(
        &self,
    ) -> impl Iterator<Item = (&alloy_primitives::B256, &alloy_primitives::B256)> {
        self.array_starts.iter()
    }

    /// Return `true` if `slot` is a known keccak256 result with a non-zero
    /// key (i.e. a mapping slot rather than a dynamic-array data start).
    pub fn is_mapping_result(&self, slot: &alloy_primitives::B256) -> bool {
        self.seen_sha3
            .get(slot)
            .map(|(k, _)| !k.is_zero())
            .unwrap_or(false)
    }
}

/// Raw call trace tree.
///
/// Holds only the execution frames. To format a trace with address labels
/// and ABI-decoded calls, use [`Trace::display_with`] together with a
/// [`TraceContext`].
#[derive(Debug, Clone, Default)]
pub struct Trace {
    pub roots: Vec<CallFrame>,
    pub mapping_slots: HashMap<Address, MappingSlots>,
}

impl Trace {
    /// Create a new [`Trace`] with the given roots.
    pub fn new(roots: Vec<CallFrame>) -> Self {
        Self {
            roots,
            mapping_slots: HashMap::new(),
        }
    }

    /// Return a [`Display`](fmt::Display)-able view of this trace using the
    /// given [`TraceContext`] for labels and ABI decoding.
    pub fn display_with(&self, ctx: &TraceContext) -> TraceDisplay {
        TraceDisplay {
            data: TraceData::new(self, ctx),
            compact: false,
            logs_only: false,
        }
    }

    /// Return a [`Display`](fmt::Display)-able view of only the log events in
    /// this trace, decoded with the given [`TraceContext`].
    pub fn display_logs_with(&self, ctx: &TraceContext) -> TraceDisplay {
        TraceDisplay {
            data: TraceData::new(self, ctx),
            compact: true,
            logs_only: true,
        }
    }

    fn collect_vm_labels(frame: &CallFrame, labels: &mut HashMap<Address, String>) {
        const LABEL_SELECTOR: [u8; 4] = [0xc6, 0x57, 0xc7, 0x18];
        if frame.address == Some(VM_ADDRESS)
            && frame.input.len() >= 4
            && frame.input[..4] == LABEL_SELECTOR
        {
            let types = DynSolType::Tuple(vec![DynSolType::Address, DynSolType::String]);
            if let Ok(DynSolValue::Tuple(values)) = types.abi_decode_params(&frame.input[4..])
                && let (DynSolValue::Address(addr), DynSolValue::String(label)) =
                    (&values[0], &values[1])
            {
                labels.insert(*addr, label.clone());
            }
        }
        for child in &frame.children {
            Self::collect_vm_labels(child, labels);
        }
    }

    fn collect_create_labels(
        frame: &CallFrame,
        ctx: &TraceContext,
        labels: &mut HashMap<Address, String>,
    ) {
        if frame.kind == CallFrameKind::Create
            && let Some(addr) = frame.address
        {
            if let Some(name) = ctx
                .resolve_by_bytecode(&frame.output)
                .or_else(|| ctx.resolve_by_initcode(&frame.input))
            {
                labels.insert(addr, name.into());
            } else if let Some(name) = ctx.get_label(&addr) {
                labels.insert(addr, name.into());
            }
        }
        for child in &frame.children {
            Self::collect_create_labels(child, ctx, labels);
        }
    }

    /// Label addresses from bytecode stored in call frames.
    ///
    /// Libraries called via delegatecall have their bytecode stored
    /// in [`CallFrame::code_bytes`]. This pass resolves those bytecodes
    /// against the artifact index so that library names appear in traces.
    fn collect_code_hash_labels(
        frame: &CallFrame,
        ctx: &TraceContext,
        labels: &mut HashMap<Address, String>,
    ) {
        if let (Some(addr), Some(code_bytes)) = (frame.code_address, frame.code_bytes.as_ref())
            && !labels.contains_key(&addr)
            && ctx.get_label(&addr).is_none()
            && let Some(name) = ctx.resolve_by_bytecode(code_bytes)
        {
            labels.insert(addr, name.into());
        }
        for child in &frame.children {
            Self::collect_code_hash_labels(child, ctx, labels);
        }
    }

    fn collect_evmole(frame: &CallFrame, out: &mut HashMap<B256, Evmole>) {
        if let Some(code) = frame.code_bytes.as_ref() {
            out.entry(keccak256(code))
                .or_insert_with(|| Evmole::extract(code));
        }
        for child in &frame.children {
            Self::collect_evmole(child, out);
        }
    }
}

/// A [`Display`](fmt::Display) wrapper for decoded [`TraceData`].
pub struct TraceDisplay {
    data: TraceData,
    /// Omit call context and storage changes.
    compact: bool,
    /// Render only the decoded log events, without the call tree.
    logs_only: bool,
}

impl fmt::Display for TraceDisplay {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        self.data
            .display_with_options(self.compact, self.logs_only)
            .fmt(f)
    }
}

/// The kind of a call frame.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CallFrameKind {
    Call(CallScheme),
    Create,
}

/// True when this call frame targeted an account with no bytecode.
///
/// Precompiles execute without account code, so they are excluded.
fn is_empty_code_call(frame: &CallFrame) -> bool {
    if !matches!(frame.kind, CallFrameKind::Call(_)) {
        return false;
    }
    if frame.code_bytes.is_some() {
        return false;
    }
    let Some(addr) = frame.address.or(frame.code_address) else {
        return false;
    };
    !revm::precompile::Precompiles::latest().contains(&addr)
}

/// Address of the empty-code child that likely caused an empty revert.
fn empty_code_revert_address(frame: &CallFrame) -> Option<Address> {
    if !frame.output.is_empty() {
        return None;
    }
    // Prefer the most recent empty-code child as the likely cause.
    frame.children.iter().rev().find_map(|child| {
        if !is_empty_code_call(child) {
            return None;
        }
        child.address.or(child.code_address)
    })
}

/// A single frame in a raw call trace.
#[derive(Debug, Clone)]
pub struct CallFrame {
    pub depth: usize,
    pub kind: CallFrameKind,
    /// The execution context address (e.g. the proxy for a delegatecall).
    pub address: Option<Address>,
    /// The address whose code is executing.
    /// Differs from `address` for delegatecall / callcode (proxy patterns).
    pub code_address: Option<Address>,
    /// Raw bytecode at `code_address`, captured for contract-name resolution.
    /// Used to resolve library names when the address is not labelled.
    pub code_bytes: Option<Bytes>,
    pub caller: Address,
    pub value: U256,
    pub timestamp: U256,
    pub number: U256,
    pub input: Bytes,
    pub output: Bytes,
    pub gas_used: u64,
    pub success: bool,
    pub children: Vec<CallFrame>,
    pub storage_changes: Vec<StorageChange>,
    pub logs: Vec<Log>,
}
