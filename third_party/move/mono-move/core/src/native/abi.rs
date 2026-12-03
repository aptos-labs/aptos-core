// Copyright (c) Aptos Foundation
// Licensed pursuant to the Innovation-Enabling Source Code License, available at https://github.com/aptos-labs/aptos-core/blob/main/LICENSE

use crate::{
    types::InternedType, DescriptorId, ExecutionErrorKind, IntoExecutionError, PointerMap,
};
use thiserror::Error;

/// Location and size of an argument or return value in the calling frame.
//
// TODO(cleanup): check whether there's already an equivalent (offset, size) type
// defined elsewhere in the codebase that could be reused instead.
#[derive(Debug, Clone, Copy)]
pub struct FrameSlot {
    /// Byte offset from the start of the native function's frame.
    pub offset: u32,
    /// Byte size of the slot.
    pub size: u32,
}

impl FrameSlot {
    /// One past the slot's last byte.
    pub fn end(&self) -> u32 {
        self.offset + self.size
    }
}

/// ABI descriptor for a native function: where its arguments and return
/// values sit in the calling frame, plus a few derived offsets the
/// interpreter consults on every dispatch.
///
/// [`Self::new`] checks that each slot list is sorted and disjoint, the pointer map
/// fits within `args_end`, and each return slot has a corresponding type.
#[derive(Debug, Clone)]
pub struct NativeABI {
    args: Vec<FrameSlot>,
    returns: Vec<FrameSlot>,
    args_end: u32,
    total_frame_size: u32,
    /// Argument pointer slots relative to the native frame. The GC scans them while
    /// the native is the top frame.
    pointers: PointerMap,
    /// GC descriptors required by the native, in the order it expects.
    required_descriptors: Vec<DescriptorId>,
    /// Type of each return value, parallel to `returns`. Natives that build an
    /// aggregate return value need it to lay the value out.
    return_types: Vec<InternedType>,
}

#[derive(Debug, Clone, Error)]
pub enum NativeABIError {
    #[error("{kind} slots not sorted by offset at index {idx}")]
    Unsorted { kind: &'static str, idx: usize },
    #[error("{kind} slot {idx} overlaps with previous slot")]
    Overlap { kind: &'static str, idx: usize },
    #[error("{returns} return slots but {return_types} return types")]
    ReturnTypeCountMismatch { returns: usize, return_types: usize },
    #[error("pointer map ends at {end}, past the end {args_end} of the args")]
    PointersPastArgs { end: u32, args_end: u32 },
}

impl IntoExecutionError for NativeABIError {
    fn kind(&self) -> ExecutionErrorKind {
        use NativeABIError::*;
        match self {
            Unsorted { .. }
            | Overlap { .. }
            | ReturnTypeCountMismatch { .. }
            | PointersPastArgs { .. } => ExecutionErrorKind::InvariantViolation,
        }
    }
}

impl NativeABI {
    /// Argument and return slots may share storage. Within each list, slots must
    /// be disjoint and strictly increasing by offset. The pointer map must end
    /// at or before `args_end`. `return_types` needs one entry per return slot.
    pub fn new(
        args: Vec<FrameSlot>,
        returns: Vec<FrameSlot>,
        pointers: PointerMap,
        required_descriptors: Vec<DescriptorId>,
        return_types: Vec<InternedType>,
    ) -> Result<Self, NativeABIError> {
        check_well_formed(&args, "arg")?;
        check_well_formed(&returns, "return")?;
        if returns.len() != return_types.len() {
            return Err(NativeABIError::ReturnTypeCountMismatch {
                returns: returns.len(),
                return_types: return_types.len(),
            });
        }
        let args_end = args.iter().map(FrameSlot::end).max().unwrap_or(0);
        let returns_end = returns.iter().map(FrameSlot::end).max().unwrap_or(0);
        if pointers.end() > args_end {
            return Err(NativeABIError::PointersPastArgs {
                end: pointers.end(),
                args_end,
            });
        }
        Ok(Self {
            args,
            returns,
            args_end,
            total_frame_size: args_end.max(returns_end),
            pointers,
            required_descriptors,
            return_types,
        })
    }

    /// The `i`-th GC descriptor the native requires.
    pub fn required_descriptor(&self, i: usize) -> Option<DescriptorId> {
        self.required_descriptors.get(i).copied()
    }

    /// Type of the `i`-th return value.
    pub fn return_type(&self, i: usize) -> Option<InternedType> {
        self.return_types.get(i).copied()
    }

    /// All GC descriptors the native requires, in the order it expects.
    pub fn required_descriptors(&self) -> &[DescriptorId] {
        &self.required_descriptors
    }

    pub fn args(&self) -> &[FrameSlot] {
        &self.args
    }

    pub fn returns(&self) -> &[FrameSlot] {
        &self.returns
    }

    pub fn args_end(&self) -> u32 {
        self.args_end
    }

    pub fn total_frame_size(&self) -> u32 {
        self.total_frame_size
    }

    /// Returns the argument pointer map relative to the native frame.
    pub fn pointers(&self) -> &PointerMap {
        &self.pointers
    }
}

fn check_well_formed(slots: &[FrameSlot], kind: &'static str) -> Result<(), NativeABIError> {
    for i in 1..slots.len() {
        let prev = &slots[i - 1];
        let curr = &slots[i];
        if curr.offset <= prev.offset {
            return Err(NativeABIError::Unsorted { kind, idx: i });
        }
        if prev.end() > curr.offset {
            return Err(NativeABIError::Overlap { kind, idx: i });
        }
    }
    Ok(())
}
