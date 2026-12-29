// Copyright (c) Aptos Foundation
// Licensed pursuant to the Innovation-Enabling Source Code License, available at https://github.com/aptos-labs/aptos-core/blob/main/LICENSE
//
// Independent cross-SDK reference for the public test vector in profile_examples.yaml.
// In a disposable npm project: npm install --ignore-scripts @aptos-labs/ts-sdk@8.0.2
// Copy this file next to node_modules and run: node petra_hybrid_reference.mjs
// This uses the documented Petra v1 derivation, NOT code from a Petra wallet or a live account.
import assert from "node:assert/strict";
import { hkdfSync } from "node:crypto";
import { Ed25519PrivateKey, MultiKey } from "@aptos-labs/ts-sdk";
import { SlhDsaSha2128sPrivateKey } from "@aptos-labs/ts-sdk/slh-dsa-sha2-128s";

// Public RFC 8032 Ed25519 test 1. Never use as a real account.
const seed = Buffer.from("9d61b19deffd5a60ba844af492ec2cc44449c5697b326919703bac031cae7f60", "hex");
const derived = new Uint8Array(hkdfSync("sha512", seed, "aptos-slh-dsa-sha2-128s-v1",
  "SLH-DSA-SHA2-128s private key from Ed25519 private key", 48));
const ed = new Ed25519PrivateKey(seed).publicKey();
const slh = new SlhDsaSha2128sPrivateKey(derived).publicKey();
const multiKey = new MultiKey({ publicKeys: [ed, slh], signaturesRequired: 2 });
assert.equal(slh.toString(), "0xf9076ffdf1b3aec423bb06c0a5685f9a317ca0cf9cdf05f92936e1a5e856edfd");
assert.equal(ed.authKey().derivedAddress().toString(), "0x63c5215e87770d17b9f4cd47c777e322f4eb152cfd2054c1080fd9d57c48913b");
assert.equal(multiKey.authKey().derivedAddress().toString(), "0x5d347e74caeeebb7cf9487968a4a00896177d01fe6e8cbe9f4d64652d287ddad");
