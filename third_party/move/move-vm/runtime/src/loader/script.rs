// Parts of the file are Copyright (c) The Diem Core Contributors
// Parts of the file are Copyright (c) The Move Contributors
// Parts of the file are Copyright (c) Aptos Foundation
// All Aptos Foundation code and content is licensed pursuant to the Innovation-Enabling Source Code License, available at https://github.com/aptos-labs/aptos-core/blob/main/LICENSE

use super::{
    convert_tok_to_type, single_signature_loader::load_single_signatures_for_script, Function,
    FunctionHandle, FunctionInstantiation,
};
use crate::loader::type_loader::convert_toks_to_types;
use move_binary_format::{
    access::ScriptAccess,
    binary_views::BinaryIndexedView,
    errors::PartialVMResult,
    file_format::{CompiledScript, FunctionDefinitionIndex, SignatureIndex, Visibility},
};
use move_core_types::{
    ident_str,
    language_storage::{pseudo_script_module_id, ModuleId},
};
use move_vm_types::{
    instr::Instruction,
    loaded_data::{
        runtime_types::{StructIdentifier, Type},
        struct_name_indexing::StructNameIndexMap,
    },
    module_id_interner::{InternedModuleId, InternedModuleIdPool},
    ty_interner::{InternedTypePool, TypeVecId},
};
use std::{collections::BTreeMap, ops::Deref, sync::Arc};

// A Script is very similar to a `CompiledScript` but data is "transformed" to a representation
// more appropriate to execution.
// When code executes, indices in instructions are resolved against runtime structures
// (rather than "compiled") to make available data needed for execution.
#[derive(Clone, Debug)]
pub struct Script {
    pub(crate) interned_id: InternedModuleId,

    // primitive pools
    pub(crate) script: Arc<CompiledScript>,

    // functions as indexes into the Loader function list
    pub(crate) function_refs: Vec<FunctionHandle>,
    // materialized instantiations, whether partial or not
    pub(crate) function_instantiations: Vec<FunctionInstantiation>,

    // entry point
    pub(crate) main: Arc<Function>,

    // a map of single-token signature indices to type
    pub(crate) single_signature_token_map: BTreeMap<SignatureIndex, Type>,
}

impl Script {
    pub(crate) fn new(
        script: Arc<CompiledScript>,
        struct_name_index_map: &StructNameIndexMap,
        ty_pool: &InternedTypePool,
        module_id_pool: &InternedModuleIdPool,
    ) -> PartialVMResult<Self> {
        let interned_id = module_id_pool.intern_by_ref(pseudo_script_module_id());

        let mut struct_names = vec![];
        for struct_handle in script.struct_handles() {
            let struct_name = script.identifier_at(struct_handle.name);
            let module_handle = script.module_handle_at(struct_handle.module);
            let module_id = script.module_id_for_handle(module_handle);
            let struct_name =
                StructIdentifier::new(module_id_pool, module_id, struct_name.to_owned());
            struct_names.push(struct_name_index_map.struct_name_to_idx(&struct_name)?);
        }

        let mut function_refs = vec![];
        for func_handle in script.function_handles().iter() {
            let func_name = script.identifier_at(func_handle.name);
            let module_handle = script.module_handle_at(func_handle.module);
            let module_id = ModuleId::new(
                *script.address_identifier_at(module_handle.address),
                script.identifier_at(module_handle.name).to_owned(),
            );
            function_refs.push(FunctionHandle::new_remote(
                module_id,
                func_name.to_owned(),
                &func_handle.attributes,
            ));
        }

        // Many instantiations may use the same signature: convert and intern it once.
        let mut ty_args_by_signature: Vec<Option<(Arc<[Type]>, Option<TypeVecId>)>> =
            vec![None; script.signatures().len()];
        let mut function_instantiations = vec![];
        for func_inst in script.function_instantiations() {
            let sig_idx = func_inst.type_parameters;
            let cached = &mut ty_args_by_signature[sig_idx.0 as usize];
            let (instantiation, ty_args_id) = match cached {
                Some(ty_args) => ty_args.clone(),
                None => {
                    let (tys, is_fully_instantiated) = convert_toks_to_types(
                        BinaryIndexedView::Script(&script),
                        &script.signature_at(sig_idx).0,
                        &struct_names,
                    )?;
                    let ty_args_id = if is_fully_instantiated {
                        Some(ty_pool.intern_ty_args(&tys)?)
                    } else {
                        None
                    };
                    cached.insert((Arc::from(tys), ty_args_id)).clone()
                },
            };
            function_instantiations.push(FunctionInstantiation {
                handle: func_inst.handle,
                instantiation,
                ty_args_id,
            });
        }

        let code = script
            .code
            .code
            .iter()
            .map(|b| Instruction::try_from(b.clone()))
            .collect::<PartialVMResult<Vec<_>>>()?;
        let parameters = script.signature_at(script.parameters).clone();

        let param_tys = parameters
            .0
            .iter()
            .map(|tok| convert_tok_to_type(BinaryIndexedView::Script(&script), tok, &struct_names))
            .collect::<PartialVMResult<Vec<_>>>()?;
        let local_tys = parameters
            .0
            .iter()
            .chain(script.signature_at(script.code.locals).0.iter())
            .map(|tok| convert_tok_to_type(BinaryIndexedView::Script(&script), tok, &struct_names))
            .collect::<PartialVMResult<Vec<_>>>()?;
        let ty_param_abilities = script.type_parameters.clone();

        let main: Arc<Function> = Arc::new(Function {
            file_format_version: script.version(),
            index: FunctionDefinitionIndex(0),
            code,
            ty_param_abilities,
            native: None,
            is_native: false,
            is_dispatchable_native: false,
            visibility: Visibility::Private,
            is_entry: false,
            // TODO: main does not have a name. Revisit.
            name: ident_str!("main").to_owned(),
            // Script must not return values.
            return_tys: vec![],
            local_tys,
            param_tys,
            is_persistent: false,
            has_module_reentrancy_lock: false,
            is_trusted: false,
            struct_api: None,
        });

        let single_signature_token_map = load_single_signatures_for_script(&script, &struct_names)?;

        Ok(Self {
            interned_id,
            script,
            function_refs,
            function_instantiations,
            main,
            single_signature_token_map,
        })
    }

    pub(crate) fn entry_point(&self) -> Arc<Function> {
        self.main.clone()
    }

    pub(crate) fn function_at(&self, idx: u16) -> &FunctionHandle {
        &self.function_refs[idx as usize]
    }

    pub(crate) fn function_instantiation_handle_at(&self, idx: u16) -> &FunctionHandle {
        self.function_at(self.function_instantiations[idx as usize].handle.0)
    }

    pub(crate) fn function_instantiation_at(&self, idx: u16) -> (&[Type], Option<TypeVecId>) {
        let instantiation = &self.function_instantiations[idx as usize];
        (&instantiation.instantiation, instantiation.ty_args_id)
    }

    pub(crate) fn single_type_at(&self, idx: SignatureIndex) -> &Type {
        self.single_signature_token_map.get(&idx).unwrap()
    }
}

impl Deref for Script {
    type Target = Arc<CompiledScript>;

    fn deref(&self) -> &Self::Target {
        &self.script
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::RuntimeEnvironment;
    use move_binary_format::file_format::{
        self, empty_script_with_dependencies, FunctionAttribute, FunctionHandleIndex,
        IdentifierIndex, ModuleHandleIndex, Signature, SignatureToken,
    };
    use move_core_types::{ability::AbilitySet, identifier::Identifier};

    #[test]
    fn instantiations_share_handles_and_type_arguments() {
        let mut compiled_script = empty_script_with_dependencies(["m"]);
        for (name, attributes) in [
            ("f", vec![]),
            ("g", vec![FunctionAttribute::BorrowFieldMutable(1)]),
        ] {
            compiled_script
                .function_handles
                .push(file_format::FunctionHandle {
                    module: ModuleHandleIndex(0),
                    name: IdentifierIndex(compiled_script.identifiers.len() as u16),
                    parameters: SignatureIndex(0),
                    return_: SignatureIndex(0),
                    type_parameters: vec![AbilitySet::EMPTY],
                    access_specifiers: None,
                    attributes,
                });
            compiled_script
                .identifiers
                .push(Identifier::new(name).expect("function name is a valid identifier"));
        }
        compiled_script
            .signatures
            .push(Signature(vec![SignatureToken::U64]));
        compiled_script
            .signatures
            .push(Signature(vec![SignatureToken::Bool]));
        // Instantiations: f<u64>, g<u64>, f<bool>, g<bool>.
        for sig_idx in [1, 2] {
            for fun_idx in [0, 1] {
                compiled_script
                    .function_instantiations
                    .push(file_format::FunctionInstantiation {
                        handle: FunctionHandleIndex(fun_idx),
                        type_parameters: SignatureIndex(sig_idx),
                    });
            }
        }

        let env = RuntimeEnvironment::new(vec![]);
        let script = Script::new(
            Arc::new(compiled_script),
            env.struct_name_index_map(),
            env.ty_pool(),
            env.module_id_pool(),
        )
        .expect("script loads");

        let insts = &script.function_instantiations;
        assert!(Arc::ptr_eq(
            &insts[0].instantiation,
            &insts[1].instantiation
        ));
        assert!(Arc::ptr_eq(
            &insts[2].instantiation,
            &insts[3].instantiation
        ));
        assert!(!Arc::ptr_eq(
            &insts[0].instantiation,
            &insts[2].instantiation
        ));
        assert_eq!(insts[0].ty_args_id, insts[1].ty_args_id);
        assert_ne!(insts[0].ty_args_id, insts[2].ty_args_id);

        for (idx, (expected_name, expected_ty, expected_offset)) in [
            ("f", Type::U64, None),
            ("g", Type::U64, Some(1)),
            ("f", Type::Bool, None),
            ("g", Type::Bool, Some(1)),
        ]
        .into_iter()
        .enumerate()
        {
            let idx = idx as u16;
            match script.function_instantiation_handle_at(idx) {
                FunctionHandle::Remote {
                    module,
                    name,
                    borrow_field_mut,
                } => {
                    assert_eq!(module.name().as_str(), "m");
                    assert_eq!(name.as_str(), expected_name);
                    assert_eq!(*borrow_field_mut, expected_offset);
                },
                FunctionHandle::Local(_) => panic!("scripts have no local functions"),
            }
            assert_eq!(script.function_instantiation_at(idx).0, &[expected_ty]);
        }
    }
}
