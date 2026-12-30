//! Complete decoded trace data shared by log and JSON renderers.

use std::borrow::Cow;
use std::collections::HashMap;
use std::fmt;

use alloy_primitives::{Address, B256, U256, keccak256};
use revm::interpreter::CallScheme;
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::evm::trace::context::{DecodedLogEvent, DecodedRevert, DecodedValue, TraceContext};
use crate::evm::trace::{
    CallFrame, CallFrameKind, Evmole, StorageType, Trace, empty_code_revert_address,
    is_empty_code_call,
};

/// The call tree of one execution, decoded with a [`TraceContext`].
///
/// [`TraceData`] is the single source of truth for both outputs: serializing
/// it produces the JSON trace and [`TraceData::display`] renders the log.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TraceData {
    pub calls: Vec<CallData>,
}

/// A single call or create frame with raw data and structured decodings.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CallData {
    pub kind: CallKind,
    pub scheme: Option<String>,
    pub depth: usize,
    pub address: Option<AddressLabel>,
    pub code_address: Option<AddressLabel>,
    pub selector: Option<String>,
    pub input: String,
    pub output: String,
    pub gas_used: u64,
    pub success: bool,
    pub function: Option<String>,
    pub arguments: Option<Vec<DecodedValue>>,
    pub created: Option<CreatedContract>,
    pub context: CallContext,
    pub events: Vec<EventData>,
    pub storage_changes: Vec<StorageChangeData>,
    pub result: CallResult,
    pub children: Vec<CallData>,
}

/// The kind of a call frame.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum CallKind {
    Call,
    Create,
}

/// An address with its resolved label, when one is known.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AddressLabel {
    pub address: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub label: Option<String>,
}

/// Full call context of one frame.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CallContext {
    pub msg_sender: AddressLabel,
    pub msg_value: String,
    pub block_timestamp: String,
    pub block_number: String,
}

/// Labels and address of a contract created by a CREATE frame.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CreatedContract {
    pub label: String,
    pub address: String,
}

/// One raw event log with its structured decodings.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct EventData {
    pub address: AddressLabel,
    pub topics: Vec<String>,
    pub data: String,
    pub name: Option<String>,
    pub arguments: Option<Vec<DecodedValue>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub log_event: Option<DecodedLogEvent>,
}

/// One changed storage slot with its resolved variable and typed values.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct StorageChangeData {
    pub slot: String,
    pub old_value: String,
    pub new_value: String,
    pub name: String,
    pub ty: String,
    pub old: Value,
    pub new: Value,
}

/// Structured outcome of one frame.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "status", rename_all = "snake_case")]
pub enum CallResult {
    Return { values: Option<Vec<DecodedValue>> },
    Create { code_len: usize },
    Stop { no_code: bool },
    Revert { reason: DecodedRevert },
}

impl TraceData {
    /// Decode one execution trace using `ctx` for labels and ABI lookups.
    pub fn new(trace: &Trace, ctx: &TraceContext) -> Self {
        // 1. Collect labels and inferred signatures discovered in the trace.
        let mut labels = HashMap::new();
        let mut evmole = HashMap::new();
        for root in &trace.roots {
            Trace::collect_create_labels(root, ctx, &mut labels);
            Trace::collect_vm_labels(root, &mut labels);
            Trace::collect_code_hash_labels(root, ctx, &mut labels);
            Trace::collect_evmole(root, &mut evmole);
        }
        let mut context = ctx.clone();
        for (address, label) in &labels {
            context = context.with_label(*address, label.as_str());
        }

        // 2. Build the nested call tree.
        let calls = trace
            .roots
            .iter()
            .map(|root| Self::build_call(root, None, trace, ctx, &context, &labels, &evmole))
            .collect();
        Self { calls }
    }

    /// Return a display renderer for the human-readable log form.
    pub fn display(&self) -> TraceDataDisplay<'_> {
        self.display_with_options(false, false)
    }

    /// Return a display renderer with compact or logs-only mode enabled.
    pub fn display_with_options(&self, compact: bool, logs_only: bool) -> TraceDataDisplay<'_> {
        TraceDataDisplay {
            data: self,
            compact,
            logs_only,
        }
    }

    /// Decode one frame and all of its children recursively.
    fn build_call(
        frame: &CallFrame,
        parent: Option<&CallFrame>,
        trace: &Trace,
        decode_ctx: &TraceContext,
        ctx: &TraceContext,
        labels: &HashMap<Address, String>,
        evmole: &HashMap<B256, Evmole>,
    ) -> CallData {
        // 1. Resolve address labels from the base context and trace labels.
        let label_of = |addr: Address| {
            labels
                .get(&addr)
                .map(|s| s.to_owned())
                .or_else(|| ctx.get_label(&addr).map(str::to_owned))
        };
        let address = frame
            .address
            .map(|addr| AddressLabel::new(addr, label_of(addr).as_deref()));
        let code_address = frame
            .code_address
            .map(|addr| AddressLabel::new(addr, label_of(addr).as_deref()));
        let caller = AddressLabel::new(frame.caller, label_of(frame.caller).as_deref());
        let context = CallContext {
            msg_sender: caller.clone(),
            msg_value: frame.value.to_string(),
            block_timestamp: frame.timestamp.to_string(),
            block_number: frame.number.to_string(),
        };

        // 2. Decode call-specific fields.
        let kind = match frame.kind {
            CallFrameKind::Call(_) => CallKind::Call,
            CallFrameKind::Create => CallKind::Create,
        };
        let scheme = match frame.kind {
            CallFrameKind::Create => Some("create".into()),
            CallFrameKind::Call(CallScheme::Call) => Some("call".into()),
            CallFrameKind::Call(CallScheme::StaticCall) => Some("staticcall".into()),
            CallFrameKind::Call(CallScheme::DelegateCall) => Some("delegatecall".into()),
            CallFrameKind::Call(CallScheme::CallCode) => Some("callcode".into()),
        };
        let (function, arguments, created) = if frame.kind == CallFrameKind::Create {
            let label = ctx
                .resolve_by_bytecode(&frame.output)
                .or_else(|| {
                    frame
                        .address
                        .and_then(|addr| labels.get(&addr).map(|s| s.as_str()))
                })
                .or_else(|| frame.address.as_ref().and_then(|addr| ctx.get_label(addr)))
                .unwrap_or("<unknown>")
                .to_owned();
            let created_address = frame
                .address
                .map(|addr| addr.to_string())
                .unwrap_or_else(|| "unknown".into());
            (
                None,
                None,
                Some(CreatedContract {
                    label,
                    address: created_address,
                }),
            )
        } else {
            let evmole = frame
                .code_bytes
                .as_ref()
                .and_then(|code| evmole.get(&keccak256(code)));
            let (function, arguments) = decode_ctx.decode_call_values(&frame.input, evmole);
            (function, arguments, None)
        };

        // 3. Decode events, storage changes, and the frame outcome.
        let events = frame
            .logs
            .iter()
            .map(|log| {
                let (name, arguments) = decode_ctx.decode_event_values(log);
                EventData {
                    address: AddressLabel::new(log.address, ctx.get_label(&log.address)),
                    topics: log
                        .data
                        .topics()
                        .iter()
                        .map(|topic| format!("0x{}", hex::encode(topic.as_slice())))
                        .collect(),
                    data: format!("0x{}", hex::encode(&log.data.data)),
                    name,
                    arguments,
                    log_event: decode_ctx.decode_log_event_value(log),
                }
            })
            .collect();
        let storage_changes = Self::build_storage_changes(frame, parent, trace, ctx);
        let result = Self::build_result(frame, decode_ctx);

        // 4. Recurse into child frames.
        let children = frame
            .children
            .iter()
            .map(|child| {
                Self::build_call(child, Some(frame), trace, decode_ctx, ctx, labels, evmole)
            })
            .collect();

        CallData {
            kind,
            scheme,
            depth: frame.depth,
            address,
            code_address,
            selector: (frame.input.len() >= 4)
                .then(|| format!("0x{}", hex::encode(&frame.input[..4]))),
            input: format!("0x{}", hex::encode(&frame.input)),
            output: format!("0x{}", hex::encode(&frame.output)),
            gas_used: frame.gas_used,
            success: frame.success,
            function,
            arguments,
            created,
            context,
            events,
            storage_changes,
            result,
            children,
        }
    }

    /// Resolve every actual storage slot change of one frame.
    fn build_storage_changes(
        frame: &CallFrame,
        parent: Option<&CallFrame>,
        trace: &Trace,
        ctx: &TraceContext,
    ) -> Vec<StorageChangeData> {
        let mut changes = Vec::new();
        for change in frame
            .storage_changes
            .iter()
            .filter(|c| c.old_value != c.new_value)
        {
            // 1. Resolve the storage-owning contract through the frame
            //    hierarchy so library delegatecalls resolve correctly.
            let label = frame.address.and_then(|addr| ctx.get_label(&addr));
            let storage_contract_name = {
                let mut name = frame
                    .code_bytes
                    .as_ref()
                    .and_then(|b| ctx.resolve_by_bytecode(b))
                    .filter(|n| ctx.has_storage(n));
                if name.is_none() {
                    name = parent
                        .and_then(|p| p.code_bytes.as_ref())
                        .and_then(|b| ctx.resolve_by_bytecode(b))
                        .filter(|n| ctx.has_storage(n));
                }
                name
            };
            let mapping_slots = frame
                .address
                .and_then(|addr| trace.mapping_slots.get(&addr));

            // 2. Expand packed variables or fall back to the raw slot.
            let packed_changes = storage_contract_name
                .or(label)
                .map(|n| {
                    ctx.resolve_storage_changes(
                        n,
                        &change.slot,
                        change.old_value,
                        change.new_value,
                        mapping_slots,
                    )
                })
                .unwrap_or_default();
            if packed_changes.is_empty() {
                let (name, ty) = storage_contract_name
                    .or(label)
                    .and_then(|n| {
                        let name = ctx.resolve_storage_name(n, &change.slot, mapping_slots)?;
                        let ty = ctx.resolve_storage_type(n, &change.slot, mapping_slots);
                        Some((name, ty))
                    })
                    .unwrap_or_else(|| (change.slot.to_string(), None));
                changes.push(storage_change(
                    change.slot,
                    change.old_value,
                    change.new_value,
                    &name,
                    ty,
                    0,
                    32,
                ));
            } else {
                for info in packed_changes {
                    changes.push(storage_change(
                        change.slot,
                        change.old_value,
                        change.new_value,
                        &info.name,
                        Some(info.ty),
                        info.offset,
                        info.bytes,
                    ));
                }
            }
        }
        changes
    }

    /// Decode the outcome of one frame into a structured result.
    fn build_result(frame: &CallFrame, ctx: &TraceContext) -> CallResult {
        // 1. Reverting frames carry a structured revert reason.
        if !frame.success {
            let reason = match empty_code_revert_address(frame) {
                Some(address) => DecodedRevert::NoCode {
                    address: address.to_checksum(None),
                },
                None => ctx.decode_revert_value(&frame.output),
            };
            return CallResult::Revert { reason };
        }

        // 2. Successful CREATE frames report their deployed code length.
        if frame.kind == CallFrameKind::Create {
            if frame.output.is_empty() {
                return CallResult::Stop { no_code: false };
            }
            return CallResult::Create {
                code_len: frame.output.len(),
            };
        }

        // 3. Successful calls report decoded return values or a plain stop.
        if frame.output.is_empty() {
            return CallResult::Stop {
                no_code: is_empty_code_call(frame),
            };
        }
        CallResult::Return {
            values: ctx.decode_return_values(&frame.input, &frame.output),
        }
    }
}

impl AddressLabel {
    /// Construct an address label from an alloy address and optional name.
    pub fn new(address: Address, label: Option<&str>) -> Self {
        Self {
            address: address.to_checksum(None),
            label: label.map(str::to_owned),
        }
    }

    /// Render just the label, or the checksummed address when unlabeled.
    fn display_name(&self) -> &str {
        self.label.as_deref().unwrap_or(&self.address)
    }

    /// Render the label together with its address when known.
    fn display_labeled(&self) -> String {
        match &self.label {
            Some(label) => format!("{label} [{}]", self.address),
            None => self.address.clone(),
        }
    }
}

/// A display renderer for [`TraceData`].
pub struct TraceDataDisplay<'a> {
    data: &'a TraceData,
    compact: bool,
    logs_only: bool,
}

impl fmt::Display for TraceDataDisplay<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        // 1. Render the call tree unless only decoded log events are wanted.
        if !self.logs_only {
            for (index, root) in self.data.calls.iter().enumerate() {
                if index > 0 {
                    writeln!(f)?;
                }
                self.write_call(f, root, None, &[], Some(index + 1))?;
            }
        }

        // 2. Render decoded common-event messages below the call tree.
        let mut logs = Vec::new();
        for root in &self.data.calls {
            self.collect_log_messages(root, &mut logs);
        }
        if !logs.is_empty() {
            if self.logs_only {
                writeln!(f)?;
                writeln!(f)?;
            } else {
                writeln!(f)?;
                writeln!(f, "Logs:")?;
            }
            for log in logs {
                writeln!(f, "  {log}")?;
            }
        }
        Ok(())
    }
}

impl TraceDataDisplay<'_> {
    fn append_tree_prefix(buf: &mut String, cols: &[usize], target: usize) {
        let mut pos = 0;
        for &col in cols {
            buf.push_str(&" ".repeat(col.saturating_sub(pos)));
            buf.push('│');
            pos = col + 1;
        }
        buf.push_str(&" ".repeat(target.saturating_sub(pos)));
    }

    fn write_call(
        &self,
        f: &mut fmt::Formatter<'_>,
        call: &CallData,
        parent: Option<&CallData>,
        ancestor_cols: &[usize],
        call_index: Option<usize>,
    ) -> fmt::Result {
        // 1. Write the branch prefix and compute the children column.
        let branch_col = ancestor_cols.last().copied();
        let mut prefix = String::new();
        if let Some(col) = branch_col {
            Self::append_tree_prefix(&mut prefix, &ancestor_cols[..ancestor_cols.len() - 1], col);
            prefix.push_str("├─ ");
        } else if let Some(index) = call_index {
            prefix.push_str(&format!("[{index}] "));
        }
        let gas_len = call.gas_used.to_string().len();
        let name_col = match branch_col {
            Some(col) => col + gas_len + 6,
            None => prefix.len() + gas_len + 3,
        };

        // 2. Write the frame header from its decoded fields.
        if let Some(created) = &call.created {
            writeln!(
                f,
                "{prefix}[{}] → new {}@{}",
                call.gas_used, created.label, created.address
            )?;
        } else {
            let target = match (&call.code_address, &call.address) {
                (Some(code), Some(addr)) if code.address != addr.address => Some(code),
                _ => call.address.as_ref(),
            };
            let name = target.map(AddressLabel::display_name).unwrap_or("unknown");
            let func_name = call
                .function
                .as_deref()
                .or(call.selector.as_deref())
                .unwrap_or("");
            let args = format_arguments(call.arguments.as_deref(), false);
            let scheme_suffix = match call.scheme.as_deref() {
                Some(scheme) if scheme != "call" => format!(" [{scheme}]"),
                _ => String::new(),
            };
            writeln!(
                f,
                "{prefix}[{}] {name}::{func_name}({args}){scheme_suffix}",
                call.gas_used
            )?;
        }

        // 3. Write call context, or only fields that changed from the parent.
        if !self.compact {
            let changes = call_context_changes(parent, &call.context);
            if !changes.is_empty() {
                let mut meta_prefix = String::new();
                Self::append_tree_prefix(&mut meta_prefix, ancestor_cols, name_col);
                meta_prefix.push_str("├─ ");

                let mut meta_detail_prefix = String::new();
                Self::append_tree_prefix(&mut meta_detail_prefix, ancestor_cols, name_col);
                meta_detail_prefix.push_str("│   ");

                let heading = if parent.is_none() {
                    "call context:"
                } else {
                    "call context changes:"
                };
                writeln!(f, "{meta_prefix} {heading}")?;
                for (name, value) in changes {
                    writeln!(f, "{meta_detail_prefix}@ {name}: {value}")?;
                }
            }
        }

        // 4. Write children, non-cheatcode events, storage changes, and result.
        let mut child_cols = ancestor_cols.to_vec();
        child_cols.push(name_col);
        for child in &call.children {
            self.write_call(f, child, Some(call), &child_cols, None)?;
        }

        for event in &call.events {
            if event.log_event.is_some() {
                continue;
            }
            let mut log_prefix = String::new();
            Self::append_tree_prefix(&mut log_prefix, ancestor_cols, name_col);
            log_prefix.push_str("├─ ");
            let name = event.name.as_deref().unwrap_or("Log");
            let args: Cow<'_, str> = match &event.arguments {
                Some(arguments) => Cow::Owned(format_arguments(Some(arguments), true)),
                None if event.name.is_some() => Cow::Borrowed("..."),
                None => Cow::Borrowed(event.data.as_str()),
            };
            writeln!(f, "{log_prefix}emit {name}({args})")?;
        }

        if !self.compact && !call.storage_changes.is_empty() {
            let mut storage_prefix = String::new();
            Self::append_tree_prefix(&mut storage_prefix, ancestor_cols, name_col);
            storage_prefix.push_str("├─ ");
            writeln!(f, "{storage_prefix} storage changes:")?;

            let mut change_prefix = String::new();
            Self::append_tree_prefix(&mut change_prefix, ancestor_cols, name_col);
            change_prefix.push_str("│   ");

            for change in &call.storage_changes {
                let old = format_json_value(&change.old, &change.ty);
                let new = format_json_value(&change.new, &change.ty);
                writeln!(f, "{change_prefix}@ {}: {old} -> {new}", change.name)?;
            }
        }

        let mut result_prefix = String::new();
        Self::append_tree_prefix(&mut result_prefix, ancestor_cols, name_col);
        result_prefix.push_str("└─ ");
        let (status, value) = format_result(&call.result, &call.output);
        if value.is_empty() {
            writeln!(f, "{result_prefix}← [{status}]")?;
        } else {
            writeln!(f, "{result_prefix}← [{status}] {value}")?;
        }
        Ok(())
    }

    fn collect_log_messages(&self, call: &CallData, logs: &mut Vec<String>) {
        for event in &call.events {
            if let Some(log_event) = &event.log_event {
                logs.push(format_log_event(log_event));
            }
        }
        for child in &call.children {
            self.collect_log_messages(child, logs);
        }
    }
}

/// Compute the context fields shown for a frame relative to its parent.
fn call_context_changes(parent: Option<&CallData>, context: &CallContext) -> Vec<(String, String)> {
    let mut changes = Vec::new();
    match parent {
        None => {
            changes.push(("msg.sender".into(), context.msg_sender.display_labeled()));
            changes.push(("msg.value".into(), context.msg_value.clone()));
            changes.push(("block.timestamp".into(), context.block_timestamp.clone()));
            changes.push(("block.number".into(), context.block_number.clone()));
        }
        Some(parent_call) => {
            let parent = &parent_call.context;
            if context.msg_sender != parent.msg_sender {
                changes.push(("msg.sender".into(), context.msg_sender.display_labeled()));
            }
            if context.msg_value != parent.msg_value {
                changes.push(("msg.value".into(), context.msg_value.clone()));
            }
            if context.block_timestamp != parent.block_timestamp {
                changes.push(("block.timestamp".into(), context.block_timestamp.clone()));
            }
            if context.block_number != parent.block_number {
                changes.push(("block.number".into(), context.block_number.clone()));
            }
        }
    }
    changes
}

/// Render a list of decoded arguments for the log form.
fn format_arguments(arguments: Option<&[DecodedValue]>, named: bool) -> String {
    let Some(arguments) = arguments else {
        return "...".into();
    };
    arguments
        .iter()
        .map(|arg| {
            let value = format_json_value(&arg.value, &arg.ty);
            match (named, &arg.name) {
                (true, Some(name)) => format!("{name}: {value}"),
                _ => value,
            }
        })
        .collect::<Vec<String>>()
        .join(", ")
}

/// Render one structured value in Solidity display style.
fn format_json_value(value: &Value, ty: &str) -> String {
    match value {
        Value::Bool(b) => b.to_string(),
        Value::String(s) if ty == "string" => format!("\"{s}\""),
        Value::String(s) => s.clone(),
        Value::Null => String::new(),
        Value::Array(items) => {
            let inner: Vec<String> = items
                .iter()
                .map(|item| format_json_value(item, &element_type(ty)))
                .collect();
            format!("[{}]", inner.join(", "))
        }
        Value::Object(fields) if fields.contains_key("address") => {
            let label = fields.get("label").and_then(Value::as_str);
            let address = fields["address"].as_str().unwrap_or("");
            match label {
                Some(label) => format!("{label}: [{address}]"),
                None => address.to_owned(),
            }
        }
        Value::Object(fields) if fields.contains_key("fields") => {
            let name = fields
                .get("type")
                .and_then(Value::as_str)
                .unwrap_or("tuple");
            let inner: Vec<String> = fields["fields"]
                .as_object()
                .map(|fields| {
                    fields
                        .iter()
                        .map(|(name, field)| format!("{name}: {}", format_json_value(field, "")))
                        .collect()
                })
                .unwrap_or_default();
            format!("{name}({{ {} }})", inner.join(", "))
        }
        other => other.to_string(),
    }
}

/// Infer the element type string for array display formatting.
fn element_type(ty: &str) -> String {
    ty.trim_end_matches(']').trim_end_matches('[').to_owned()
}

/// Render a structured call result as `(status, payload)` for the log form.
fn format_result(result: &CallResult, output: &str) -> (&'static str, String) {
    match result {
        CallResult::Return { values } => (
            "return",
            values
                .as_ref()
                .map(|values| format_arguments(Some(values), false))
                .unwrap_or_else(|| output.to_owned()),
        ),
        CallResult::Create { code_len } => ("return", format!("{code_len} bytes of code")),
        CallResult::Stop { no_code } => ("stop", if *no_code { "(no code)" } else { "" }.into()),
        CallResult::Revert { reason } => ("revert", format_revert(reason)),
    }
}

/// Render a structured revert reason for the log form.
fn format_revert(reason: &DecodedRevert) -> String {
    match reason {
        DecodedRevert::Error { message } => message.clone(),
        DecodedRevert::Panic { kind, .. } => format!("panic: {kind}"),
        DecodedRevert::BrokenInvariant { id, description } => {
            format!("BrokenInvariantError({id:?}, {description:?})")
        }
        DecodedRevert::CustomError { name, arguments } => {
            format!("{name}({})", format_arguments(Some(arguments), false))
        }
        DecodedRevert::NoCode { address } => format!("no contract code at {address}"),
        DecodedRevert::Empty => "reverted".into(),
        DecodedRevert::Unknown { data } => data.clone(),
    }
}

/// Render one structured cheatcode log event for the log form.
fn format_log_event(event: &DecodedLogEvent) -> String {
    match &event.value {
        Some(value) => format!(
            "{}{}",
            event.message,
            format_json_value(&value.value, &value.ty)
        ),
        None => event.message.clone(),
    }
}

/// Build a storage slot entry from raw data and a resolved variable name.
fn storage_change(
    slot: U256,
    old_value: U256,
    new_value: U256,
    name: &str,
    ty: Option<&StorageType>,
    offset: usize,
    bytes: usize,
) -> StorageChangeData {
    let ty_name = ty
        .map(StorageType::type_name)
        .unwrap_or_else(|| "uint256".into());
    let old = ty
        .map(|t| t.decode_value(old_value, offset, bytes))
        .unwrap_or_else(|| Value::String(old_value.to_string()));
    let new = ty
        .map(|t| t.decode_value(new_value, offset, bytes))
        .unwrap_or_else(|| Value::String(new_value.to_string()));
    StorageChangeData {
        slot: slot.to_string(),
        old_value: old_value.to_string(),
        new_value: new_value.to_string(),
        name: name.to_owned(),
        ty: ty_name,
        old,
        new,
    }
}

#[cfg(test)]
mod tests {
    use alloy_json_abi::JsonAbi;
    use alloy_primitives::U256;
    use alloy_sol_types::SolValue;
    use revm::primitives::Bytes;
    use serde_json::json;

    use super::*;

    #[test]
    fn log_and_json_render_from_one_data_model() {
        let address = Address::repeat_byte(0x22);
        let caller = Address::repeat_byte(0x11);
        let abi = JsonAbi::parse(["function transfer(address to, uint256 amount)"]).unwrap();
        let ctx = TraceContext::new()
            .with_abi(abi)
            .with_label(address, "Harness")
            .with_label(caller, "Caller");

        let mut input = vec![0xa9, 0x05, 0x9c, 0xbb];
        input.extend((address, U256::from(42)).abi_encode_params());
        let mut output = vec![0x08, 0xc3, 0x79, 0xa0];
        output.extend(("boom".to_owned(),).abi_encode_params());

        let frame = CallFrame {
            depth: 0,
            kind: CallFrameKind::Call(CallScheme::Call),
            address: Some(address),
            code_address: None,
            code_bytes: None,
            caller,
            value: U256::from(7),
            timestamp: U256::from(100),
            number: U256::from(42),
            input: Bytes::from(input),
            output: Bytes::from(output),
            gas_used: 1234,
            success: false,
            children: Vec::new(),
            storage_changes: Vec::new(),
            logs: Vec::new(),
        };

        let data = TraceData::new(&Trace::new(vec![frame]), &ctx);
        let value = serde_json::to_value(&data).unwrap();
        let log = data.display().to_string();

        assert_eq!(value["calls"][0]["function"], "transfer");
        assert_eq!(
            value["calls"][0]["arguments"],
            json!([
                {
                    "name": "to",
                    "type": "address",
                    "value": {
                        "address": "0x2222222222222222222222222222222222222222",
                        "label": "Harness"
                    }
                },
                { "name": "amount", "type": "uint256", "value": "42" }
            ])
        );
        assert_eq!(
            value["calls"][0]["context"]["msg_sender"],
            json!({
                "address": "0x1111111111111111111111111111111111111111",
                "label": "Caller"
            })
        );
        assert_eq!(
            value["calls"][0]["result"],
            json!({
                "status": "revert",
                "reason": { "type": "error", "message": "boom" }
            })
        );
        assert!(log.contains(
            "Harness::transfer(Harness: [0x2222222222222222222222222222222222222222], 42)"
        ));
        assert!(log.contains("@ msg.sender: Caller [0x1111111111111111111111111111111111111111]"));
        assert!(log.contains("← [revert] boom"));
    }
}
