// Copyright (c) Aptos Foundation
// Licensed pursuant to the Innovation-Enabling Source Code License, available at https://github.com/aptos-labs/aptos-core/blob/main/LICENSE

use aptos_framework::{extended_checks, prover::ProverOptions};
use aptos_types::account_address::AccountAddress;
use move_model::metadata::{CompilerVersion, LanguageVersion};
use std::{collections::BTreeMap, path::PathBuf};

pub fn path_in_crate<S>(relative: S) -> PathBuf
where
    S: Into<String>,
{
    let mut path = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    path.push(relative.into());
    path
}

pub fn run_prover_for_pkg(
    path_to_pkg: impl Into<String>,
    named_addr: BTreeMap<String, AccountAddress>,
) {
    let pkg_path = path_in_crate(path_to_pkg);
    ProverOptions::default_for_test()
        .prove(
            false, // dev_mode
            &pkg_path,
            named_addr,
            None, // bytecode_version
            Some(CompilerVersion::latest_stable()),
            Some(LanguageVersion::latest_stable()),
            false, // skip_attribute_checks
            extended_checks::get_all_attribute_names(),
            &[],
        )
        .unwrap();
}

#[test]
fn test_hello_prover() {
    let named_address = BTreeMap::new();
    run_prover_for_pkg("hello_prover", named_address);
}

#[test]
fn test_name_registry_prover() {
    let named_address = BTreeMap::from([(
        "name_registry".to_string(),
        AccountAddress::from_hex_literal("0x42").unwrap(),
    )]);
    run_prover_for_pkg("name_registry", named_address);
}
