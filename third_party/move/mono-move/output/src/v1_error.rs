// Copyright (c) Aptos Foundation
// Licensed pursuant to the Innovation-Enabling Source Code License, available at https://github.com/aptos-labs/aptos-core/blob/main/LICENSE

//! Describes a MonoMove error the way V1 would have.
//!
//! V1 is the MoveVM in `move-vm-runtime` that MonoMove (V2) replaces.
//!
//! [`describe`] maps a type-erased [`VMInternalError`] to V1's status code,
//! sub-status, and message, or preserves a complete error from a shared
//! component. Consumers needing V1-shaped errors share this mapping.
//!
//! Not every message can be reproduced. Most match V1's byte for byte, some
//! faults carry no message at all, and a few keep MonoMove's own text because
//! V1 builds its message from state MonoMove does not have. [`V1Message`]
//! records which of the three a message is, so callers comparing against V1
//! can tell when a mismatch is expected.
//!
//! [`v1_vm_error`] assembles a complete V1 `VMError` for test harnesses.
//!
//! TODO(cleanup): **exact parity with V1 is not a goal.** These statuses
//! become the `VMStatus` a transaction commits with, so for now they are what
//! MonoMove reports, and matching V1 is what makes differential testing
//! possible. MonoMove may later report errors its own way: V1 collapses
//! distinct faults into one status and freezes detail into messages, and a new
//! representation can fix both. Diverging on purpose also means changing the
//! replay benchmark, which compares the two VMs by exact `TransactionStatus`
//! equality and would report the divergence as a mismatch.

use mono_move_core::{
    BytecodeOffset, CallFrame, ErrorLocation, ExecutionErrorKind, IntTy, MeteringError,
    ResourceLimit, VMInternalError,
};
use mono_move_loader::LoaderError;
use mono_move_runtime::{ArithOp, GlobalStorageOp, ReportedIntValue, RuntimeError};
use move_binary_format::{
    errors::{ExecutionState, Location, PartialVMError, VMError},
    file_format::FunctionDefinitionIndex,
};
use move_core_types::vm_status::{AbortLocation, StatusCode};
use move_vm_types::values::{INDEX_OUT_OF_BOUNDS, POP_EMPTY_VEC, VEC_UNPACK_PARITY_MISMATCH};

/// How a [`V1ErrorInfo`]'s message relates to V1 output.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum V1Message {
    /// Reproduces V1's message byte for byte.
    Verbatim(String),
    /// V1 attaches no message.
    Absent,
    /// MonoMove text used when V1's message cannot be reproduced. Not comparable
    /// with V1.
    MonoText(String),
}

impl V1Message {
    /// The text to render, if any.
    pub fn text(&self) -> Option<&str> {
        match self {
            V1Message::Verbatim(message) | V1Message::MonoText(message) => Some(message),
            V1Message::Absent => None,
        }
    }

    /// Returns `true` when this value can be compared with V1 output. `Absent`
    /// is comparable because it records that V1 produced no message.
    pub fn is_comparable(&self) -> bool {
        match self {
            V1Message::Verbatim(_) | V1Message::Absent => true,
            V1Message::MonoText(_) => false,
        }
    }
}

/// A V1 sub-status, or the reason no sub-status is available.
///
/// `Absent` means V1 produced no sub-status. `Unmodelled` means MonoMove lacks
/// the information needed to determine V1's sub-status.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum V1SubStatus {
    /// V1 reports this sub-status.
    Known(u64),
    /// V1 reports none.
    Absent,
    /// MonoMove lacks the information needed to determine V1's sub-status.
    Unmodelled,
}

impl V1SubStatus {
    /// Returns the sub-status for `Known`, or `None` for `Absent` and
    /// `Unmodelled`.
    pub fn known(&self) -> Option<u64> {
        match self {
            V1SubStatus::Known(sub_status) => Some(*sub_status),
            V1SubStatus::Absent | V1SubStatus::Unmodelled => None,
        }
    }

    /// Returns `true` for a known V1 sub-status or a known absence of one.
    pub fn is_comparable(&self) -> bool {
        match self {
            V1SubStatus::Known(_) | V1SubStatus::Absent => true,
            V1SubStatus::Unmodelled => false,
        }
    }
}

/// The V1 status code, sub-status, and message for an error.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct V1ErrorInfo {
    pub status: StatusCode,
    pub sub_status: V1SubStatus,
    pub message: V1Message,
}

impl V1ErrorInfo {
    /// Reproduces V1's message.
    fn with_message(status: StatusCode, message: impl Into<String>) -> Self {
        Self {
            status,
            sub_status: V1SubStatus::Absent,
            message: V1Message::Verbatim(message.into()),
        }
    }

    /// A fault V1 reports without a message.
    fn with_no_message(status: StatusCode) -> Self {
        Self {
            status,
            sub_status: V1SubStatus::Absent,
            message: V1Message::Absent,
        }
    }

    /// A vector fault, which V1 reports through the sub-status alone.
    fn vector_error(sub_status: u64) -> Self {
        Self {
            status: StatusCode::VECTOR_OPERATION_ERROR,
            sub_status: V1SubStatus::Known(sub_status),
            message: V1Message::Absent,
        }
    }

    /// Uses MonoMove's message and an `Unmodelled`
    /// sub-status. MonoMove cannot reconstruct V1's message from this error, and
    /// some of these errors have a V1 sub-status that MonoMove does not record.
    fn with_mono_message(status: StatusCode, err: &impl std::fmt::Display) -> Self {
        Self {
            status,
            sub_status: V1SubStatus::Unmodelled,
            message: V1Message::MonoText(err.to_string()),
        }
    }

    /// Extracts a V1 error's status, sub-status, and message. The sub-status and
    /// message remain comparable, including when absent.
    pub fn verbatim(error: VMError) -> Self {
        let (status, sub_status, message, ..) = error.all_data();
        Self {
            status,
            sub_status: sub_status.map_or(V1SubStatus::Absent, V1SubStatus::Known),
            message: message.map_or(V1Message::Absent, V1Message::Verbatim),
        }
    }
}

/// The result of mapping a MonoMove error to V1.
pub enum V1Equivalent {
    Described(V1ErrorInfo),
    /// An unchanged error from the bytecode verifier shared with V1, including
    /// its location, indices, and offsets.
    Verbatim(VMError),
    /// V1 does not fail here: it either runs the input successfully or does not
    /// check for this at all.
    NoV1Failure,
    /// The V1 status is unknown because the error is unmapped or lacks the
    /// call-site context needed to determine the status.
    V1StatusUnknown,
}

/// A MonoMove failure to report as a V1 [`VMError`].
pub enum MonoFailure<'a> {
    /// A Move abort. `stack_trace` lists the callers of the aborting frame.
    Abort {
        code: u64,
        message: Option<String>,
        location: AbortLocation,
        /// The aborting instruction; `None` for a native abort.
        offset: Option<(FunctionDefinitionIndex, BytecodeOffset)>,
        stack_trace: &'a [CallFrame],
    },
    /// A VM error, with its stack trace attached.
    Error(&'a VMInternalError),
}

/// Converts `failure` to a V1 [`VMError`]. The boolean indicates whether its
/// status and sub-status match V1 and its location is known; it does not imply
/// identical messages or offsets. With `with_execution_state`, attaches the
/// caller stack trace where V1 records one.
///
/// Shared verifier errors are returned unchanged. V1 attributes a native abort
/// to the native's own definition at offset zero; MonoMove records no
/// instruction for it, so that abort carries no offset.
pub fn v1_vm_error(failure: MonoFailure<'_>, with_execution_state: bool) -> (VMError, bool) {
    let err = match failure {
        MonoFailure::Abort {
            code,
            message,
            location,
            offset,
            stack_trace,
        } => {
            let mut error = PartialVMError::new(StatusCode::ABORTED).with_sub_status(code);
            if let Some(message) = message {
                error = error.with_message(message);
            }
            if let Some((function, code_offset)) = offset {
                error = error.at_code_offset(function, code_offset);
            }
            if with_execution_state {
                error = error.with_exec_state(v1_execution_state(stack_trace));
            }
            let location = match location {
                AbortLocation::Module(module) => Location::Module(module),
                AbortLocation::Script => Location::Script,
            };
            return (error.finish(location), true);
        },
        MonoFailure::Error(err) => err,
    };
    let info = match describe(err) {
        V1Equivalent::Verbatim(error) => return (error, true),
        equivalent @ (V1Equivalent::Described(_)
        | V1Equivalent::NoV1Failure
        | V1Equivalent::V1StatusUnknown) => fallback_info(err, equivalent),
    };
    // A fallback's sub-status is unmodelled, so it is never exact. Without a
    // location, the error cannot be checked against an expected one either.
    let exact = info.sub_status.is_comparable() && err.location().is_some();
    let mut error = PartialVMError::new(info.status);
    if let Some(sub_status) = info.sub_status.known() {
        error = error.with_sub_status(sub_status);
    }
    match info.message {
        V1Message::Verbatim(text) | V1Message::MonoText(text) => error = error.with_message(text),
        V1Message::Absent => {},
    }
    let (location, offset) = v1_location(err.location());
    if let Some((function, code_offset)) = offset {
        error = error.at_code_offset(function, code_offset);
        if with_execution_state && v1_records_execution_state(err) {
            error = error.with_exec_state(v1_execution_state(err.stack_trace()));
        }
    }
    (error.finish(location), exact)
}

/// V1's error location and faulting instruction for `location`.
pub fn v1_location(
    location: Option<&ErrorLocation>,
) -> (Location, Option<(FunctionDefinitionIndex, BytecodeOffset)>) {
    match location {
        Some(ErrorLocation::Instruction {
            module,
            function,
            offset,
        }) => (Location::Module(module.clone()), Some((*function, *offset))),
        Some(ErrorLocation::Module(module)) => (Location::Module(module.clone()), None),
        // A script holds one function, which V1 reports as definition 0.
        Some(ErrorLocation::ScriptInstruction { offset }) => (
            Location::Script,
            Some((FunctionDefinitionIndex(0), *offset)),
        ),
        Some(ErrorLocation::Script) => (Location::Script, None),
        None => (Location::Undefined, None),
    }
}

/// Converts caller frames to V1's execution state, preserving their order.
/// Both formats represent a script frame with no module and definition index 0.
fn v1_execution_state(stack_trace: &[CallFrame]) -> ExecutionState {
    ExecutionState::new(
        stack_trace
            .iter()
            .map(|frame| (frame.module.clone(), frame.function, frame.offset))
            .collect(),
    )
}

/// Whether to attach a stack trace when mapping `err` to V1.
/// Returns false for stack overflow and loader errors, and true otherwise.
///
/// V1 also omits traces for other call setup failures, such as closure argument
/// mismatches and gas exhaustion. This check cannot identify those cases.
fn v1_records_execution_state(err: &VMInternalError) -> bool {
    let stack_overflow = matches!(
        err.downcast_ref::<RuntimeError>(),
        Some(RuntimeError::StackOverflow)
    );
    let code_loading = err.downcast_ref::<LoaderError>().is_some();
    !(stack_overflow || code_loading)
}

/// Maps `err` to its V1 equivalent.
///
/// Only the three types matched below have one. That is intentional: the loader
/// runs V1's verification before specializing, so any error after that point is
/// an invariant violation on a module V1 would have run. Mapping those to a V1
/// status would hide MonoMove bugs behind a plausible V1 failure.
///
/// The other two variants fall back to a status derived from
/// [`mono_move_core::ExecutionErrorKind`] in production. Tests must not count
/// either as agreeing with V1.
pub fn describe(err: &VMInternalError) -> V1Equivalent {
    if let Some(err) = err.downcast_ref::<RuntimeError>() {
        return describe_runtime_error(err);
    }
    if let Some(err) = err.downcast_ref::<LoaderError>() {
        return describe_loader_error(err);
    }
    if let Some(err) = err.downcast_ref::<MeteringError>() {
        match err {
            // V1 raises `PartialVMError::new(OUT_OF_GAS)` without a message.
            MeteringError::OutOfGas => {
                return V1Equivalent::Described(V1ErrorInfo::with_no_message(
                    StatusCode::OUT_OF_GAS,
                ));
            },
            // Falls back to the status of its kind.
            MeteringError::Interrupted => {},
        }
    }
    V1Equivalent::V1StatusUnknown
}

/// [`describe`] with a fallback when no V1 equivalent is available.
/// Callers comparing with V1 must treat the fallback as a divergence.
pub fn describe_or_fallback(err: &VMInternalError) -> V1ErrorInfo {
    fallback_info(err, describe(err))
}

/// Classifies errors that stop execution at a resource limit. Of the errors mapped
/// to `MEMORY_LIMIT_EXCEEDED`, only heap exhaustion qualifies. `AllocationTooLarge`
/// and `VecAllocSizeOverflow` depend on the size of a single allocation.
pub fn resource_limit(err: &VMInternalError) -> Option<ResourceLimit> {
    use RuntimeError as E;
    if let Some(err) = err.downcast_ref::<MeteringError>() {
        return match err {
            MeteringError::OutOfGas => Some(ResourceLimit::Gas),
            MeteringError::Interrupted => None,
        };
    }
    match err.downcast_ref::<RuntimeError>()? {
        E::StackOverflow => Some(ResourceLimit::Stack),
        E::OutOfHeapMemory { .. } => Some(ResourceLimit::Heap),
        E::ArgumentStorageRead(inner) => resource_limit(inner),
        E::AllocationTooLarge { .. }
        | E::VecAllocSizeOverflow
        | E::ArithmeticOverflow { .. }
        | E::ArithmeticUnderflow { .. }
        | E::DivisionByZero { .. }
        | E::ShiftAmountOutOfRange { .. }
        | E::ArithmeticUnderOverflow { .. }
        | E::DivisionOverflow { .. }
        | E::NegateMinOverflow { .. }
        | E::CastOutOfRange { .. }
        | E::PopFromEmptyVector
        | E::VecUnpackLengthMismatch { .. }
        | E::VectorIndexOutOfBounds { .. }
        | E::ResourceDoesNotExist { .. }
        | E::ResourceAlreadyExists { .. }
        | E::ReentrancyUnderModuleLock { .. }
        | E::ResourceAccessDuringReentrancy { .. }
        | E::EnumVariantMismatch { .. }
        | E::InvalidAbortMessage { .. }
        | E::AbortMessageTooLong { .. }
        | E::StateKeyTypeTooDeep
        | E::BCSEof
        | E::BCSInvalidUleb
        | E::BCSSequenceTooLong { .. }
        | E::BCSRemainingInput { .. }
        | E::BCSInvalidBool { .. }
        | E::BCSSignerNotDeserializable
        | E::BCSInvalidEnumTag { .. }
        | E::BCSInvalidClosure(_)
        | E::ValueNotSerializable(_)
        | E::FunctionValuesNotOrdered
        | E::MalformedStringArgument
        | E::ObjectArgumentDoesNotExist
        | E::ObjectArgumentLacksResource
        | E::InvariantViolation(_)
        | E::ResourceProvider(_)
        | E::Unsupported(_) => None,
    }
}

/// Returns details from `equivalent`, using a fallback if no V1 equivalent
/// exists. `equivalent` must be the result of [`describe`] for `err`.
/// Callers comparing with V1 must treat the fallback as a divergence.
fn fallback_info(err: &VMInternalError, equivalent: V1Equivalent) -> V1ErrorInfo {
    let status = match equivalent {
        V1Equivalent::Described(info) => return info,
        V1Equivalent::Verbatim(error) => return V1ErrorInfo::verbatim(error),
        // Execution-range codes, so the executor keeps the transaction and the
        // fee it already charged. The one exception is an interrupt, which must
        // never be kept.
        V1Equivalent::NoV1Failure => StatusCode::UNKNOWN_RUNTIME_STATUS,
        // TODO(correctness): multiple error kinds share `UNKNOWN_RUNTIME_STATUS`;
        // distinct codes would change committed transaction statuses.
        V1Equivalent::V1StatusUnknown => match err.kind() {
            ExecutionErrorKind::OutOfGas => StatusCode::OUT_OF_GAS,
            ExecutionErrorKind::LinkingError => StatusCode::LINKER_ERROR,
            // V1's status for the same interrupt. It discards the transaction.
            ExecutionErrorKind::Interrupted => StatusCode::SPECULATIVE_EXECUTION_ABORT_ERROR,
            ExecutionErrorKind::InvariantViolation
            | ExecutionErrorKind::RuntimeLimitExceeded
            | ExecutionErrorKind::InvalidOperation
            | ExecutionErrorKind::Placeholder => StatusCode::UNKNOWN_RUNTIME_STATUS,
        },
    };
    V1ErrorInfo {
        status,
        sub_status: V1SubStatus::Unmodelled,
        message: V1Message::MonoText(err.to_string()),
    }
}

/// Describes a runtime fault.
pub fn describe_runtime_error(err: &RuntimeError) -> V1Equivalent {
    use RuntimeError as E;
    V1Equivalent::Described(match err {
        // One string per operation, never mentioning the operand type: a signed
        // `Add` underflow still reports "Addition overflow".
        E::ArithmeticOverflow { op, .. }
        | E::ArithmeticUnderflow { op, .. }
        | E::ArithmeticUnderOverflow { op }
        | E::ShiftAmountOutOfRange { op, .. } => match overflow_message(*op) {
            Some(message) => V1ErrorInfo::with_message(StatusCode::ARITHMETIC_ERROR, message),
            // Only reachable if a raise site pairs an op with the wrong
            // variant. Report mono's own text rather than assert V1's.
            None => V1ErrorInfo::with_mono_message(StatusCode::ARITHMETIC_ERROR, err),
        },

        // `Mod` reports the by-zero text for its overflow case too; only `Div`
        // distinguishes the two.
        E::DivisionByZero { op: ArithOp::Mod } | E::DivisionOverflow { op: ArithOp::Mod } => {
            V1ErrorInfo::with_message(StatusCode::ARITHMETIC_ERROR, "Integer remainder by zero")
        },
        E::DivisionByZero { .. } => {
            V1ErrorInfo::with_message(StatusCode::ARITHMETIC_ERROR, "Division by zero")
        },
        E::DivisionOverflow { .. } => {
            V1ErrorInfo::with_message(StatusCode::ARITHMETIC_ERROR, "Division overflow")
        },

        E::NegateMinOverflow { .. } => {
            V1ErrorInfo::with_message(StatusCode::ARITHMETIC_ERROR, "Integer negation overflow")
        },

        E::CastOutOfRange { from, to, value } => V1ErrorInfo::with_message(
            StatusCode::ARITHMETIC_ERROR,
            cast_message(*from, *to, value),
        ),

        // Reported entirely through the sub-status; the index and length are
        // dropped.
        E::VectorIndexOutOfBounds { .. } => V1ErrorInfo::vector_error(INDEX_OUT_OF_BOUNDS),
        E::PopFromEmptyVector => V1ErrorInfo::vector_error(POP_EMPTY_VEC),
        E::VecUnpackLengthMismatch { .. } => V1ErrorInfo::vector_error(VEC_UNPACK_PARITY_MISMATCH),

        E::ResourceDoesNotExist { op, addr } => {
            V1ErrorInfo::with_message(StatusCode::MISSING_DATA, match op {
                GlobalStorageOp::MoveFrom => format!("Failed to move resource from {addr:?}"),
                GlobalStorageOp::BorrowGlobal | GlobalStorageOp::BorrowGlobalMut => {
                    format!("Failed to borrow global resource from {addr:?}")
                },
            })
        },
        E::ResourceAlreadyExists { addr } => V1ErrorInfo::with_message(
            StatusCode::RESOURCE_ALREADY_EXISTS,
            format!("Failed to move resource into {addr:?}"),
        ),

        // V1 names the module in long form.
        E::ReentrancyUnderModuleLock { module, function } => V1ErrorInfo::with_message(
            StatusCode::RUNTIME_DISPATCH_ERROR,
            format!(
                "Reentrancy disallowed: reentering `{module}` via function `{function}` \
                 (module lock is active)"
            ),
        ),
        // V1 names the struct in short form, without type arguments.
        E::ResourceAccessDuringReentrancy { module, name } => V1ErrorInfo::with_message(
            StatusCode::RUNTIME_DISPATCH_ERROR,
            format!(
                "Resource `{}::{name}` cannot be accessed because of active reentrancy of \
                 defining module.",
                module.short_str_lossless()
            ),
        ),

        // V1 names both variants ("expected enum variant Circle, found
        // Square"), which needs variant names at the fault site; mono carries
        // only the found tag. Reported with mono text rather than reproduced.
        E::EnumVariantMismatch { .. } => {
            V1ErrorInfo::with_mono_message(StatusCode::STRUCT_VARIANT_MISMATCH, err)
        },

        // Both statuses are Execution-range, so the transaction is kept and
        // charged, matching V1.
        E::InvalidAbortMessage { cause } => V1ErrorInfo::with_message(
            StatusCode::INVALID_ABORT_MESSAGE,
            format!("Invalid UTF-8 string: {cause}"),
        ),
        E::AbortMessageTooLong { len, max } => V1ErrorInfo::with_message(
            StatusCode::ABORT_MESSAGE_LIMIT_EXCEEDED,
            format!("Expected at most {max} bytes, got {len} bytes"),
        ),

        E::StackOverflow => V1ErrorInfo::with_no_message(StatusCode::CALL_STACK_OVERFLOW),
        E::OutOfHeapMemory { .. } | E::AllocationTooLarge { .. } | E::VecAllocSizeOverflow => {
            V1ErrorInfo::with_no_message(StatusCode::MEMORY_LIMIT_EXCEEDED)
        },

        E::StateKeyTypeTooDeep | E::ValueNotSerializable(_) => {
            V1ErrorInfo::with_mono_message(StatusCode::VALUE_SERIALIZATION_ERROR, err)
        },

        // The same deserializer serves entry arguments, storage reads, constant
        // pools, and natives; V1 reports each differently, and this error does
        // not record which it came from.
        E::BCSEof
        | E::BCSInvalidUleb
        | E::BCSSequenceTooLong { .. }
        | E::BCSRemainingInput { .. }
        | E::BCSInvalidBool { .. }
        | E::BCSInvalidEnumTag { .. }
        | E::BCSSignerNotDeserializable
        | E::BCSInvalidClosure(_) => return V1Equivalent::V1StatusUnknown,

        E::MalformedStringArgument
        | E::ObjectArgumentDoesNotExist
        | E::ObjectArgumentLacksResource => return V1Equivalent::V1StatusUnknown,
        E::ArgumentStorageRead(inner) => return describe(inner),

        // A feature V1 has and MonoMove does not, so V1 runs the input.
        E::Unsupported(_) => return V1Equivalent::NoV1Failure,
        // An agreed divergence: V1 orders function values, MonoMove refuses to.
        E::FunctionValuesNotOrdered => return V1Equivalent::V1StatusUnknown,

        E::InvariantViolation(_) | E::ResourceProvider(_) => {
            V1ErrorInfo::with_mono_message(StatusCode::UNKNOWN_INVARIANT_VIOLATION_ERROR, err)
        },
    })
}

/// Describes a loader fault.
fn describe_loader_error(err: &LoaderError) -> V1Equivalent {
    use LoaderError as L;
    let info = match err {
        // The address is hex without a `0x` prefix, as V1 renders it.
        L::ModuleNotFound { address, name } => V1ErrorInfo::with_message(
            StatusCode::LINKER_ERROR,
            format!(
                "Linker Error: Module {}::{} doesn't exist",
                address.to_hex(),
                name
            ),
        ),
        // A stale function value can name a function that no longer resolves.
        L::FunctionNotFound { .. } => {
            V1ErrorInfo::with_mono_message(StatusCode::FUNCTION_RESOLUTION_FAILURE, err)
        },
        // Reachable from a function value decoded from storage or a script run
        // with the wrong number of type arguments.
        L::TypeArgumentCountMismatch { .. } => {
            V1ErrorInfo::with_no_message(StatusCode::NUMBER_OF_TYPE_ARGUMENTS_MISMATCH)
        },
        // Reachable from a function value decoded from bytes.
        L::TypeArgumentConstraintNotSatisfied { .. } => {
            V1ErrorInfo::with_no_message(StatusCode::CONSTRAINT_NOT_SATISFIED)
        },
        L::ScriptDeserializationFailed { .. } => {
            V1ErrorInfo::with_mono_message(StatusCode::CODE_DESERIALIZATION_ERROR, err)
        },
        L::ScriptVerificationFailed { error } => return V1Equivalent::Verbatim(error.clone()),
        // MonoMove-only loading or lowering gaps have no corresponding V1
        // failure and therefore map to `NoV1Failure`.
        //
        // `NativeFunctionNotLoadable` is reachable only while MonoMove's native
        // registry lacks a native that V1 implements. If neither VM implements
        // it, V1 reports `MISSING_DEPENDENCY` at the call instead; that takes a
        // framework release declaring an unregistered native, so this mapping
        // does not distinguish it.
        L::NativeFunctionNotLoadable { .. }
        | L::LoweringSkipped { .. }
        | L::ResourceLayoutNotDerivable => return V1Equivalent::NoV1Failure,
        L::GlobalContext(_) | L::NativeShadowsMoveFunction { .. } | L::InvariantViolation(_) => {
            V1ErrorInfo::with_mono_message(StatusCode::UNKNOWN_INVARIANT_VIOLATION_ERROR, err)
        },
    };
    V1Equivalent::Described(info)
}

/// V1's overflow message for an add, subtract, multiply, or shift.
///
/// `None` for the other operations: they either report their own message or
/// cannot overflow.
fn overflow_message(op: ArithOp) -> Option<&'static str> {
    match op {
        ArithOp::Add => Some("Addition overflow"),
        ArithOp::Sub => Some("Subtraction overflow"),
        ArithOp::Mul => Some("Multiplication overflow"),
        ArithOp::Shl => Some("Shift Left overflow"),
        ArithOp::Shr => Some("Shift Right overflow"),
        ArithOp::Div
        | ArithOp::Mod
        | ArithOp::Negate
        | ArithOp::BitAnd
        | ArithOp::BitOr
        | ArithOp::BitXor => None,
    }
}

/// Reproduces V1's cast message. Its type names are Rust names, not Move ones,
/// so `IntTy`'s own display cannot be used.
fn cast_message(from: IntTy, to: IntTy, value: &ReportedIntValue) -> String {
    format!(
        "Cannot cast {}({}) to {}",
        cast_source_name(from, to),
        value,
        cast_target_name(to)
    )
}

/// The source type's name. The 256-bit names are unqualified except in the one
/// V1 arm that spells the source as a path, `u256` -> `i256`.
fn cast_source_name(from: IntTy, to: IntTy) -> &'static str {
    match (from, to) {
        (IntTy::U256, IntTy::I256) => "int256::U256",
        (IntTy::U256, _) => "U256",
        (IntTy::I256, _) => "I256",
        _ => primitive_name(from),
    }
}

/// The target type's name; 256-bit targets are always spelled as paths.
fn cast_target_name(to: IntTy) -> &'static str {
    match to {
        IntTy::U256 => "int256::U256",
        IntTy::I256 => "int256::I256",
        _ => primitive_name(to),
    }
}

/// The Rust primitive name for the fixed-width types.
fn primitive_name(ty: IntTy) -> &'static str {
    match ty {
        IntTy::U8 => "u8",
        IntTy::U16 => "u16",
        IntTy::U32 => "u32",
        IntTy::U64 => "u64",
        IntTy::U128 => "u128",
        IntTy::I8 => "i8",
        IntTy::I16 => "i16",
        IntTy::I32 => "i32",
        IntTy::I64 => "i64",
        IntTy::I128 => "i128",
        // Unreachable: the 256-bit spelling depends on the position, so callers
        // resolve it before delegating here.
        IntTy::U256 => "U256",
        IntTy::I256 => "I256",
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use move_binary_format::errors::PartialVMError;
    use move_core_types::{
        account_address::AccountAddress, ident_str, int256::I256, language_storage::ModuleId,
    };

    /// The mapping for an error V1 has a counterpart for.
    fn described(err: &RuntimeError) -> V1ErrorInfo {
        match describe_runtime_error(err) {
            V1Equivalent::Described(info) => info,
            _ => panic!("expected a V1 counterpart for {err}"),
        }
    }

    fn message_of(err: &RuntimeError) -> String {
        described(err)
            .message
            .text()
            .expect("this error carries a V1 message")
            .to_string()
    }

    /// A script's locations map to V1's script location, with the script's
    /// one function as definition 0.
    #[test]
    fn script_locations_map_to_v1_script() {
        assert_eq!(
            v1_location(Some(&ErrorLocation::ScriptInstruction { offset: 7 })),
            (Location::Script, Some((FunctionDefinitionIndex(0), 7)))
        );
        assert_eq!(
            v1_location(Some(&ErrorLocation::Script)),
            (Location::Script, None)
        );
    }

    #[test]
    fn arithmetic_messages_match_v1() {
        let cases = [
            (
                RuntimeError::ArithmeticUnderOverflow { op: ArithOp::Add },
                "Addition overflow",
            ),
            (
                RuntimeError::ArithmeticUnderOverflow { op: ArithOp::Sub },
                "Subtraction overflow",
            ),
            (
                RuntimeError::ArithmeticUnderOverflow { op: ArithOp::Mul },
                "Multiplication overflow",
            ),
            (
                RuntimeError::DivisionByZero { op: ArithOp::Div },
                "Division by zero",
            ),
            (
                RuntimeError::DivisionOverflow { op: ArithOp::Div },
                "Division overflow",
            ),
            (
                RuntimeError::DivisionByZero { op: ArithOp::Mod },
                "Integer remainder by zero",
            ),
            (
                RuntimeError::NegateMinOverflow { ty: IntTy::I64 },
                "Integer negation overflow",
            ),
            (
                RuntimeError::ShiftAmountOutOfRange {
                    op: ArithOp::Shl,
                    ty: IntTy::U64,
                    shift_amount: 64,
                    bit_width: 64,
                },
                "Shift Left overflow",
            ),
            (
                RuntimeError::ShiftAmountOutOfRange {
                    op: ArithOp::Shr,
                    ty: IntTy::U64,
                    shift_amount: 64,
                    bit_width: 64,
                },
                "Shift Right overflow",
            ),
        ];
        for (err, expected) in cases {
            assert_eq!(message_of(&err), expected);
            let info = described(&err);
            assert_eq!(info.status, StatusCode::ARITHMETIC_ERROR);
            assert_eq!(info.sub_status, V1SubStatus::Absent);
        }
    }

    /// The type-carrying variants must describe identically to the type-less
    /// ones, since V1's message ignores the operand type.
    #[test]
    fn specialized_arithmetic_matches_polymorphic() {
        assert_eq!(
            message_of(&RuntimeError::ArithmeticOverflow {
                op: ArithOp::Add,
                ty: IntTy::U64
            }),
            "Addition overflow"
        );
        assert_eq!(
            message_of(&RuntimeError::ArithmeticUnderflow {
                op: ArithOp::Sub,
                ty: IntTy::U64
            }),
            "Subtraction overflow"
        );
    }

    /// `Mod` reports the by-zero text even for `MIN % -1`.
    #[test]
    fn remainder_overflow_reports_by_zero_text() {
        assert_eq!(
            message_of(&RuntimeError::DivisionOverflow { op: ArithOp::Mod }),
            "Integer remainder by zero"
        );
    }

    /// Cast messages embed the operand and use Rust type names, whose 256-bit
    /// spelling differs between the source and target positions.
    #[test]
    fn cast_messages_match_v1() {
        let cast = |from, to, value: ReportedIntValue| {
            message_of(&RuntimeError::CastOutOfRange { from, to, value })
        };
        assert_eq!(
            cast(IntTy::I8, IntTy::U8, ReportedIntValue::from(-1i8)),
            "Cannot cast i8(-1) to u8"
        );
        assert_eq!(
            cast(
                IntTy::U64,
                IntTy::I64,
                ReportedIntValue::from(9223372036854775808u64)
            ),
            "Cannot cast u64(9223372036854775808) to i64"
        );
        assert_eq!(
            cast(
                IntTy::I256,
                IntTy::U256,
                ReportedIntValue::from(I256::from(-1i8))
            ),
            "Cannot cast I256(-1) to int256::U256"
        );
        assert_eq!(
            cast(IntTy::U256, IntTy::I256, ReportedIntValue::from(2u8)),
            "Cannot cast int256::U256(2) to int256::I256"
        );
    }

    /// Addresses render as padded hex, not the `0x1` short form.
    #[test]
    fn global_storage_messages_match_v1() {
        let addr = AccountAddress::ONE;
        let expected_addr = "0000000000000000000000000000000000000000000000000000000000000001";
        assert_eq!(
            message_of(&RuntimeError::ResourceDoesNotExist {
                op: GlobalStorageOp::BorrowGlobal,
                addr
            }),
            format!("Failed to borrow global resource from {expected_addr}")
        );
        assert_eq!(
            message_of(&RuntimeError::ResourceDoesNotExist {
                op: GlobalStorageOp::MoveFrom,
                addr
            }),
            format!("Failed to move resource from {expected_addr}")
        );
        let already_exists = RuntimeError::ResourceAlreadyExists { addr };
        assert_eq!(
            message_of(&already_exists),
            format!("Failed to move resource into {expected_addr}")
        );
        assert_eq!(
            described(&already_exists).status,
            StatusCode::RESOURCE_ALREADY_EXISTS
        );
    }

    /// Both reentrancy errors reproduce V1's text: the module in long form for
    /// the lock error, the struct in short form for the resource error.
    #[test]
    fn reentrancy_messages_match_v1() {
        let module = || {
            Box::new(ModuleId::new(
                AccountAddress::from_hex_literal("0x42").unwrap(),
                ident_str!("caller").to_owned(),
            ))
        };
        let lock = described(&RuntimeError::ReentrancyUnderModuleLock {
            module: module(),
            function: ident_str!("do_something").to_owned(),
        });
        assert_eq!(lock.status, StatusCode::RUNTIME_DISPATCH_ERROR);
        assert_eq!(
            lock.message.text(),
            Some(
                "Reentrancy disallowed: reentering \
                 `0000000000000000000000000000000000000000000000000000000000000042::caller` \
                 via function `do_something` (module lock is active)"
            )
        );

        let resource = described(&RuntimeError::ResourceAccessDuringReentrancy {
            module: module(),
            name: ident_str!("R").to_owned(),
        });
        assert_eq!(resource.status, StatusCode::RUNTIME_DISPATCH_ERROR);
        assert_eq!(
            resource.message.text(),
            Some(
                "Resource `0x42::caller::R` cannot be accessed because of active reentrancy \
                 of defining module."
            )
        );
    }

    /// Vector faults report through the sub-status and carry no message.
    #[test]
    fn vector_errors_describe_by_sub_status() {
        let cases = [
            (
                RuntimeError::VectorIndexOutOfBounds {
                    op: mono_move_runtime::VecOp::Borrow,
                    idx: 3,
                    len: 1,
                },
                INDEX_OUT_OF_BOUNDS,
            ),
            (RuntimeError::PopFromEmptyVector, POP_EMPTY_VEC),
            (
                RuntimeError::VecUnpackLengthMismatch {
                    expected: 2,
                    actual: 3,
                },
                VEC_UNPACK_PARITY_MISMATCH,
            ),
        ];
        for (err, expected_sub_status) in cases {
            let info = described(&err);
            assert_eq!(info.status, StatusCode::VECTOR_OPERATION_ERROR);
            assert_eq!(info.sub_status, V1SubStatus::Known(expected_sub_status));
            assert_eq!(info.message, V1Message::Absent);
        }
    }

    /// Errors that V1 reports without a message remain message-free.
    #[test]
    fn message_less_errors_stay_message_less() {
        for (err, expected_status) in [
            (RuntimeError::StackOverflow, StatusCode::CALL_STACK_OVERFLOW),
            (
                RuntimeError::OutOfHeapMemory { requested: 64 },
                StatusCode::MEMORY_LIMIT_EXCEEDED,
            ),
        ] {
            let info = described(&err);
            assert_eq!(info.status, expected_status);
            assert_eq!(info.message, V1Message::Absent);
        }
        let gas = VMInternalError::new(MeteringError::OutOfGas);
        let V1Equivalent::Described(info) = describe(&gas) else {
            panic!("gas exhaustion has a V1 counterpart");
        };
        assert_eq!(info.status, StatusCode::OUT_OF_GAS);
        assert_eq!(info.message, V1Message::Absent);
    }

    #[test]
    fn resource_limits_are_stack_heap_and_gas_exhaustion() {
        let limit_of = |err: VMInternalError| resource_limit(&err);
        assert_eq!(
            limit_of(VMInternalError::new(RuntimeError::StackOverflow)),
            Some(ResourceLimit::Stack)
        );
        assert_eq!(
            limit_of(VMInternalError::new(RuntimeError::OutOfHeapMemory {
                requested: 64
            })),
            Some(ResourceLimit::Heap)
        );
        assert_eq!(
            limit_of(VMInternalError::new(RuntimeError::ArgumentStorageRead(
                VMInternalError::new(RuntimeError::OutOfHeapMemory { requested: 64 })
            ))),
            Some(ResourceLimit::Heap)
        );
        assert_eq!(
            limit_of(VMInternalError::new(MeteringError::OutOfGas)),
            Some(ResourceLimit::Gas)
        );
        assert_eq!(
            limit_of(VMInternalError::new(MeteringError::Interrupted)),
            None
        );
        assert_eq!(
            limit_of(VMInternalError::new(RuntimeError::AllocationTooLarge {
                requested: 1 << 40
            })),
            None
        );
        assert_eq!(
            limit_of(VMInternalError::new(RuntimeError::VecAllocSizeOverflow)),
            None
        );
        assert_eq!(
            limit_of(VMInternalError::new(RuntimeError::DivisionByZero {
                op: ArithOp::Div
            })),
            None
        );
        assert_eq!(
            limit_of(VMInternalError::new(LoaderError::ModuleNotFound {
                address: AccountAddress::ONE,
                name: "gone".to_string(),
            })),
            None
        );
    }

    /// An interrupt gets V1's speculative-abort status, which is never kept.
    #[test]
    fn interrupt_maps_to_speculative_abort() {
        let err = VMInternalError::new(MeteringError::Interrupted);
        assert_eq!(
            describe_or_fallback(&err).status,
            StatusCode::SPECULATIVE_EXECUTION_ABORT_ERROR
        );
    }

    /// Stack overflow and loader errors omit execution state; heap exhaustion
    /// includes it.
    #[test]
    fn call_setup_failures_have_no_execution_state() {
        assert!(!v1_records_execution_state(&VMInternalError::new(
            RuntimeError::StackOverflow
        )));
        assert!(!v1_records_execution_state(&VMInternalError::new(
            LoaderError::ModuleNotFound {
                address: AccountAddress::ONE,
                name: "gone".to_string(),
            }
        )));
        assert!(v1_records_execution_state(&VMInternalError::new(
            RuntimeError::OutOfHeapMemory { requested: 64 }
        )));
    }

    #[test]
    fn abort_message_errors_match_v1() {
        let cause = String::from_utf8(vec![0xFF])
            .expect_err("0xff is not valid UTF-8")
            .utf8_error();
        let invalid = RuntimeError::InvalidAbortMessage { cause };
        assert_eq!(
            message_of(&invalid),
            "Invalid UTF-8 string: invalid utf-8 sequence of 1 bytes from index 0"
        );
        assert_eq!(
            described(&invalid).status,
            StatusCode::INVALID_ABORT_MESSAGE
        );

        let too_long = RuntimeError::AbortMessageTooLong {
            len: 1025,
            max: 1024,
        };
        assert_eq!(
            message_of(&too_long),
            "Expected at most 1024 bytes, got 1025 bytes"
        );
        assert_eq!(
            described(&too_long).status,
            StatusCode::ABORT_MESSAGE_LIMIT_EXCEEDED
        );
    }

    #[test]
    fn module_not_found_matches_v1_linker_message() {
        let V1Equivalent::Described(info) = describe_loader_error(&LoaderError::ModuleNotFound {
            address: AccountAddress::from_hex_literal("0x99").expect("valid address"),
            name: "test_enum".to_string(),
        }) else {
            panic!("a missing module is a V1 linker error");
        };
        assert_eq!(info.status, StatusCode::LINKER_ERROR);
        assert_eq!(
            info.message.text().expect("linker errors carry a message"),
            "Linker Error: Module \
             0000000000000000000000000000000000000000000000000000000000000099::test_enum \
             doesn't exist"
        );
    }

    /// A callee load failure is attributed to the call instruction, while V1
    /// names the caller's module without an offset. Both persist identically
    /// only while no load failure maps to an execution status: V1's
    /// offset-less execution status persists as `ExecutionFailure { Script, 0,
    /// 0 }`, whereas MonoMove's would persist the real call site. `OUT_OF_GAS`
    /// is exempt because `keep_or_discard` persists both shapes as `OutOfGas`.
    #[test]
    fn load_failures_do_not_map_to_execution_statuses() {
        use mono_move_loader::LoaderInvariantViolation;
        use move_core_types::vm_status::StatusType;

        let address = AccountAddress::ONE;
        let cases = [
            LoaderError::ModuleNotFound {
                address,
                name: "m".to_string(),
            },
            LoaderError::FunctionNotFound {
                address,
                module: "m".to_string(),
                name: "f".to_string(),
            },
            LoaderError::TypeArgumentCountMismatch {
                address,
                module: "m".to_string(),
                name: "f".to_string(),
                expected: 0,
                got: 1,
            },
            LoaderError::TypeArgumentConstraintNotSatisfied {
                address,
                module: "m".to_string(),
                name: "f".to_string(),
            },
            LoaderError::NativeFunctionNotLoadable {
                address,
                module: "m".to_string(),
                name: "f".to_string(),
            },
            LoaderError::LoweringSkipped { reason: "nominal" },
            LoaderError::ResourceLayoutNotDerivable,
            LoaderError::ScriptDeserializationFailed {
                message: "truncated".to_string(),
            },
            LoaderError::ScriptVerificationFailed {
                error: PartialVMError::new(StatusCode::MISSING_DEPENDENCY).finish(Location::Script),
            },
            LoaderError::GlobalContext(std::fmt::Error.into()),
            LoaderError::NativeShadowsMoveFunction {
                address: AccountAddress::ONE,
                module: "m".to_string(),
                name: "f".to_string(),
            },
            LoaderError::InvariantViolation(LoaderInvariantViolation::EntryAlreadyExists),
            LoaderError::InvariantViolation(LoaderInvariantViolation::MicroOpVerificationFailed {
                errors: vec![mono_move_core::VerificationError {
                    func_name: "f".to_string(),
                    pc: Some(0),
                    message: "frame access out of bounds".to_string(),
                }],
            }),
        ];
        for err in &cases {
            // Exhaustive, so a new variant must be added to `cases`.
            match err {
                LoaderError::ModuleNotFound { .. }
                | LoaderError::FunctionNotFound { .. }
                | LoaderError::TypeArgumentCountMismatch { .. }
                | LoaderError::TypeArgumentConstraintNotSatisfied { .. }
                | LoaderError::NativeFunctionNotLoadable { .. }
                | LoaderError::LoweringSkipped { .. }
                | LoaderError::ResourceLayoutNotDerivable
                | LoaderError::ScriptDeserializationFailed { .. }
                | LoaderError::ScriptVerificationFailed { .. }
                | LoaderError::GlobalContext(_)
                | LoaderError::NativeShadowsMoveFunction { .. }
                | LoaderError::InvariantViolation(_) => {},
            }
            let status = match describe_loader_error(err) {
                V1Equivalent::Described(info) => info.status,
                V1Equivalent::Verbatim(error) => error.major_status(),
                // V1 does not fail here, so there is no V1 status to persist
                // differently from.
                V1Equivalent::NoV1Failure | V1Equivalent::V1StatusUnknown => continue,
            };
            assert_ne!(status.status_type(), StatusType::Execution, "{err}");
        }
    }

    #[test]
    fn v2_only_faults_report_no_v1_failure() {
        assert!(matches!(
            describe_loader_error(&LoaderError::LoweringSkipped { reason: "nominal" }),
            V1Equivalent::NoV1Failure
        ));
        assert!(matches!(
            describe_loader_error(&LoaderError::NativeFunctionNotLoadable {
                address: AccountAddress::ONE,
                module: "vector".to_string(),
                name: "length".to_string(),
            }),
            V1Equivalent::NoV1Failure
        ));
    }

    #[test]
    fn ambiguous_deserialization_errors_leave_the_v1_status_unknown() {
        assert!(matches!(
            describe_runtime_error(&RuntimeError::BCSEof),
            V1Equivalent::V1StatusUnknown
        ));
    }

    /// Messages that cannot reproduce V1 are excluded from message comparisons.
    #[test]
    fn unreproducible_messages_use_mono_text() {
        let mono_text = described(&RuntimeError::EnumVariantMismatch { tag: 2 });
        assert_eq!(mono_text.status, StatusCode::STRUCT_VARIANT_MISMATCH);
        assert!(!mono_text.message.is_comparable());
        assert!(matches!(mono_text.message, V1Message::MonoText(_)));

        // A reproduced message, and the absence of one, are both comparable.
        let verbatim = described(&RuntimeError::DivisionByZero { op: ArithOp::Div });
        assert!(verbatim.message.is_comparable());
        assert!(described(&RuntimeError::StackOverflow)
            .message
            .is_comparable());
    }

    #[test]
    fn describe_downcasts_each_subsystem() {
        let runtime = VMInternalError::new(RuntimeError::DivisionByZero { op: ArithOp::Div });
        let V1Equivalent::Described(runtime) = describe(&runtime) else {
            panic!("runtime errors are mapped");
        };
        assert_eq!(runtime.status, StatusCode::ARITHMETIC_ERROR);

        let loader = VMInternalError::new(LoaderError::ModuleNotFound {
            address: AccountAddress::ONE,
            name: "missing".to_string(),
        });
        let V1Equivalent::Described(loader) = describe(&loader) else {
            panic!("loader errors are mapped");
        };
        assert_eq!(loader.status, StatusCode::LINKER_ERROR);
    }

    fn module() -> ModuleId {
        ModuleId::new(AccountAddress::ONE, ident_str!("m").to_owned())
    }

    fn at_instruction(err: RuntimeError) -> VMInternalError {
        VMInternalError::new(err).at(ErrorLocation::Instruction {
            module: module(),
            function: FunctionDefinitionIndex(3),
            offset: 7,
        })
    }

    /// An abort is exact, with its offset and, on request, the stack trace.
    #[test]
    fn v1_vm_error_reports_an_abort_exactly() {
        let stack_trace = [CallFrame {
            module: Some(module()),
            function: FunctionDefinitionIndex(1),
            offset: 2,
        }];
        let abort = |with_execution_state| {
            v1_vm_error(
                MonoFailure::Abort {
                    code: 42,
                    message: None,
                    location: AbortLocation::Module(module()),
                    offset: Some((FunctionDefinitionIndex(3), 7)),
                    stack_trace: &stack_trace,
                },
                with_execution_state,
            )
        };
        let (error, exact) = abort(true);
        assert!(exact);
        assert_eq!(error.major_status(), StatusCode::ABORTED);
        assert_eq!(error.sub_status(), Some(42));
        assert_eq!(error.location(), &Location::Module(module()));
        assert_eq!(error.offsets(), &[(FunctionDefinitionIndex(3), 7)]);
        assert!(error.exec_state().is_some());
        assert!(abort(false).0.exec_state().is_none());
    }

    #[test]
    fn v1_vm_error_is_exact_only_for_a_known_v1_status() {
        let (error, exact) = v1_vm_error(
            MonoFailure::Error(&at_instruction(RuntimeError::PopFromEmptyVector)),
            false,
        );
        assert!(exact);
        assert_eq!(error.major_status(), StatusCode::VECTOR_OPERATION_ERROR);
        assert_eq!(error.sub_status(), Some(POP_EMPTY_VEC));
        assert_eq!(error.offsets(), &[(FunctionDefinitionIndex(3), 7)]);

        // V1 reports a sub-status MonoMove does not model.
        let (_, exact) = v1_vm_error(
            MonoFailure::Error(&at_instruction(RuntimeError::EnumVariantMismatch {
                tag: 2,
            })),
            false,
        );
        assert!(!exact);

        // V1's status depends on where the bytes came from.
        let (error, exact) = v1_vm_error(
            MonoFailure::Error(&at_instruction(RuntimeError::BCSEof)),
            false,
        );
        assert!(!exact);
        assert_eq!(error.major_status(), StatusCode::UNKNOWN_RUNTIME_STATUS);

        // A known status without a location.
        let (error, exact) = v1_vm_error(
            MonoFailure::Error(&VMInternalError::new(RuntimeError::PopFromEmptyVector)),
            false,
        );
        assert!(!exact);
        assert_eq!(error.location(), &Location::Undefined);
    }
}
