#!/usr/bin/env python3
# Copyright (c) Aptos Foundation
# Licensed pursuant to the Innovation-Enabling Source Code License, available at https://github.com/aptos-labs/aptos-core/blob/main/LICENSE
"""Regenerates the trimmed ML-DSA-44 test vectors in this directory from upstream files.

The upstream files are large (all parameter sets, all interfaces), so we vendor a filtered and
trimmed copy. Usage (commits are the ones the vendored files were generated from):

    ACVP=c719d09ba78c58c8a2083f0967c23fafb2e088bc
    WYCHEPROOF=c0cfeee0654850a5f407628a00381e6e685227cd
    mkdir -p /tmp/mldsa/acvp /tmp/mldsa/wycheproof
    for t in keyGen sigGen sigVer; do
      curl -sfL -o /tmp/mldsa/acvp/$t.json \
        https://raw.githubusercontent.com/usnistgov/ACVP-Server/$ACVP/gen-val/json-files/ML-DSA-$t-FIPS204/internalProjection.json
    done
    for f in mldsa_44_verify_test mldsa_44_sign_seed_test; do
      curl -sfL -o /tmp/mldsa/wycheproof/$f.json \
        https://raw.githubusercontent.com/C2SP/wycheproof/$WYCHEPROOF/testvectors_v1/$f.json
    done
    python3 trim_vectors.py /tmp/mldsa $ACVP $WYCHEPROOF

Trimming rules (applied uniformly; see each output file's "source" object):
  * Only ML-DSA-44; only pure ML-DSA via the external interface (no HashML-DSA, no external-mu,
    no `*_internal` interface).
  * Inputs are kept verbatim. Outputs that the tests *recompute* (keyGen pk/sk from a seed,
    deterministic/hedged-with-given-rnd signatures) are replaced by their SHA-256 digest, which
    is an equally byte-exact check at a fraction of the size.
  * ACVP sigGen/sigVer: a subset of each group (all empty-context cases, which are the only ones
    aws-lc-rs can check since it has no context API, plus the shortest-message cases).
  * Wycheproof verify: every distinct case is kept; systematic sweeps of the same check are
    sampled (rejection-loop iteration counts 1..39, z infinity-norm violations at random
    indices, invalid c_tilde byte 0..31).
  * Wycheproof sign: the seed file only (our private key *is* the seed); external-mu-only
    cases are dropped. The `noseed` file (expanded private keys) is not vendored because the
    Aptos private key encoding is the 32-byte seed.
"""

import hashlib
import json
import os
import re
import sys


def sha256_hex(hex_str):
    return hashlib.sha256(bytes.fromhex(hex_str)).hexdigest()


def load(path):
    with open(path) as f:
        return json.load(f)


def dump(path, obj):
    with open(path, "w") as f:
        json.dump(obj, f, indent=1)
        f.write("\n")
    print(f"wrote {path}: {os.path.getsize(path)} bytes")


def acvp_source(commit, mode, filt, trimming):
    return {
        "repository": "https://github.com/usnistgov/ACVP-Server",
        "commit": commit,
        "file": f"gen-val/json-files/ML-DSA-{mode}-FIPS204/internalProjection.json",
        "filter": filt,
        "trimming": trimming,
        "generator": "crates/aptos-crypto/test_vectors/ml_dsa_44/trim_vectors.py",
    }


def is_pure_external_44(g):
    return (
        g["parameterSet"] == "ML-DSA-44"
        and g["signatureInterface"] == "external"
        and g["preHash"] == "pure"
        and not g["externalMu"]
    )


def acvp_keygen(src, commit):
    d = load(os.path.join(src, "acvp", "keyGen.json"))
    tests = []
    for g in d["testGroups"]:
        if g["parameterSet"] != "ML-DSA-44":
            continue
        for t in g["tests"]:
            tests.append(
                {
                    "tcId": t["tcId"],
                    "seed": t["seed"].lower(),
                    "pk_sha256": sha256_hex(t["pk"]),
                    "sk_sha256": sha256_hex(t["sk"]),
                }
            )
    return {
        "source": acvp_source(
            commit,
            "keyGen",
            "parameterSet == ML-DSA-44 (all test cases)",
            "pk (1,312 bytes) and expanded sk (2,560 bytes) replaced by their SHA-256",
        ),
        "tests": tests,
    }


def pick_subset(tests, n_shortest):
    """All empty-context tests, plus the `n_shortest` shortest-message tests with a context."""
    empty = [t for t in tests if t["context"] == ""]
    others = sorted(
        (t for t in tests if t["context"] != ""), key=lambda t: (len(t["message"]), t["tcId"])
    )
    return sorted(empty + others[:n_shortest], key=lambda t: t["tcId"])


def acvp_siggen(src, commit):
    d = load(os.path.join(src, "acvp", "sigGen.json"))
    tests = []
    for g in d["testGroups"]:
        if not is_pure_external_44(g):
            continue
        for t in pick_subset(g["tests"], 3):
            out = {
                "tgId": g["tgId"],
                "tcId": t["tcId"],
                "deterministic": g["deterministic"],
                "message": t["message"].lower(),
                "context": t["context"].lower(),
            }
            if not g["deterministic"]:
                out["rnd"] = t["rnd"].lower()
            out["sk"] = t["sk"].lower()
            out["pk"] = t["pk"].lower()
            out["signature_sha256"] = sha256_hex(t["signature"])
            tests.append(out)
    return {
        "source": acvp_source(
            commit,
            "sigGen",
            "parameterSet == ML-DSA-44, signatureInterface == external, preHash == pure, "
            "externalMu == false; per group: every empty-context case plus the 3 "
            "shortest-message cases",
            "signature replaced by its SHA-256 (the tests recompute it); sk is the expanded "
            "2,560-byte FIPS 204 skEncode",
        ),
        "tests": tests,
    }


def acvp_sigver(src, commit):
    d = load(os.path.join(src, "acvp", "sigVer.json"))
    tests = []
    for g in d["testGroups"]:
        if not is_pure_external_44(g):
            continue
        chosen = {t["tcId"]: t for t in g["tests"] if t["context"] == ""}
        by_reason = {}
        for t in sorted(g["tests"], key=lambda t: (len(t["message"]), t["tcId"])):
            by_reason.setdefault(t["reason"], t)
        for t in by_reason.values():
            chosen[t["tcId"]] = t
        for tc_id in sorted(chosen):
            t = chosen[tc_id]
            tests.append(
                {
                    "tgId": g["tgId"],
                    "tcId": t["tcId"],
                    "testPassed": t["testPassed"],
                    "reason": t["reason"],
                    "pk": t["pk"].lower(),
                    "message": t["message"].lower(),
                    "context": t["context"].lower(),
                    "signature": t["signature"].lower(),
                }
            )
    return {
        "source": acvp_source(
            commit,
            "sigVer",
            "parameterSet == ML-DSA-44, signatureInterface == external, preHash == pure, "
            "externalMu == false; every empty-context case plus the shortest-message case "
            "for each distinct `reason`",
            "unused fields (sk, hashAlg, deferred) dropped",
        ),
        "tests": tests,
    }


ITERATIONS = re.compile(r"^signature that takes (\d+) iteration\(s\)$")
NORM = re.compile(r"^violate index \d+ in the (positive|negative) direction$")
C_TILDE = re.compile(r"^signature where the (\d+)-th byte of c_tilde is invalid$")


def wycheproof_verify(src, commit):
    d = load(os.path.join(src, "wycheproof", "mldsa_44_verify_test.json"))
    all_tests = [t for g in d["testGroups"] for t in g["tests"]]
    iterations = [int(m.group(1)) for t in all_tests if (m := ITERATIONS.match(t["comment"]))]
    keep_iterations = {min(iterations), max(iterations)}
    norm_seen = {"positive": 0, "negative": 0}

    def keep(t):
        if m := ITERATIONS.match(t["comment"]):
            return int(m.group(1)) in keep_iterations
        if m := NORM.match(t["comment"]):
            norm_seen[m.group(1)] += 1
            return norm_seen[m.group(1)] <= 4
        if m := C_TILDE.match(t["comment"]):
            return int(m.group(1)) in {0, 1, 15, 31}
        return True

    groups = []
    for g in d["testGroups"]:
        tests = []
        for t in g["tests"]:
            if not keep(t):
                continue
            out = {"tcId": t["tcId"], "comment": t["comment"], "flags": t["flags"]}
            out["msg"] = t["msg"]
            if "ctx" in t:
                out["ctx"] = t["ctx"]
            out["sig"] = t["sig"]
            out["result"] = t["result"]
            tests.append(out)
        if tests:
            groups.append({"publicKey": g["publicKey"], "tests": tests})
    return {
        "source": {
            "repository": "https://github.com/C2SP/wycheproof",
            "commit": commit,
            "file": "testvectors_v1/mldsa_44_verify_test.json",
            "filter": "all distinct cases; sampled sweeps: 'signature that takes N iteration(s)' "
            "(min and max N), 'violate index i in the +/- direction' (first 4 per direction), "
            "'i-th byte of c_tilde is invalid' (i in {0, 1, 15, 31})",
            "trimming": "publicKeyDer, source and notes dropped",
            "numberOfTestsUpstream": d["numberOfTests"],
            "generator": "crates/aptos-crypto/test_vectors/ml_dsa_44/trim_vectors.py",
        },
        "notes": {k: v["description"] for k, v in d["notes"].items()},
        "testGroups": groups,
    }


def wycheproof_sign_seed(src, commit):
    d = load(os.path.join(src, "wycheproof", "mldsa_44_sign_seed_test.json"))
    groups = []
    for g in d["testGroups"]:
        tests = []
        for t in g["tests"]:
            if "Internal" in t["flags"] or t.get("msg") is None:
                continue  # external-mu only: not expressible via the pure ML-DSA interface
            out = {"tcId": t["tcId"], "comment": t["comment"], "flags": t["flags"], "msg": t["msg"]}
            if "ctx" in t:
                out["ctx"] = t["ctx"]
            if "rnd" in t:
                out["rnd"] = t["rnd"]
            if t["sig"]:
                out["sig_sha256"] = sha256_hex(t["sig"])
            out["result"] = t["result"]
            tests.append(out)
        if not tests:
            continue
        group = {"privateSeed": g["privateSeed"]}
        if g.get("publicKey"):
            group["pk_sha256"] = sha256_hex(g["publicKey"])
        group["tests"] = tests
        groups.append(group)
    return {
        "source": {
            "repository": "https://github.com/C2SP/wycheproof",
            "commit": commit,
            "file": "testvectors_v1/mldsa_44_sign_seed_test.json",
            "filter": "all cases except external-mu-only ones (flag 'Internal')",
            "trimming": "publicKey and sig replaced by their SHA-256 (the tests recompute them "
            "from privateSeed); privateKeyPkcs8, source and notes dropped",
            "numberOfTestsUpstream": d["numberOfTests"],
            "generator": "crates/aptos-crypto/test_vectors/ml_dsa_44/trim_vectors.py",
        },
        "testGroups": groups,
    }


def main():
    if len(sys.argv) != 4:
        sys.exit(__doc__)
    src, acvp_commit, wycheproof_commit = sys.argv[1:]
    out = os.path.dirname(os.path.abspath(__file__))
    dump(os.path.join(out, "acvp_keygen.json"), acvp_keygen(src, acvp_commit))
    dump(os.path.join(out, "acvp_siggen.json"), acvp_siggen(src, acvp_commit))
    dump(os.path.join(out, "acvp_sigver.json"), acvp_sigver(src, acvp_commit))
    dump(os.path.join(out, "wycheproof_verify.json"), wycheproof_verify(src, wycheproof_commit))
    dump(
        os.path.join(out, "wycheproof_sign_seed.json"),
        wycheproof_sign_seed(src, wycheproof_commit),
    )


if __name__ == "__main__":
    main()
