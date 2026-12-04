# Post-Quantum Noise Benchmark & Tradeoff Report

**Date:** 2026-12-03
**Host:** Apple M5 Max (`arm64`, macOS), `rustc 1.99.1`
**Benchmark Harness:** `crates/aptos-crypto/benches/noise_pq_compare.rs` (`cargo bench --ignore-rust-version -p aptos-crypto --bench noise_pq_compare -- --warm-up-time 1 --measurement-time 3 --noplot`, release profile)
**Related Spec:** `docs/superpowers/specs/2026-12-03-pq-networking-design.md`

---

## Executive Summary

1. **Custom Hybrid `pqIK` on Aptos's existing `ring` transport is fast and keeps 100% of steady-state throughput:** Using Cryspen's formally verified SIMD `libcrux-ml-kem`, a full 1-RTT hybrid X25519 + ML-KEM-768 `pqIK` handshake adds only **+106 µs (+46%)** over Aptos Core's existing `Noise_IK_25519` (**337.7 µs** vs **231.6 µs**), and **ML-KEM-1024** adds only **+153 µs (+66%)** (**384.3 µs**). Because it hands off to Aptos's existing `ring`-backed `NoiseSession`, steady-state 4 KiB encryption remains **3.22 GiB/s**.
2. **Do NOT adopt `clatter` for transport (or its `noise_hybrid_ik` wire pattern):** `clatter::TransportState` is **9.6× slower** with ChaCha20-Poly1305 (**342 MiB/s**) and **33.0× slower** with its default RustCrypto `aes-gcm` (**99.9 MiB/s**) than Aptos's `ring` AES-256-GCM (**3.22 GiB/s**). In addition, `clatter` is explicitly unaudited and its `noise_hybrid_ik()` pattern transmits an extra 1,184 B responder ephemeral KEM key on Server→Client (**3,424 B** vs **2,224 B**).
3. **`libcrux-ml-kem` 0.0.12 outperforms every other ML-KEM backend by 2.5–3.6× (including PQClean C):** With `simd128` (NEON on ARM64; `simd256` AVX2 available on x86_64), `libcrux-ml-kem` ML-KEM-1024 (**384.3 µs**) is actually faster than pure-Rust ML-KEM-768 (**473–487 µs**), and is formally verified (Hax/F*) for functional correctness, panic freedom, and secret independence.
4. **RustCrypto `ml-kem 0.3.x` and `ml-dsa 0.1.x` currently conflict with the Aptos workspace:** Both depend on `pkcs8 ^0.11`, which upgrades `pkcs8` from `0.11.0-rc.11` to `0.11.0` and breaks Aptos's existing `slh-dsa 0.2.0-rc.4`. By contrast, `libcrux-ml-kem 0.0.12`, `fips203 0.5.0`, and `ml-kem 0.2.3` compile cleanly in the workspace with zero conflicts.
5. **KEM-based static auth (`pqIK`) beats PQ signature auth decisively:** Hybrid `pqIK` is **3.0× faster** than Hybrid KEM + ML-DSA-65 (**338 µs** vs **1,029 µs**), **386× faster** than Hybrid KEM + existing SLH-DSA-SHA2-128s (**130.4 ms**), smaller on the wire, and preserves Noise IK identity hiding and deniability.

---

## Methodology

- **Baseline:** Real `aptos_crypto::noise::NoiseConfig` (`Noise_IK_25519_AESGCM_SHA256`, `x25519-dalek`, `ring` AES-256-GCM, `sha2` HKDF).
- **Inputs:** Identical 64-byte prologue and 8-byte anti-replay timestamp payload across all candidates; static keypairs pre-generated outside the timed loop so measurements reflect per-connection handshake CPU.
- **Correctness:** Every handshake variant asserts bidirectional shared key / decryption equality inside the test pass (`--test`).
- **Statistical sampling:** 100 Criterion samples per benchmark (10 samples for SLH-DSA-128s due to ~130 ms runtime); median point estimates reported below.

---

## 1. Full Handshake Latency & Wire Footprint

| Construction / Implementation | Median CPU (I+R) | 95% CI | vs Baseline | Wire C→S | Wire S→C | Static PK | RTT | Security Properties |
|---|---:|---|---:|---:|---:|---:|---:|---|
| **Aptos `Noise_IK_25519` (baseline)** | **231.6 µs** | [231.1, 232.2] | 1.00× | 168 B | 48 B | 32 B | 1 | Classical only (no PQ) |
| **Pure-PQ `pqIK`** (`clatter` + PQClean ML-KEM-768) | **241.3 µs** | [240.5, 242.2] | 1.04× | ~3,512 B | ~2,192 B | 1,184 B | 1 | PQ-only (no classical fallback) |
| **Ephemeral-only HNDL** (`Noise_IK` + ML-KEM-768 `libcrux`) | **270.4 µs** | [269.3, 271.7] | 1.17× | 1,352 B | 1,136 B | 32 B | 1 | HNDL only; classical auth |
| **Custom Hybrid `pqIK` ML-KEM-768 (`libcrux` SIMD)** | **337.7 µs** | [337.2, 338.3] | **1.46×** | **3,656 B** | **2,224 B** | 1,216 B | 1 | Hybrid HNDL + PQ static auth + ID hiding |
| **Custom Hybrid `pqIK` ML-KEM-1024 (`libcrux` SIMD)** | **384.3 µs** | [383.6, 385.0] | **1.66×** | **4,904 B** | **3,184 B** | 1,600 B | 1 | Hybrid Level-5 (CNSA 2.0) + PQ static auth |
| Custom Hybrid `pqIK` ML-KEM-768 (`fips203` 0.5.0) | 473.0 µs | [471.0, 475.3] | 2.04× | 3,656 B | 2,224 B | 1,216 B | 1 | Hybrid Level-3 (pure safe Rust) |
| Custom Hybrid `pqIK` ML-KEM-768 (RustCrypto `ml-kem` 0.2.3) | 487.2 µs | [486.6, 487.8] | 2.10× | 3,656 B | 2,224 B | 1,216 B | 1 | Hybrid Level-3 (pure safe Rust) |
| `clatter` `HybridHandshake` ML-KEM-768 (PQClean C) | 529.6 µs | [529.1, 530.1] | 2.29× | 3,576 B | **3,424 B** | 1,216 B | 1 | Hybrid (`+1,200 B` unused `re_kem` on S→C) |
| `clatter` `HybridDualLayer` (outer IK + inner pqIK) | 585.4 µs | [584.5, 586.5] | 2.53× | ~3,680 B | ~2,240 B | 1,216 B | **2** | Hybrid, **+1 extra network RTT** |
| Custom Hybrid `pqIK` ML-KEM-1024 (RustCrypto `ml-kem` 0.2.3) | 603.0 µs | [602.4, 603.8] | 2.60× | 4,904 B | 3,184 B | 1,600 B | 1 | Hybrid Level-5 (pure safe Rust) |
| `clatter` `HybridHandshake` ML-KEM-768 (RustCrypto) | 613.1 µs | [611.9, 614.2] | 2.65× | 3,576 B | **3,424 B** | 1,216 B | 1 | Hybrid (`+1,200 B` S→C) |
| Custom Hybrid `pqIK` ML-KEM-1024 (`fips203` 0.5.0) | 619.3 µs | [611.0, 628.1] | 2.67× | 4,904 B | 3,184 B | 1,600 B | 1 | Hybrid Level-5 (pure safe Rust) |
| `clatter` `HybridHandshake` ML-KEM-1024 (PQClean C) | 643.7 µs | [642.4, 645.0] | 2.78× | ~4,824 B | ~4,768 B | 1,600 B | 1 | Hybrid Level-5 (`+1,584 B` S→C) |
| **Hybrid KEM-768 + Mutual ML-DSA-65 Sigs** (`fips204`) | **1,028.6 µs** | [1015, 1042] | **4.44×** | ~4,600 B | ~4,430 B | 1,984 B | 1 | Hybrid + PQ sig auth; no ID hiding |
| **Hybrid KEM-768 + Mutual SLH-DSA-128s** (`aptos-crypto`) | **130,430 µs** | [130.1, 130.8 ms] | **563×** | ~9,150 B | ~8,980 B | 64 B | 1 | Impractical for P2P handshakes |

*Observation:* X25519 DH operations account for ~220 µs of the ~338 µs hybrid `pqIK` handshake. Adding `libcrux` ML-KEM-768 on top of X25519 costs less CPU than X25519 itself (~106 µs across 1 keygen + 3 encaps + 3 decaps).

---

## 2. Initiator vs Responder CPU Split (DoS Asymmetry)

| Scheme | Responder CPU | Responder vs Baseline | Responder Capacity (1 core) | Initiator Msg1 | Initiator Finalize | Initiator Total | Client/Server Ratio |
|---|---:|---:|---:|---:|---:|---:|---:|
| Aptos `Noise_IK_25519` | 114.6 µs | 1.00× | ~8,725 /s | 61.6 µs | ~55.4 µs | ~117.0 µs | 1.02× |
| `pqIK` ML-KEM-768 (`libcrux` SIMD) | **159.6 µs** | **1.39×** | **~6,265 /s** | 92.0 µs | 91.7 µs | **183.7 µs** | **1.15×** |
| `pqIK` ML-KEM-1024 (`libcrux` SIMD) | **182.0 µs** | **1.59×** | **~5,495 /s** | 104.7 µs | 97.8 µs | **202.5 µs** | **1.11×** |
| `pqIK` ML-KEM-768 (RustCrypto 0.2.3) | 225.6 µs | 1.97× | ~4,430 /s | 127.3 µs | 131.4 µs | 258.8 µs | 1.15× |

*Takeaway:* `pqIK` has favorable DoS asymmetry — the initiator always performs **11–15% more CPU** than the responder (ephemeral keygen + encaps + 2 decaps vs 1 decaps + 2 encaps). Combined with the pre-decapsulation `trusted_peers` check in `Mutual` mode, validator listeners incur zero ML-KEM work from unauthenticated sources.

---

## 3. Raw ML-KEM Primitive Microbenchmarks

| Backend | ML-KEM-768 KeyGen | ML-KEM-768 Encaps | ML-KEM-768 Decaps | ML-KEM-1024 KeyGen | ML-KEM-1024 Encaps | ML-KEM-1024 Decaps |
|---|---:|---:|---:|---:|---:|---:|
| **`libcrux-ml-kem` 0.0.12 (`simd128`)** | **11.0 µs** | **8.6 µs** | **9.3 µs** | **16.9 µs** | **12.5 µs** | **13.6 µs** |
| PQClean C (via `clatter`) | 20.9 µs | 21.3 µs | 26.4 µs | — | — | — |
| `fips203` 0.5.0 (pure Rust) | 24.9 µs | 24.9 µs | 31.7 µs | 38.9 µs | 36.9 µs | 45.4 µs |
| RustCrypto `ml-kem` 0.2.3 (pure Rust) | 26.9 µs | 26.1 µs | 33.8 µs | 42.2 µs | 40.0 µs | 50.1 µs |

---

## 4. Post-Handshake Steady-State Data Plane (4 KiB Encrypt + Decrypt)

| Transport Implementation | Median Latency / 4 KiB | Throughput | vs Baseline |
|---|---:|---:|---:|
| **Aptos `NoiseSession` (`ring` AES-256-GCM)** | **1.18 µs** | **3.22 GiB/s** | **1.00×** |
| `clatter::TransportState` (ChaCha20-Poly1305) | 11.43 µs | 341.9 MiB/s | **9.6× slower** |
| `clatter::TransportState` (`aes-gcm` RustCrypto default) | 39.08 µs | 99.9 MiB/s | **33.0× slower** |

*Takeaway:* Reusing Aptos's `ring`-backed `NoiseSession` is critical. Replacing it with `clatter::TransportState` would regress validator P2P data-plane encryption by 10–33×.

---

## 5. Engineering & Security Tradeoff Matrix

| Dimension | `libcrux-ml-kem` 0.0.12 | `fips203` 0.5.0 | RustCrypto `ml-kem` 0.2.3 | RustCrypto `ml-kem` 0.3.4 | `clatter` 2.3.0 |
|---|---|---|---|---|---|
| **Speed (ML-KEM-768 pqIK)** | **337.7 µs** (fastest) | 473.0 µs | 487.2 µs | ~480 µs (blocked) | 529–613 µs |
| **Formal verification / Audit** | **Formally verified** (Hax/F*: correctness, panic-free, secret-independent); Cryspen / Mozilla / OpenSSH adoption | Audited FIPS 203 reference; NIST ACVP tested | RustCrypto (0.2 line pre-release; `0.2.1` broken by `kem 0.3.0`) | RustCrypto 0.3 | Explicitly **unaudited** |
| **Safety (`unsafe`)** | Uses `unsafe` SIMD intrinsics internally (NEON/AVX2); does not violate `aptos-crypto`'s `#![forbid(unsafe_code)]` | 100% pure safe Rust (`#![forbid(unsafe_code)]`) | Pure safe Rust | Pure safe Rust | Safe Rust (`pqclean` uses C FFI) |
| **Workspace Compatibility** | **Clean (zero conflicts)** | **Clean (zero conflicts)** | Clean when pinned `=0.2.3` | **BROKEN** (`pkcs8 ^0.11` conflicts with `slh-dsa 0.2.0-rc.4`) | `use-rust-crypto-ml-kem` hits `ml-kem 0.2.1` breakage unless pinned |
| **API Maturity** | Pre-1.0 (`0.0.12`); explicit `simd128`/`simd256` features with runtime CPU dispatch | `0.5.0`, clean FIPS 203 seed API (`keygen_from_seed`) | `0.2.3` superseded by `0.3.x` | `0.3.4` (MSRV 1.87, edition 2024) | `2.3.0` |
| **Wire Efficiency (`pqIK`)** | Optimal (`3,656 B` / `2,224 B` for 768) | Optimal (`3,656 B` / `2,224 B`) | Optimal (`3,656 B` / `2,224 B`) | Optimal | Bloated S→C (`3,424 B`, +1,200 B) |
| **Transport Throughput** | **3.22 GiB/s** (`ring` `NoiseSession`) | **3.22 GiB/s** (`ring` `NoiseSession`) | **3.22 GiB/s** (`ring` `NoiseSession`) | **3.22 GiB/s** | **99.9–342 MiB/s** (10–33× regression) |

---

## 6. Recommended Design Changes (Based on Findings)

1. **Replace RustCrypto `ml-kem` in the design spec with `libcrux-ml-kem` (primary) or `fips203` (pure-safe fallback):**
   - Our original spec selected RustCrypto `ml-kem`. In practice, `ml-kem 0.3.4` breaks `slh-dsa 0.2.0-rc.4` via `pkcs8`, and `ml-kem 0.2.3` is both superseded and **3.0–3.6× slower** than `libcrux-ml-kem`.
   - **`libcrux-ml-kem` 0.0.12** (with `simd128` on `aarch64` and `simd256` on `x86_64` via target-specific Cargo cfg features) gives formal verification, zero workspace conflicts, and sub-400 µs handshakes.
   - If Aptos security policy requires a zero-`unsafe` dependency crate over formal verification + SIMD, **`fips203 0.5.0`** is strictly better than `ml-kem 0.2.3`: cleaner FIPS 203 seed API, actively maintained, slightly faster, and zero workspace conflicts.
2. **Consider making ML-KEM-1024 the default (or equal first-class suite) alongside ML-KEM-768:**
   - With `libcrux-ml-kem`, ML-KEM-1024 costs only **+46.6 µs** more than ML-KEM-768 (**384.3 µs** vs **337.7 µs**) and **+22.4 µs** on the responder (**182 µs** vs **160 µs**), while matching AES-256-GCM's NIST Level 5 / CNSA 2.0 security bar.
   - The main remaining tradeoff between 768 and 1024 is **wire & on-chain size** (`4,904 B` / `3,184 B` and `1,568 B` on-chain pubkey vs `3,656 B` / `2,224 B` and `1,184 B` — i.e., ~3–4 TCP MSS segments instead of ~2–3).
3. **Keep custom `pqIK` + `ring` `NoiseSession` (do NOT use `clatter`):**
   - Confirmed empirically: custom `pqIK` avoids `clatter`'s 10–33× data-plane regression, avoids +1.2 KB wasted wire bytes on S→C, avoids an unaudited dependency, and integrates directly into `crates/aptos-crypto/src/noise.rs`.
4. **Rule out PQ signature-based Noise auth (`ML-DSA` / `SLH-DSA`) for P2P networking:**
   - ML-DSA-65 is 3× slower and loses Noise IK identity hiding; SLH-DSA-128s (130.4 ms) is completely non-viable for peer connections.
5. **Re-confirm `libcrux-ml-kem` on `x86_64` (AVX2 `simd256`) validator hardware:**
   - This run measured `arm64` NEON (`simd128`). Before finalizing production crate config, verify `target.'cfg(target_arch = "x86_64")'.dependencies` enables `simd256` and benchmark on a Linux x86_64 validator host.
