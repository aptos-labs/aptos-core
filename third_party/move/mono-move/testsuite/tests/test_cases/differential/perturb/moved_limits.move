// `recurse` alternates between `ping` and `pong` until the stack overflows.
// Their frames differ, so changing the layout or skipping a pass can change
// which function overflows. When the unperturbed retry also overflows, the
// harness reports its error. `CHECK-ERROR-PARITY` compares the reported
// location and error details with V1.
//
// `hoard` keeps every inner vector reachable from the outer vector. With
// a 4096-byte heap, the reported MonoMove error must name an 80-byte
// allocation that still fails after GC. V1 ignores the heap-size setting and
// returns the length of the outer vector, 100.
//
// Only a skipped pass can move the heap limit here. Changing the frame
// layout alone can move the stack limit. Frame poisoning and forced GC
// preserve both limits, so the harness checks those perturbed results
// without an unperturbed retry.

// RUN: publish
module 0x42::moved_limits {
    use std::vector;

    fun ping(n: u64): u64 {
        pong(n + 1) + 1
    }

    fun pong(n: u64): u64 {
        let a = n + 3;
        let b = a + 5;
        let c = b + 7;
        ping(c) + a + b + c
    }

    public fun recurse(): u64 {
        ping(0)
    }

    public fun hoard(n: u64): u64 {
        let all = vector::empty<vector<u64>>();
        let i = 0;
        while (i < n) {
            let inner = vector::empty<u64>();
            let j = 0;
            while (j < 8) {
                vector::push_back(&mut inner, i * j);
                j = j + 1;
            };
            vector::push_back(&mut all, inner);
            i = i + 1;
        };
        vector::length(&all)
    }
}

// RUN: execute 0x42::moved_limits::recurse
// CHECK-V1-SUBSTR: CALL_STACK_OVERFLOW
// CHECK-V2: error: stack overflow
// CHECK-ERROR-PARITY
// RUN: execute 0x42::moved_limits::recurse --perturb layout=1
// CHECK-V1-SUBSTR: CALL_STACK_OVERFLOW
// CHECK-V2: error: stack overflow
// CHECK-ERROR-PARITY
// RUN: execute 0x42::moved_limits::recurse --perturb layout=2
// CHECK-V1-SUBSTR: CALL_STACK_OVERFLOW
// CHECK-V2: error: stack overflow
// CHECK-ERROR-PARITY
// RUN: execute 0x42::moved_limits::recurse --perturb layout=3
// CHECK-V1-SUBSTR: CALL_STACK_OVERFLOW
// CHECK-V2: error: stack overflow
// CHECK-ERROR-PARITY
// RUN: execute 0x42::moved_limits::recurse --perturb layout=4
// CHECK-V1-SUBSTR: CALL_STACK_OVERFLOW
// CHECK-V2: error: stack overflow
// CHECK-ERROR-PARITY
// RUN: execute 0x42::moved_limits::recurse --perturb skip=identity-moves+copy-prop+dce+renumber+fuse-field-chain+fuse-field+fuse-local-field+fuse-imm+fuse-cmp-branch+slot-reuse+stloc-coalesce+local-coalesce
// CHECK-V1-SUBSTR: CALL_STACK_OVERFLOW
// CHECK-V2: error: stack overflow
// CHECK-ERROR-PARITY
// RUN: execute 0x42::moved_limits::recurse --perturb poison
// CHECK-V1-SUBSTR: CALL_STACK_OVERFLOW
// CHECK-V2: error: stack overflow
// CHECK-ERROR-PARITY
// RUN: execute 0x42::moved_limits::recurse --perturb gc
// CHECK-V1-SUBSTR: CALL_STACK_OVERFLOW
// CHECK-V2: error: stack overflow
// CHECK-ERROR-PARITY
// RUN: execute 0x42::moved_limits::recurse --perturb poison=5,gc
// CHECK-V1-SUBSTR: CALL_STACK_OVERFLOW
// CHECK-V2: error: stack overflow
// CHECK-ERROR-PARITY

// RUN: execute 0x42::moved_limits::hoard --args 100 --heap-size 4096
// CHECK-V1: results: 100
// CHECK-V2: error: out of heap memory after GC (requested 80 bytes)
// RUN: execute 0x42::moved_limits::hoard --args 100 --heap-size 4096 --perturb layout=1
// CHECK-V1: results: 100
// CHECK-V2: error: out of heap memory after GC (requested 80 bytes)
// RUN: execute 0x42::moved_limits::hoard --args 100 --heap-size 4096 --perturb layout=2
// CHECK-V1: results: 100
// CHECK-V2: error: out of heap memory after GC (requested 80 bytes)
// RUN: execute 0x42::moved_limits::hoard --args 100 --heap-size 4096 --perturb skip=identity-moves+copy-prop+dce+renumber+fuse-field-chain+fuse-field+fuse-local-field+fuse-imm+fuse-cmp-branch+slot-reuse+stloc-coalesce+local-coalesce
// CHECK-V1: results: 100
// CHECK-V2: error: out of heap memory after GC (requested 80 bytes)
// RUN: execute 0x42::moved_limits::hoard --args 100 --heap-size 4096 --perturb poison
// CHECK-V1: results: 100
// CHECK-V2: error: out of heap memory after GC (requested 80 bytes)
// RUN: execute 0x42::moved_limits::hoard --args 100 --heap-size 4096 --perturb gc
// CHECK-V1: results: 100
// CHECK-V2: error: out of heap memory after GC (requested 80 bytes)
// RUN: execute 0x42::moved_limits::hoard --args 100 --heap-size 4096 --perturb poison,gc
// CHECK-V1: results: 100
// CHECK-V2: error: out of heap memory after GC (requested 80 bytes)
