// Copyright (c) Aptos Foundation
// Licensed pursuant to the Innovation-Enabling Source Code License, available at https://github.com/aptos-labs/aptos-core/blob/main/LICENSE

#[macro_use]
extern crate criterion;

use aptos_crypto::{
    ml_dsa_44::{PrivateKey, PublicKey, Signature},
    traits::{Signature as SignatureTrait, SigningKey, Uniform},
    PrivateKey as PrivateKeyTrait,
};
use aptos_crypto_derive::{BCSCryptoHash, CryptoHasher};
use criterion::{measurement::Measurement, BenchmarkGroup, Criterion, Throughput};
use rand::{thread_rng, RngCore};
use serde::{Deserialize, Serialize};

#[derive(Debug, CryptoHasher, BCSCryptoHash, Serialize, Deserialize)]
pub struct Message32Bytes([u8; 32]);

impl Message32Bytes {
    fn new(bytes: [u8; 32]) -> Self {
        Message32Bytes(bytes)
    }
}

fn generate_random_message(csprng: &mut impl RngCore) -> Message32Bytes {
    let mut msg_bytes = [0u8; 32];
    csprng.fill_bytes(&mut msg_bytes);
    Message32Bytes::new(msg_bytes)
}

fn benchmark_groups(c: &mut Criterion) {
    let mut group = c.benchmark_group("ml_dsa/44");

    sig_deserialize(&mut group);
    pk_deserialize(&mut group);
    keygen_from_seed(&mut group);
    sign_32_bytes(&mut group);
    verify_32_bytes(&mut group);

    group.finish();
}

/// Benchmarks the time to deserialize an ML-DSA-44 signature from a sequence of bytes.
fn sig_deserialize<M: Measurement>(g: &mut BenchmarkGroup<M>) {
    let mut csprng = thread_rng();

    g.throughput(Throughput::Elements(1_u64));
    g.bench_function("sig_deserialize", move |b| {
        b.iter_with_setup(
            || {
                let priv_key = PrivateKey::generate(&mut csprng);
                let msg = generate_random_message(&mut csprng);
                priv_key.sign(&msg).unwrap().to_bytes()
            },
            |sig_bytes| Signature::try_from(&sig_bytes[..]),
        )
    });
}

/// Benchmarks the time to deserialize an ML-DSA-44 public key from a sequence of bytes.
fn pk_deserialize<M: Measurement>(g: &mut BenchmarkGroup<M>) {
    let mut csprng = thread_rng();

    g.throughput(Throughput::Elements(1_u64));
    g.bench_function("pk_deserialize", move |b| {
        b.iter_with_setup(
            || PrivateKey::generate(&mut csprng).public_key().to_bytes(),
            |pk_bytes| PublicKey::try_from(&pk_bytes[..]),
        )
    });
}

/// Benchmarks the time to derive an ML-DSA-44 key pair from a 32-byte seed (i.e., to deserialize
/// a private key, which stores only the seed).
fn keygen_from_seed<M: Measurement>(g: &mut BenchmarkGroup<M>) {
    let mut csprng = thread_rng();

    g.throughput(Throughput::Elements(1_u64));
    g.bench_function("keygen_from_seed", move |b| {
        b.iter_with_setup(
            || {
                let mut seed = [0u8; 32];
                csprng.fill_bytes(&mut seed);
                seed
            },
            |seed| PrivateKey::try_from(&seed[..]).expect("any 32-byte seed is a valid key"),
        )
    });
}

/// Benchmarks the time to sign a 32-byte random message.
fn sign_32_bytes<M: Measurement>(g: &mut BenchmarkGroup<M>) {
    let mut csprng = thread_rng();

    let priv_key = PrivateKey::generate(&mut csprng);

    g.throughput(Throughput::Elements(1_u64));
    g.bench_function("sign_32_bytes", move |b| {
        b.iter_with_setup(
            || {
                // Generate a random 32-byte message
                generate_random_message(&mut csprng)
            },
            |msg| priv_key.sign(&msg).unwrap(),
        )
    });
}

/// Benchmarks the time to verify a signature on a 32-byte random message.
fn verify_32_bytes<M: Measurement>(g: &mut BenchmarkGroup<M>) {
    let mut csprng = thread_rng();

    let priv_key = PrivateKey::generate(&mut csprng);
    let pub_key: PublicKey = (&priv_key).into();

    g.throughput(Throughput::Elements(1_u64));
    g.bench_function("verify_32_bytes", move |b| {
        b.iter_with_setup(
            || {
                // Generate a random 32-byte message
                let msg = generate_random_message(&mut csprng);
                let sig = priv_key.sign(&msg).unwrap();
                (sig, msg)
            },
            |(sig, msg)| sig.verify(&msg, &pub_key),
        )
    });
}

criterion_group!(ml_dsa_benches, benchmark_groups);
criterion_main!(ml_dsa_benches);
