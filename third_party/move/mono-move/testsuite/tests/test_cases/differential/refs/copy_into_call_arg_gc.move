// RUN: publish --print(micro-ops)
module 0x42::copy_into_call_arg_gc {
    struct P has copy, drop { tag: u64, v: vector<u8> }
    struct O has copy, drop { n: u64, p: P }
    struct OO has copy, drop { m: u64, o: O }
    enum U has copy, drop { A { p: P }, B { p: P, x: u64 } }
    enum D has copy, drop { A { a: u64, p: P }, B { a: u128, p: P } }

    fun id_p(p: &P): &P { p }
    fun id_o(o: &O): &O { o }
    fun id_oo(oo: &OO): &OO { oo }
    fun id_u(u: &U): &U { u }
    fun id_d(d: &D): &D { d }
    fun consume(p: P): u64 { p.tag + (p.v[2] as u64) }
    fun take_wide(w: u128, p: P): u64 { p.tag + (w as u64) + (p.v[2] as u64) }

    public fun read_ref(tag: u64): u64 {
        let p = P { tag, v: vector[1u8, 2, 3] };
        consume(*id_p(&p))
    }

    public fun read_ref_second_arg(tag: u64, w: u128): u64 {
        let p = P { tag, v: vector[1u8, 2, 3] };
        take_wide(w, *id_p(&p))
    }

    public fun ref_field(tag: u64): u64 {
        let o = O { n: 1, p: P { tag, v: vector[1u8, 2, 3] } };
        consume(id_o(&o).p)
    }

    public fun ref_field_chain(tag: u64): u64 {
        let oo = OO { m: 2, o: O { n: 1, p: P { tag, v: vector[1u8, 2, 3] } } };
        consume(id_oo(&oo).o.p)
    }

    public fun variant_field(tag: u64): u64 {
        let u = U::B { p: P { tag, v: vector[1u8, 2, 3] }, x: 1 };
        consume(id_u(&u).p)
    }

    public fun variant_field_by_tag(tag: u64): u64 {
        let d = D::B { a: 1, p: P { tag, v: vector[1u8, 2, 3] } };
        consume(id_d(&d).p)
    }

    public fun copy_local(tag: u64): u64 {
        let p = P { tag, v: vector[1u8, 2, 3] };
        consume(p) + consume(p)
    }

    public fun local_field(tag: u64): u64 {
        let o = O { n: 1, p: P { tag, v: vector[1u8, 2, 3] } };
        consume(o.p) + o.n
    }

    public fun local_field_chain(tag: u64): u64 {
        let oo = OO { m: 2, o: O { n: 1, p: P { tag, v: vector[1u8, 2, 3] } } };
        consume(oo.o.p) + oo.m
    }
}

// RUN: execute 0x42::copy_into_call_arg_gc::read_ref --args 11935946387415367680 --perturb gc
// CHECK: results: 11935946387415367683

// RUN: execute 0x42::copy_into_call_arg_gc::read_ref_second_arg --args 11935946387415367680, 0 --perturb gc
// CHECK: results: 11935946387415367683

// RUN: execute 0x42::copy_into_call_arg_gc::ref_field --args 11935946387415367680 --perturb gc
// CHECK: results: 11935946387415367683

// RUN: execute 0x42::copy_into_call_arg_gc::ref_field_chain --args 11935946387415367680 --perturb gc
// CHECK: results: 11935946387415367683

// RUN: execute 0x42::copy_into_call_arg_gc::variant_field --args 11935946387415367680 --perturb gc
// CHECK: results: 11935946387415367683

// RUN: execute 0x42::copy_into_call_arg_gc::variant_field_by_tag --args 11935946387415367680 --perturb gc
// CHECK: results: 11935946387415367683

// RUN: execute 0x42::copy_into_call_arg_gc::copy_local --args 5 --perturb gc
// CHECK: results: 16

// RUN: execute 0x42::copy_into_call_arg_gc::local_field --args 5 --perturb gc
// CHECK: results: 9

// RUN: execute 0x42::copy_into_call_arg_gc::local_field_chain --args 5 --perturb gc
// CHECK: results: 10
