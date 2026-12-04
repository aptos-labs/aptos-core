// Copyright (c) Aptos Foundation
// Licensed pursuant to the Innovation-Enabling Source Code License, available at https://github.com/aptos-labs/aptos-core/blob/main/LICENSE

//! Interpreter-internal error types.

use mono_move_core::{
    BytecodeOffset, ExecutionErrorKind, FunctionDefinitionIndex, IntTy, IntoExecutionError,
    NoLayout, ResourceProviderError, VMInternalError,
};
use move_core_types::{
    account_address::AccountAddress,
    identifier::Identifier,
    int256::{I256, U256},
    language_storage::ModuleId,
    vm_status::AbortLocation,
};
use std::{fmt, str::Utf8Error};
use thiserror::Error;

#[derive(Debug, Error)]
pub enum RuntimeError {
    #[error("{op}.{ty}: overflow")]
    ArithmeticOverflow { op: ArithOp, ty: IntTy },

    #[error("{op}.{ty}: underflow")]
    ArithmeticUnderflow { op: ArithOp, ty: IntTy },

    #[error("{op}: division by zero")]
    DivisionByZero { op: ArithOp },

    #[error("{op}: MIN divided by -1 overflows")]
    DivisionOverflow { op: ArithOp },

    #[error("{op}.{ty}: shift amount {shift_amount} >= bit width {bit_width}")]
    ShiftAmountOutOfRange {
        op: ArithOp,
        ty: IntTy,
        shift_amount: u8,
        bit_width: u32,
    },

    #[error("{op}: under/overflow")]
    ArithmeticUnderOverflow { op: ArithOp },

    #[error("Negate.{ty}: Negate of MIN overflows")]
    NegateMinOverflow { ty: IntTy },

    #[error("Cast.{from}->{to}: value {value} out of range for {to}")]
    CastOutOfRange {
        from: IntTy,
        to: IntTy,
        value: ReportedIntValue,
    },

    #[error("VecPopBack on empty vector")]
    PopFromEmptyVector,

    #[error("VecUnpack: expected {expected} elements, vector has {actual}")]
    VecUnpackLengthMismatch { expected: u64, actual: u64 },

    #[error("{op} index out of bounds: idx={idx} len={len}")]
    VectorIndexOutOfBounds { op: VecOp, idx: u64, len: u64 },

    #[error("{op}: resource does not exist at {addr}")]
    ResourceDoesNotExist {
        op: GlobalStorageOp,
        addr: AccountAddress,
    },

    #[error("MoveTo: resource already exists at {addr}")]
    ResourceAlreadyExists { addr: AccountAddress },

    /// A call to `function` was rejected because it would re-enter `module`
    /// while a module lock was held.
    #[error(
        "call: `{}::{function}` re-enters its module while a module lock is active",
        .module.short_str_lossless()
    )]
    ReentrancyUnderModuleLock {
        module: Box<ModuleId>,
        function: Identifier,
    },

    /// A resource operation was rejected because its defining module was
    /// re-entered.
    #[error(
        "resource `{}::{name}` is locked while its module is re-entered",
        .module.short_str_lossless()
    )]
    ResourceAccessDuringReentrancy {
        module: Box<ModuleId>,
        name: Identifier,
    },

    #[error("enum variant mismatch: runtime variant tag {tag} is not the expected variant")]
    EnumVariantMismatch { tag: u64 },

    #[error("stack overflow")]
    StackOverflow,

    // TODO(cleanup): also report how many bytes were free after GC.
    #[error("out of heap memory after GC (requested {requested} bytes)")]
    OutOfHeapMemory { requested: usize },

    #[error("heap_alloc: size {requested} exceeds maximum single allocation size")]
    AllocationTooLarge { requested: usize },

    #[error("alloc_vec: size overflow")]
    VecAllocSizeOverflow,

    #[error("AbortMsg: message is not valid UTF-8: {cause}")]
    InvalidAbortMessage { cause: Utf8Error },

    #[error("AbortMsg: message size {len} exceeds maximum {max}")]
    AbortMessageTooLong { len: usize, max: usize },

    #[error("resource type is too deeply nested to encode as a state key")]
    StateKeyTypeTooDeep,

    /// A value V1 refuses to serialize, such as a closure over a function that
    /// is not persistent.
    #[error("BCS serialize: {0}")]
    ValueNotSerializable(&'static str),

    /// Ordering reached a function value. V1 orders function values; MonoMove
    /// refuses to, by design.
    #[error("function values cannot be ordered")]
    FunctionValuesNotOrdered,

    #[error("invariant violation: {0}")]
    InvariantViolation(#[from] RuntimeInvariantViolation),

    #[error("resource provider: {0}")]
    ResourceProvider(#[from] ResourceProviderError),

    #[error("BCS deserialize: unexpected end of input")]
    BCSEof,

    #[error("BCS deserialize: malformed ULEB128 length")]
    BCSInvalidUleb,

    #[error("BCS deserialize: sequence length {len} exceeds maximum")]
    BCSSequenceTooLong { len: u64 },

    #[error("BCS deserialize: {remaining} trailing byte(s) after value")]
    BCSRemainingInput { remaining: usize },

    #[error("BCS deserialize: non-canonical bool byte {byte}")]
    BCSInvalidBool { byte: u8 },

    #[error("BCS deserialize: enum tag {tag} out of range for {variant_count} variants")]
    BCSInvalidEnumTag { tag: u64, variant_count: usize },

    #[error("BCS deserialize: cannot deserialize a signer")]
    BCSSignerNotDeserializable,

    #[error("BCS deserialize: malformed function value ({0})")]
    BCSInvalidClosure(&'static str),

    /// A `String` argument is not valid UTF-8.
    #[error("argument check: a `String` is not valid UTF-8")]
    MalformedStringArgument,

    /// An `Object` argument names an address holding no object.
    #[error("argument check: no object at the `Object` argument's address")]
    ObjectArgumentDoesNotExist,

    /// An `Object<T>` argument names an object holding no `T`.
    #[error("argument check: the `Object` argument's address holds no resource of its type")]
    ObjectArgumentLacksResource,

    /// A storage read while checking an `Object` argument failed.
    #[error("storage read failure during `Object` argument check: {0}")]
    ArgumentStorageRead(VMInternalError),

    #[error("unsupported: {0}")]
    Unsupported(&'static str),
}

// `AllocationError` embeds a `RuntimeError` by value, so `AllocationResult<T>`
// is at least this wide. Box any payload that would grow or over-align the
// enum.
const _: () = assert!(std::mem::size_of::<RuntimeError>() <= 48);
const _: () = assert!(std::mem::align_of::<RuntimeError>() <= 8);

impl RuntimeError {
    /// Whether the error faults the BCS bytes being decoded, rather than the
    /// VM or its limits.
    pub fn is_bcs_decode_error(&self) -> bool {
        use RuntimeError::*;
        match self {
            BCSEof
            | BCSInvalidUleb
            | BCSSequenceTooLong { .. }
            | BCSRemainingInput { .. }
            | BCSInvalidBool { .. }
            | BCSSignerNotDeserializable
            | BCSInvalidEnumTag { .. }
            | BCSInvalidClosure(_) => true,

            MalformedStringArgument
            | ObjectArgumentDoesNotExist
            | ObjectArgumentLacksResource
            | ArgumentStorageRead(_)
            | ArithmeticOverflow { .. }
            | ArithmeticUnderflow { .. }
            | DivisionByZero { .. }
            | ShiftAmountOutOfRange { .. }
            | ArithmeticUnderOverflow { .. }
            | DivisionOverflow { .. }
            | NegateMinOverflow { .. }
            | CastOutOfRange { .. }
            | PopFromEmptyVector
            | VecUnpackLengthMismatch { .. }
            | VectorIndexOutOfBounds { .. }
            | ResourceDoesNotExist { .. }
            | ResourceAlreadyExists { .. }
            | ReentrancyUnderModuleLock { .. }
            | ResourceAccessDuringReentrancy { .. }
            | EnumVariantMismatch { .. }
            | StackOverflow
            | OutOfHeapMemory { .. }
            | AllocationTooLarge { .. }
            | VecAllocSizeOverflow
            | InvalidAbortMessage { .. }
            | AbortMessageTooLong { .. }
            | StateKeyTypeTooDeep
            | ValueNotSerializable(_)
            | FunctionValuesNotOrdered
            | InvariantViolation(_)
            | ResourceProvider(
                ResourceProviderError::InvariantViolation(_)
                | ResourceProviderError::Interrupted
                | ResourceProviderError::TypeTooLarge,
            )
            | Unsupported(_) => false,
        }
    }
}

impl IntoExecutionError for RuntimeError {
    fn kind(&self) -> ExecutionErrorKind {
        use RuntimeError::*;
        match self {
            ArithmeticOverflow { .. }
            | ArithmeticUnderflow { .. }
            | DivisionByZero { .. }
            | DivisionOverflow { .. }
            | ShiftAmountOutOfRange { .. }
            | ArithmeticUnderOverflow { .. }
            | NegateMinOverflow { .. }
            | CastOutOfRange { .. }
            | PopFromEmptyVector
            | VecUnpackLengthMismatch { .. }
            | VectorIndexOutOfBounds { .. }
            | InvalidAbortMessage { .. }
            | ResourceDoesNotExist { .. }
            | ResourceAlreadyExists { .. }
            | ReentrancyUnderModuleLock { .. }
            | ResourceAccessDuringReentrancy { .. }
            | EnumVariantMismatch { .. }
            | ValueNotSerializable(_)
            | FunctionValuesNotOrdered => ExecutionErrorKind::InvalidOperation,

            StackOverflow
            | OutOfHeapMemory { .. }
            | AllocationTooLarge { .. }
            | VecAllocSizeOverflow
            | AbortMessageTooLong { .. }
            | StateKeyTypeTooDeep => ExecutionErrorKind::RuntimeLimitExceeded,

            BCSEof
            | BCSInvalidUleb
            | BCSSequenceTooLong { .. }
            | BCSRemainingInput { .. }
            | BCSInvalidBool { .. }
            | BCSSignerNotDeserializable
            | BCSInvalidEnumTag { .. }
            | BCSInvalidClosure(_)
            | MalformedStringArgument
            | ObjectArgumentDoesNotExist
            | ObjectArgumentLacksResource => ExecutionErrorKind::InvalidOperation,
            ArgumentStorageRead(err) => err.kind(),

            Unsupported(_) => ExecutionErrorKind::InvariantViolation,

            InvariantViolation(_) => ExecutionErrorKind::InvariantViolation,
            ResourceProvider(e) => e.kind(),
        }
    }
}

/// A Move integer value, widened to the signedness-appropriate 256-bit type.
/// Both variants are needed: no one type spans `I256::MIN ..= U256::MAX`.
///
/// Built to report a faulting operand in a [`RuntimeError`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ReportedIntValue {
    Unsigned(Box<U256>),
    Signed(Box<I256>),
}

// Both variants box their payload so the enum stays pointer-sized and
// pointer-aligned. The 256-bit types are 16-byte aligned, so an inline payload
// would over-align every enum carrying one.
const _: () = assert!(std::mem::size_of::<ReportedIntValue>() == 16);
const _: () = assert!(std::mem::align_of::<ReportedIntValue>() == 8);

impl fmt::Display for ReportedIntValue {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            ReportedIntValue::Unsigned(value) => write!(f, "{value}"),
            ReportedIntValue::Signed(value) => write!(f, "{value}"),
        }
    }
}

// Widens each Move integer type into [`ReportedIntValue`]. Unsigned types go through
// `U256` and signed through `I256`: both directions are infallible, whereas
// `U256: From<iN>` panics on negatives.
macro_rules! impl_int_value_from {
    ($($unsigned:ty),* ; $($signed:ty),*) => {
        $(
            impl From<$unsigned> for ReportedIntValue {
                fn from(value: $unsigned) -> Self {
                    ReportedIntValue::Unsigned(Box::new(U256::from(value)))
                }
            }
        )*
        $(
            impl From<$signed> for ReportedIntValue {
                fn from(value: $signed) -> Self {
                    ReportedIntValue::Signed(Box::new(I256::from(value)))
                }
            }
        )*
    };
}

impl_int_value_from!(u8, u16, u32, u64, u128, U256; i8, i16, i32, i64, i128, I256);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Signedness {
    Signed,
    Unsigned,
}

impl fmt::Display for Signedness {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Signedness::Signed => write!(f, "signed"),
            Signedness::Unsigned => write!(f, "unsigned"),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ArithOp {
    Add,
    Sub,
    Mul,
    Div,
    Mod,
    Shl,
    Shr,
    Negate,
    BitAnd,
    BitOr,
    BitXor,
}

impl fmt::Display for ArithOp {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            ArithOp::Add => write!(f, "Add"),
            ArithOp::Sub => write!(f, "Sub"),
            ArithOp::Mul => write!(f, "Mul"),
            ArithOp::Div => write!(f, "Div"),
            ArithOp::Mod => write!(f, "Mod"),
            ArithOp::Shl => write!(f, "Shl"),
            ArithOp::Shr => write!(f, "Shr"),
            ArithOp::Negate => write!(f, "Negate"),
            ArithOp::BitAnd => write!(f, "BitAnd"),
            ArithOp::BitOr => write!(f, "BitOr"),
            ArithOp::BitXor => write!(f, "BitXor"),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum VecOp {
    LoadElem,
    StoreElem,
    Borrow,
    Swap,
}

impl fmt::Display for VecOp {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            VecOp::LoadElem => write!(f, "VecLoadElem"),
            VecOp::StoreElem => write!(f, "VecStoreElem"),
            VecOp::Borrow => write!(f, "VecBorrow"),
            VecOp::Swap => write!(f, "VecSwap"),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum GlobalStorageOp {
    BorrowGlobal,
    BorrowGlobalMut,
    MoveFrom,
}

impl fmt::Display for GlobalStorageOp {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            GlobalStorageOp::BorrowGlobal => write!(f, "BorrowGlobal"),
            GlobalStorageOp::BorrowGlobalMut => write!(f, "BorrowGlobalMut"),
            GlobalStorageOp::MoveFrom => write!(f, "MoveFrom"),
        }
    }
}

/// Conditions that should never occur if the compiler, verifier, and
/// runtime maintain their invariants. Surfaced rather than panicked so
/// callers can produce a clean per-transaction outcome and alert
/// operationally on `ExecutionErrorKind::InvariantViolation`.
#[derive(Debug, Error)]
pub enum RuntimeInvariantViolation {
    #[error("pc out of bounds: pc={pc} but function {func_name} has {code_len} instructions")]
    PcOutOfBounds {
        pc: usize,
        func_name: String,
        code_len: usize,
    },

    /// An int op was dispatched to a type the op is not defined for
    /// (e.g. bitwise on signed, shift on signed, negate on unsigned).
    #[error("Int{op} on a {signedness} value is invalid")]
    OperationNotSupportedForType { op: ArithOp, signedness: Signedness },

    #[error("alloc_obj called with non-allocatable descriptor {descriptor_id}")]
    NonAllocatableDescriptor { descriptor_id: u32 },

    #[error("descriptor {descriptor_id} not found in descriptor table")]
    DescriptorNotFound { descriptor_id: u32 },

    #[error("type has no published layout")]
    ValueLayoutNotFound,

    /// A Rust value placed as a call argument does not match its parameter's
    /// layout. This is an invariant violation as the caller is expected to
    /// ensure matching.
    #[error("call argument mismatch: {0}")]
    CallArgMismatch(String),

    #[error("unreachable: {0}")]
    Unreachable(String),

    #[error("GC scan: invalid object size {size} (expected non-zero, MAX_ALIGN-byte aligned)")]
    GcInvalidObjectSize { size: usize },

    #[error("GC found forwarding marker in to-space")]
    GcForwardingMarkerInToSpace,

    #[error("grow_vec_ref called on a null (empty) vector")]
    GrowNullVector,

    #[error("CallClosure: null closure pointer")]
    NullClosure,

    #[error("CallClosure: closure_src object has descriptor {descriptor_id}, not the closure descriptor")]
    ClosureSrcNotClosure { descriptor_id: u32 },

    #[error("CallClosure: callee has {num_params} params, exceeds 64-bit mask capacity")]
    TooManyClosureParams { num_params: usize },

    #[error("CallClosure: mask {mask:#b} references parameters beyond callee's {num_params}")]
    ClosureMaskExceedsParams { mask: u64, num_params: usize },

    #[error(
        "CallClosure: stored closure references non-persistent function `{}::{function}`",
        .module.short_str_lossless()
    )]
    StoredClosureTargetNotPersistent {
        module: Box<ModuleId>,
        function: Identifier,
    },

    #[error("CallClosure: closure type is not a function type")]
    ClosureTypeNotFunction,

    #[error(
        "CallClosure: closure type does not match the signature of `{}::{function}`",
        .module.short_str_lossless()
    )]
    ClosureSignatureMismatch {
        module: Box<ModuleId>,
        function: Identifier,
    },

    #[error(
        "CallClosure: capture {capture_idx} was packed under layout {packed_id} but resolved \
         callee's param {param_idx} has layout {param_id}"
    )]
    ClosureCapturedLayoutMismatch {
        capture_idx: usize,
        packed_id: u32,
        param_idx: usize,
        param_id: u32,
    },

    #[error(
        "CallClosure: param {param_idx}'s layout is ({layout_size}, {layout_align}) but its slot \
         is ({param_size}, {param_align})"
    )]
    ClosureParamLayoutMismatch {
        param_idx: usize,
        layout_size: u32,
        layout_align: u32,
        param_size: u32,
        param_align: u32,
    },

    #[error("CallClosure: {packed} captured values for a mask capturing {captured}")]
    ClosureCapturedCountMismatch { packed: usize, captured: usize },

    #[error("CallClosure: capture {capture_idx} was stored under a layout the callee's parameter cannot read")]
    ClosureCapturedLayoutIncompatible { capture_idx: usize },

    #[error("closure equality: captures compared under layouts of different kinds")]
    ClosureCaptureKindMismatch,

    #[error("CallClosure: no published struct layout {id} for the captured values")]
    ClosureCapturedValuesLayoutMissing { id: u32 },

    #[error("CallClosure: no published layout for capture {capture_idx}")]
    ClosureCaptureLayoutMissing { capture_idx: usize },

    #[error("CallClosure: null function pointer in closure")]
    NullFuncRefInClosure,

    #[error("CallClosure: unknown func_ref tag {tag}")]
    InvalidClosureFuncRefTag { tag: u8 },

    #[error("CallClosure: null captured_data for closure with captured params")]
    NullCapturedData,

    #[error("CallClosure: unknown captured_data tag {tag}")]
    InvalidCapturedDataTag { tag: u8 },

    #[error("CallClosure: provided_args[{provided_idx}].size {provided_size} != callee param_slots[{param_idx}].size {param_size}")]
    ClosureArgSizeMismatch {
        provided_idx: usize,
        provided_size: u32,
        param_idx: usize,
        param_size: u32,
    },

    #[error("CallClosure: not enough provided args")]
    NotEnoughProvidedArgs,

    #[error(
        "CallClosure: {provided} provided_args but only {consumed} non-captured params consumed"
    )]
    ClosureArgsCountMismatch { provided: usize, consumed: usize },

    #[error("resource provider: {0}")]
    ResourceProviderInvariant(String),

    #[error("rollback({requested}): only {available} checkpoint(s) on the stack")]
    RollbackUnderflow { requested: usize, available: usize },

    /// A well-formed enum's tag is always in range, so an out-of-range tag —
    /// read from an in-memory value or decoded from BCS — signals corruption,
    /// not a legitimate runtime condition.
    #[error("enum tag {tag} out of range for {variant_count} variants")]
    EnumTagOutOfRange { tag: u64, variant_count: usize },

    #[error("MoveTo: null source pointer")]
    MoveToNullSource,

    #[error("CallNative: native_idx {idx} out of bounds in registry of size {registry_size}")]
    NativeIdxOutOfBounds { idx: u32, registry_size: usize },

    #[error("a native extension was borrowed when the GC tried to scan its roots")]
    ExtensionBorrowedDuringGC,

    #[error("a root pool handle was still outstanding when the session was closed")]
    LiveRootAtSessionEnd,

    #[error("reentrancy checker: return from a checked frame with no record to exit")]
    ReentrancyExitWithoutRecord,

    #[error("reentrancy checker: exiting a module that is not active")]
    ReentrancyModuleNotActive,

    #[error("reentrancy checker: module lock counter underflow")]
    ReentrancyLockUnderflow,
}

/// Reports an oversized layout as `TypeTooLarge` and an unavailable layout as
/// a `ValueLayoutNotFound` invariant violation.
pub(crate) fn no_value_layout(no_layout: NoLayout) -> VMInternalError {
    no_layout.into_error(RuntimeError::InvariantViolation(
        RuntimeInvariantViolation::ValueLayoutNotFound,
    ))
}

/// Successful terminal outcomes from `Interpreter::run`.
#[derive(Debug, Clone)]
pub enum RuntimeStatus {
    Success,
    Aborted {
        code: u64,
        message: Option<String>,
        /// Where the abort was raised: the module, or
        /// [`AbortLocation::Script`] for an abort in script code.
        location: AbortLocation,
        /// The aborting instruction. `None` for a native abort.
        offset: Option<(FunctionDefinitionIndex, BytecodeOffset)>,
    },
}

/// Returns from the enclosing function with an [`RuntimeError::InvariantViolation`]
/// wrapping the named [`RuntimeInvariantViolation`] variant. Works for both
/// unit and struct variants:
///
/// ```ignore
/// invariant_violation!(NullFuncRefInClosure);
/// invariant_violation!(PcOutOfBounds { pc, func_name, code_len });
/// ```
#[macro_export]
macro_rules! invariant_violation {
    ($($body:tt)+) => {
        return ::core::result::Result::Err(::mono_move_core::VMInternalError::new(
            $crate::error::RuntimeError::InvariantViolation(
                $crate::error::RuntimeInvariantViolation::$($body)+,
            ),
        ))
    };
}
