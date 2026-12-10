// Copyright (c) Aptos Foundation
// Licensed pursuant to the Innovation-Enabling Source Code License, available at https://github.com/aptos-labs/aptos-core/blob/main/LICENSE

//! Estimates the memory retained by a loaded module, used to bound the memory of long-living
//! module caches. Collections are charged for their capacity, not their length, since a vector
//! grown by `push` or `collect` keeps spare capacity.
//!
//! `Module` and `CompiledModule` are destructured, so a new field on either does not compile
//! until it is charged here. The structs reached from them are not, so a new heap field on
//! `Function`, `StructType`, `FunctionHandle` or a table entry would go uncharged.
//!
//! Deliberately not counted: B-tree node slack (B-trees expose no capacity), the hash map slack
//! above `capacity()`, and the per-module row of the cache holding the module. Signatures are
//! charged in full even when no table retains them, which offsets these in the conservative
//! direction.

use crate::{
    loader::{
        function::{Function, FunctionHandle},
        modules::Module,
    },
    storage::ty_layout_converter::ALLOCATION_OVERHEAD_IN_BYTES,
};
use move_binary_format::{
    file_format::{
        FieldDefinition, SignatureIndex, SignatureToken, StructFieldInformation, VariantIndex,
    },
    CompiledModule,
};
use move_core_types::{
    identifier::{IdentStr, Identifier},
    int256::{I256, U256},
    language_storage::ModuleId,
};
use move_vm_types::{
    instr::Instruction,
    loaded_data::runtime_types::{
        FunctionNode, StructInstNode, StructLayout, StructType, Type, TypeNode,
    },
};
use std::mem::size_of;

/// A compound runtime type node is charged as a function node, the largest kind. A function node
/// owns an argument and a result vector besides its own allocation, hence three allocations; the
/// vectors' contents are the child nodes, charged separately.
const PER_TYPE_NODE_SIZE_ESTIMATE_IN_BYTES: usize =
    size_of::<Type>() + size_of::<FunctionNode>() + 3 * ALLOCATION_OVERHEAD_IN_BYTES;

const _: () = assert!(
    size_of::<FunctionNode>() >= size_of::<StructInstNode>()
        && size_of::<FunctionNode>() >= size_of::<TypeNode>(),
    "a runtime type node is charged as a function node, which must stay the largest kind"
);

/// Size of a signature token node in its own allocation.
const PER_SIGNATURE_TOKEN_NODE_SIZE_ESTIMATE_IN_BYTES: usize =
    size_of::<SignatureToken>() + ALLOCATION_OVERHEAD_IN_BYTES;

/// Size of an entry in a B-tree, including its share of the node allocation.
const fn btree_entry_size_estimate_in_bytes<K, V>() -> usize {
    size_of::<K>() + size_of::<V>() + ALLOCATION_OVERHEAD_IN_BYTES
}

/// Size of a hash map slot, including its control byte.
const fn hash_map_slot_size_estimate_in_bytes<K, V>() -> usize {
    size_of::<(K, V)>() + 1
}

/// Returns the estimated number of bytes retained by a loaded module, including its compiled
/// representation but excluding its serialized bytes.
pub(crate) fn module_size_estimate_in_bytes(module: &Module) -> usize {
    let mut size = SizeEstimate::default();
    size.add_compiled_module(&module.module);
    size.add_loaded_module(module);
    size.0
}

#[derive(Default)]
struct SizeEstimate(usize);

impl SizeEstimate {
    fn add(&mut self, num_bytes: usize) {
        self.0 = self.0.saturating_add(num_bytes);
    }

    /// Adds a heap allocation of a single `T`.
    fn add_boxed<T>(&mut self) {
        self.add(size_of::<T>() + ALLOCATION_OVERHEAD_IN_BYTES);
    }

    /// Adds an allocation holding exactly `len` values of `T`, as `Arc<[T]>` and `to_vec` produce.
    /// Empty collections do not allocate.
    fn add_slice<T>(&mut self, len: usize) {
        if len > 0 {
            self.add(
                len.saturating_mul(size_of::<T>())
                    .saturating_add(ALLOCATION_OVERHEAD_IN_BYTES),
            );
        }
    }

    /// Adds a vector's allocation, including the spare capacity it holds.
    #[allow(clippy::ptr_arg)] // The capacity is the point; a slice would not expose it.
    fn add_vec<T>(&mut self, values: &Vec<T>) {
        self.add_slice::<T>(values.capacity());
    }

    fn add_identifier(&mut self, identifier: &IdentStr) {
        self.add_slice::<u8>(identifier.len());
    }

    fn add_module_id(&mut self, module_id: &ModuleId) {
        self.add_identifier(module_id.name());
    }

    fn add_signature_token(&mut self, token: &SignatureToken) {
        self.add(
            token
                .num_nodes()
                .saturating_mul(PER_SIGNATURE_TOKEN_NODE_SIZE_ESTIMATE_IN_BYTES),
        );
    }

    /// Adds the nodes of a type that is not shared with any type counted before.
    fn add_type_nodes(&mut self, ty: &Type) {
        self.add(
            ty.num_nodes()
                .saturating_mul(PER_TYPE_NODE_SIZE_ESTIMATE_IN_BYTES),
        );
    }

    #[allow(clippy::ptr_arg)] // Charged for its capacity.
    fn add_field_definitions(&mut self, fields: &Vec<FieldDefinition>) {
        self.add_vec(fields);
        for field in fields {
            self.add_signature_token(&field.signature.0);
        }
    }

    fn add_compiled_module(&mut self, module: &CompiledModule) {
        let CompiledModule {
            version: _,
            self_module_handle_idx: _,
            module_handles,
            struct_handles,
            function_handles,
            field_handles,
            friend_decls,
            struct_def_instantiations,
            function_instantiations,
            field_instantiations,
            signatures,
            identifiers,
            address_identifiers,
            constant_pool,
            metadata,
            struct_defs,
            function_defs,
            struct_variant_handles,
            struct_variant_instantiations,
            variant_field_handles,
            variant_field_instantiations,
        } = module;

        self.add_boxed::<CompiledModule>();

        self.add_vec(module_handles);
        self.add_vec(friend_decls);

        self.add_vec(struct_handles);
        for handle in struct_handles {
            self.add_vec(&handle.type_parameters);
        }

        self.add_vec(function_handles);
        for handle in function_handles {
            self.add_vec(&handle.type_parameters);
            self.add_vec(&handle.attributes);
            if let Some(access_specifiers) = &handle.access_specifiers {
                self.add_vec(access_specifiers);
            }
        }

        self.add_vec(field_handles);
        self.add_vec(struct_def_instantiations);
        self.add_vec(function_instantiations);
        self.add_vec(field_instantiations);

        self.add_vec(signatures);
        for signature in signatures {
            self.add_vec(&signature.0);
            for token in &signature.0 {
                self.add_signature_token(token);
            }
        }

        self.add_vec(identifiers);
        for identifier in identifiers {
            self.add_identifier(identifier);
        }
        self.add_vec(address_identifiers);

        self.add_vec(constant_pool);
        for constant in constant_pool {
            self.add_signature_token(&constant.type_);
            self.add_vec(&constant.data);
        }

        self.add_vec(metadata);
        for entry in metadata {
            self.add_vec(&entry.key);
            self.add_vec(&entry.value);
        }

        self.add_vec(struct_defs);
        for struct_def in struct_defs {
            match &struct_def.field_information {
                StructFieldInformation::Native => (),
                StructFieldInformation::Declared(fields) => self.add_field_definitions(fields),
                StructFieldInformation::DeclaredVariants(variants) => {
                    self.add_vec(variants);
                    for variant in variants {
                        self.add_field_definitions(&variant.fields);
                    }
                },
            }
        }

        self.add_vec(function_defs);
        for function_def in function_defs {
            self.add_vec(&function_def.acquires_global_resources);
            if let Some(code) = &function_def.code {
                self.add_vec(&code.code);
            }
        }

        self.add_vec(struct_variant_handles);
        self.add_vec(struct_variant_instantiations);
        self.add_vec(variant_field_handles);
        for handle in variant_field_handles {
            self.add_vec(&handle.variants);
        }
        self.add_vec(variant_field_instantiations);
    }

    fn add_loaded_module(&mut self, module: &Module) {
        let Module {
            id,
            interned_id: _,
            bcs_size: _,
            // The compiled module is charged by `add_compiled_module`.
            module: compiled_module,
            structs,
            struct_instantiations,
            struct_variant_infos,
            struct_variant_instantiation_infos,
            function_refs,
            function_defs,
            function_instantiations,
            field_handles,
            field_instantiations,
            variant_field_infos,
            variant_field_instantiation_infos,
            function_map,
            struct_map,
            single_signature_token_map,
            friends,
            // Stored inline, so covered by the `Module` allocation below.
            size_estimate_in_bytes: _,
        } = module;

        self.add_boxed::<Module>();
        self.add_module_id(id);

        // Signature types are converted once and shared by all tables that refer to them.
        for signature in &compiled_module.signatures {
            self.add_slice::<Type>(signature.len());
            for token in &signature.0 {
                self.add(
                    token
                        .num_nodes()
                        .saturating_mul(PER_TYPE_NODE_SIZE_ESTIMATE_IN_BYTES),
                );
            }
        }

        self.add_vec(structs);
        for struct_def in structs {
            self.add_struct_type(&struct_def.definition_struct_type);
        }
        self.add_vec(struct_instantiations);
        self.add_vec(struct_variant_infos);
        self.add_vec(struct_variant_instantiation_infos);

        self.add_vec(function_refs);
        for function_ref in function_refs {
            self.add_function_handle(function_ref);
        }
        self.add_vec(function_defs);
        for function in function_defs {
            self.add_function(function);
        }
        // Entries hold an index into `function_refs`, so they own no further allocation.
        self.add_vec(function_instantiations);

        self.add_vec(field_handles);
        self.add_vec(field_instantiations);
        self.add_vec(variant_field_infos);
        for info in variant_field_infos {
            // Instantiation infos share these with the handle they are built from.
            self.add_slice::<VariantIndex>(info.variants.len());
        }
        self.add_vec(variant_field_instantiation_infos);

        self.add(
            function_map
                .capacity()
                .saturating_add(struct_map.capacity())
                .saturating_mul(hash_map_slot_size_estimate_in_bytes::<Identifier, usize>()),
        );
        for name in function_map.keys().chain(struct_map.keys()) {
            self.add_identifier(name);
        }

        for ty in single_signature_token_map.values() {
            self.add(btree_entry_size_estimate_in_bytes::<SignatureIndex, Type>());
            self.add_type_nodes(ty);
        }

        for friend in friends {
            self.add(btree_entry_size_estimate_in_bytes::<ModuleId, ()>());
            self.add_module_id(friend);
        }
    }

    fn add_function_handle(&mut self, handle: &FunctionHandle) {
        match handle {
            FunctionHandle::Local(_) => (),
            FunctionHandle::Remote {
                module,
                name,
                // The size of `function_refs` already includes the inline field offset.
                borrow_field_mut: _,
            } => {
                self.add_module_id(module);
                self.add_identifier(name);
            },
        }
    }

    fn add_struct_type(&mut self, struct_type: &StructType) {
        self.add_boxed::<StructType>();
        self.add_vec(&struct_type.ty_params);
        match &struct_type.layout {
            StructLayout::Single(fields) => self.add_fields(fields),
            StructLayout::Variants(variants) => {
                self.add_vec(variants);
                for (name, fields) in variants {
                    self.add_identifier(name);
                    self.add_fields(fields);
                }
            },
        }
    }

    #[allow(clippy::ptr_arg)] // Charged for its capacity.
    fn add_fields(&mut self, fields: &Vec<(Identifier, Type)>) {
        self.add_vec(fields);
        for (name, ty) in fields {
            self.add_identifier(name);
            self.add_type_nodes(ty);
        }
    }

    /// Adds a function. Its types share nodes with the signature types, counted separately.
    fn add_function(&mut self, function: &Function) {
        self.add_boxed::<Function>();
        self.add_identifier(&function.name);
        self.add_vec(&function.ty_param_abilities);
        self.add_vec(&function.local_tys);
        self.add_vec(&function.param_tys);
        self.add_vec(&function.return_tys);
        self.add_vec(&function.code);
        for instruction in &function.code {
            // Exhaustive: an instruction added with its own allocation has to be charged here.
            match instruction {
                Instruction::LdU128(_) => self.add_boxed::<u128>(),
                Instruction::LdU256(_) => self.add_boxed::<U256>(),
                Instruction::LdI128(_) => self.add_boxed::<i128>(),
                Instruction::LdI256(_) => self.add_boxed::<I256>(),
                Instruction::Pop
                | Instruction::Ret
                | Instruction::BrTrue(..)
                | Instruction::BrFalse(..)
                | Instruction::Branch(..)
                | Instruction::LdU8(..)
                | Instruction::LdU64(..)
                | Instruction::CastU8
                | Instruction::CastU64
                | Instruction::CastU128
                | Instruction::LdConst(..)
                | Instruction::LdTrue
                | Instruction::LdFalse
                | Instruction::CopyLoc(..)
                | Instruction::MoveLoc(..)
                | Instruction::StLoc(..)
                | Instruction::Call(..)
                | Instruction::CallGeneric(..)
                | Instruction::Pack(..)
                | Instruction::PackGeneric(..)
                | Instruction::PackVariant(..)
                | Instruction::PackVariantGeneric(..)
                | Instruction::Unpack(..)
                | Instruction::UnpackGeneric(..)
                | Instruction::UnpackVariant(..)
                | Instruction::UnpackVariantGeneric(..)
                | Instruction::TestVariant(..)
                | Instruction::TestVariantGeneric(..)
                | Instruction::ReadRef
                | Instruction::WriteRef
                | Instruction::FreezeRef
                | Instruction::MutBorrowLoc(..)
                | Instruction::ImmBorrowLoc(..)
                | Instruction::MutBorrowField(..)
                | Instruction::MutBorrowVariantField(..)
                | Instruction::MutBorrowFieldGeneric(..)
                | Instruction::MutBorrowVariantFieldGeneric(..)
                | Instruction::ImmBorrowField(..)
                | Instruction::ImmBorrowVariantField(..)
                | Instruction::ImmBorrowFieldGeneric(..)
                | Instruction::ImmBorrowVariantFieldGeneric(..)
                | Instruction::MutBorrowGlobal(..)
                | Instruction::MutBorrowGlobalGeneric(..)
                | Instruction::ImmBorrowGlobal(..)
                | Instruction::ImmBorrowGlobalGeneric(..)
                | Instruction::Add
                | Instruction::Sub
                | Instruction::Mul
                | Instruction::Mod
                | Instruction::Div
                | Instruction::BitOr
                | Instruction::BitAnd
                | Instruction::Xor
                | Instruction::Or
                | Instruction::And
                | Instruction::Not
                | Instruction::Eq
                | Instruction::Neq
                | Instruction::Lt
                | Instruction::Gt
                | Instruction::Le
                | Instruction::Ge
                | Instruction::Abort
                | Instruction::Nop
                | Instruction::Exists(..)
                | Instruction::ExistsGeneric(..)
                | Instruction::MoveFrom(..)
                | Instruction::MoveFromGeneric(..)
                | Instruction::MoveTo(..)
                | Instruction::MoveToGeneric(..)
                | Instruction::Shl
                | Instruction::Shr
                | Instruction::VecPack(..)
                | Instruction::VecLen(..)
                | Instruction::VecImmBorrow(..)
                | Instruction::VecMutBorrow(..)
                | Instruction::VecPushBack(..)
                | Instruction::VecPopBack(..)
                | Instruction::VecUnpack(..)
                | Instruction::VecSwap(..)
                | Instruction::PackClosure(..)
                | Instruction::PackClosureGeneric(..)
                | Instruction::CallClosure(..)
                | Instruction::LdU16(..)
                | Instruction::LdU32(..)
                | Instruction::CastU16
                | Instruction::CastU32
                | Instruction::CastU256
                | Instruction::LdI8(..)
                | Instruction::LdI16(..)
                | Instruction::LdI32(..)
                | Instruction::LdI64(..)
                | Instruction::CastI8
                | Instruction::CastI16
                | Instruction::CastI32
                | Instruction::CastI64
                | Instruction::CastI128
                | Instruction::CastI256
                | Instruction::Negate
                | Instruction::AbortMsg => (),
            }
        }
    }
}
