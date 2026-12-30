{#
Copyright (c) The Diem Core Contributors
SPDX-License-Identifier: Apache-2.0

This files contains a Tera Rust template for the prover's Boogie prelude.
(See https://docs.rs/tera/latest/tera/).

The following variables and filters are bound in the template context:

- options: contains the crate::options::BoogieOptions structure
- vec_instances: a list of crate::TypeInfo's for all vector instantiations

Below we include macros and data type theories. Notice that Tera requires to
include macros before any actual content in the template. Also note the implementation
bound to included theories is determined by the function `crate::add_prelude`, based on
options provided to the prover.
#}

{% import "native" as native %}
{% include "vector-theory" %}
{% include "multiset-theory" %}
{% include "table-theory" %}
{%- if options.custom_natives -%}
{% include "custom-natives" %}
{%- endif %}

// ============================================================================================
// Integer Types

// Signed division / modulus with Move runtime semantics: truncate toward
// zero (the remainder takes the sign of the dividend), not Boogie's
// built-in Euclidean `div`/`mod`. Defined once here and reused by both the
// signed procedure bodies below and by the spec translator. The branch on
// dividend sign keeps the SMT formula linear (no `*` in conditions); for
// unsigned operands Boogie's `div`/`mod` is emitted directly because the
// two semantics coincide when both operands are non-negative.
function {:inline} $signed_div(a: int, b: int): int {
    if a >= 0 then a div b else -((-a) div b)
}
function {:inline} $signed_mod(a: int, b: int): int {
    if a >= 0 then a mod b else -((-a) mod b)
}

// Constants, Instructions, and Procedures needed by both unsigned and signed integers, but defined separately.
{% macro integer_type(name, typename, min, max, signed) %}
const $MIN_{{name}}: int;
const $MAX_{{name}}: int;
axiom $MIN_{{name}} == {{min}};
axiom $MAX_{{name}} == {{max}};

function $IsValid'{{typename}}'(v: int): bool {
  v >= $MIN_{{name}} && v <= $MAX_{{name}}
}

function {:inline} $IsEqual'{{typename}}'(x: int, y: int): bool {
    x == y
}

procedure {:inline 1} $Cast{{name}}(src: int) returns (dst: int)
{
    if (src < $MIN_{{name}} || src > $MAX_{{name}}) {
        call $ExecFailureAbort();
        return;
    }
    dst := src;
}

procedure {:inline 1} $Add{{name}}(src1: int, src2: int) returns (dst: int)
{
    if (src1 + src2 > $MAX_{{name}} || src1 + src2 < $MIN_{{name}}) {
        call $ExecFailureAbort();
        return;
    }
    dst := src1 + src2;
}

procedure {:inline 1} $Add{{name}}_unchecked(src1: int, src2: int) returns (dst: int)
{
    dst := src1 + src2;
}

procedure {:inline 1} $Sub{{name}}(src1: int, src2: int) returns (dst: int)
{
    if (src1 - src2 > $MAX_{{name}} || src1 - src2 < $MIN_{{name}}) {
        call $ExecFailureAbort();
        return;
    }
    dst := src1 - src2;
}

procedure {:inline 1} $Mul{{name}}(src1: int, src2: int) returns (dst: int)
{
    if (src1 * src2 > $MAX_{{name}} || src1 * src2 < $MIN_{{name}}) {
        call $ExecFailureAbort();
        return;
    }
    dst := src1 * src2;
}

procedure {:inline 1} $Div{{name}}(src1: int, src2: int) returns (dst: int)
{
{%- if signed %}
    // Signed: abort on div-by-zero *and* MIN/-1 (the latter overflows the
    // signed range; Rust runtime returns None from `ix::checked_div`).
    if (src2 == 0 || (src1 == $MIN_{{name}} && src2 == -1)) {
        call $ExecFailureAbort();
        return;
    }
    dst := $signed_div(src1, src2);
{%- else %}
    if (src2 == 0) {
        call $ExecFailureAbort();
        return;
    }
    dst := src1 div src2;
{%- endif %}
}

procedure {:inline 1} $Mod{{name}}(src1: int, src2: int) returns (dst: int)
{
{%- if signed %}
    // Signed: abort on mod-by-zero *and* MIN/-1. Rust's `ix::checked_rem`
    // returns None for `MIN % -1`; the truncated formula would otherwise
    // silently yield 0 since Boogie ints are unbounded.
    if (src2 == 0 || (src1 == $MIN_{{name}} && src2 == -1)) {
        call $ExecFailureAbort();
        return;
    }
    dst := $signed_mod(src1, src2);
{%- else %}
    if (src2 == 0) {
        call $ExecFailureAbort();
        return;
    }
    dst := src1 mod src2;
{%- endif %}
}
{% endmacro %}

{{ self::integer_type(name="U8", typename="u8", min=0, max=255, signed=false) }}
{{ self::integer_type(name="U16", typename="u16", min=0, max=65535, signed=false) }}
{{ self::integer_type(name="U32", typename="u32", min=0, max=4294967295, signed=false) }}
{{ self::integer_type(name="U64", typename="u64", min=0, max="18446744073709551615", signed=false) }}
{{ self::integer_type(name="U128", typename="u128", min=0, max="340282366920938463463374607431768211455", signed=false) }}
{{ self::integer_type(name="U256", typename="u256", min=0, max="115792089237316195423570985008687907853269984665640564039457584007913129639935", signed=false) }}
{{ self::integer_type(name="I8", typename="i8", min=-128, max=127, signed=true) }}
{{ self::integer_type(name="I16", typename="i16", min=-32768, max=32767, signed=true) }}
{{ self::integer_type(name="I32", typename="i32", min=-2147483648, max=2147483647, signed=true) }}
{{ self::integer_type(name="I64", typename="i64", min="-9223372036854775808", max="9223372036854775807", signed=true) }}
{{ self::integer_type(name="I128", typename="i128", min="-170141183460469231731687303715884105728", max="170141183460469231731687303715884105727", signed=true) }}
{{ self::integer_type(name="I256", typename="i256", min="-57896044618658097711785492504343953926634992332820282019728792003956564819968", max="57896044618658097711785492504343953926634992332820282019728792003956564819967", signed=true) }}

// Instructions and Procedures shared by unsigned and signed integers

// uninterpreted function to return an undefined value.
function $undefined_int(): int;

// Unimplemented binary arithmetic operations; return the dst
procedure {:inline 1} $ArithBinaryUnimplemented(src1: int, src2: int) returns (dst: int);

// Instructions and Procedures unique to unsigned integers

// Recursive exponentiation function
// Undefined unless e >=0.  $pow(0,0) is also undefined.
function $pow(n: int, e: int): int {
    if n != 0 && e == 0 then 1
    else if e > 0 then n * $pow(n, e - 1)
    else $undefined_int()
}

function $shl(src1: int, p: int): int {
    src1 * $pow(2, p)
}

function $shr(src1: int, p: int): int {
    src1 div $pow(2, p)
}

procedure {:inline 1} $Shr(src1: int, src2: int) returns (dst: int)
{
    var res: int;
    // src2 is a u8
    assume src2 >= 0 && src2 < 256;
    dst := $shr(src1, src2);
}

{% macro shift_funs_and_procs(name, bits) %}
function $shl{{name}}(src1: int, p: int): int {
    (src1 * $pow(2, p)) mod ($MAX_{{name}} + 1)
}

procedure {:inline 1} $Shl{{name}}(src1: int, src2: int) returns (dst: int)
{
    // src2 is a u8
    assume src2 >= 0 && src2 < 256;
    {% if bits > 0 %}
    if (src2 >= {{bits}}) {
        call $ExecFailureAbort();
        return;
    }
    {% endif %}
    dst := $shl{{name}}(src1, src2);
}

procedure {:inline 1} $Shr{{name}}(src1: int, src2: int) returns (dst: int)
{
    // src2 is a u8
    assume src2 >= 0 && src2 < 256;
    {% if bits > 0 %}
    if (src2 >= {{bits}}) {
        call $ExecFailureAbort();
        return;
    }
    {% endif %}
    dst := $shr(src1, src2);
}
{% endmacro %}

{{ self::shift_funs_and_procs(name="U8", bits=8) }}
{{ self::shift_funs_and_procs(name="U16", bits=16) }}
{{ self::shift_funs_and_procs(name="U32", bits=32) }}
{{ self::shift_funs_and_procs(name="U64", bits=64) }}
{{ self::shift_funs_and_procs(name="U128", bits=128) }}
{{ self::shift_funs_and_procs(name="U256", bits=0) }}

// Instructions and Procedures unique to signed integers

{% macro negate_proc(name) %}
procedure {:inline 1} $Negate{{name}}(src: int) returns (dst: int)
{
     if (src <= $MIN_{{name}}) {
        call $ExecFailureAbort();
        return;
    }
    dst := -src;
}
{% endmacro %}

{{ self::negate_proc(name="I8") }}
{{ self::negate_proc(name="I16") }}
{{ self::negate_proc(name="I32") }}
{{ self::negate_proc(name="I64") }}
{{ self::negate_proc(name="I128") }}
{{ self::negate_proc(name="I256") }}

// ============================================================================================
// Logical Procedures

procedure {:inline 1} $Lt(src1: int, src2: int) returns (dst: bool)
{
    dst := src1 < src2;
}

procedure {:inline 1} $Gt(src1: int, src2: int) returns (dst: bool)
{
    dst := src1 > src2;
}

procedure {:inline 1} $Le(src1: int, src2: int) returns (dst: bool)
{
    dst := src1 <= src2;
}

procedure {:inline 1} $Ge(src1: int, src2: int) returns (dst: bool)
{
    dst := src1 >= src2;
}

procedure {:inline 1} $And(src1: bool, src2: bool) returns (dst: bool)
{
    dst := src1 && src2;
}

procedure {:inline 1} $Or(src1: bool, src2: bool) returns (dst: bool)
{
    dst := src1 || src2;
}

procedure {:inline 1} $Not(src: bool) returns (dst: bool)
{
    dst := !src;
}

// ============================================================================================
// Templates for bitvector operations

{%- for impl in bv_instances %}

function {:bvbuiltin "bvand"} $And'Bv{{impl.base}}'(bv{{impl.base}},bv{{impl.base}}) returns(bv{{impl.base}});
function {:bvbuiltin "bvor"} $Or'Bv{{impl.base}}'(bv{{impl.base}},bv{{impl.base}}) returns(bv{{impl.base}});
function {:bvbuiltin "bvxor"} $Xor'Bv{{impl.base}}'(bv{{impl.base}},bv{{impl.base}}) returns(bv{{impl.base}});
function {:bvbuiltin "bvadd"} $Add'Bv{{impl.base}}'(bv{{impl.base}},bv{{impl.base}}) returns(bv{{impl.base}});
function {:bvbuiltin "bvsub"} $Sub'Bv{{impl.base}}'(bv{{impl.base}},bv{{impl.base}}) returns(bv{{impl.base}});
function {:bvbuiltin "bvmul"} $Mul'Bv{{impl.base}}'(bv{{impl.base}},bv{{impl.base}}) returns(bv{{impl.base}});
function {:bvbuiltin "bvudiv"} $Div'Bv{{impl.base}}'(bv{{impl.base}},bv{{impl.base}}) returns(bv{{impl.base}});
function {:bvbuiltin "bvurem"} $Mod'Bv{{impl.base}}'(bv{{impl.base}},bv{{impl.base}}) returns(bv{{impl.base}});
function {:bvbuiltin "bvshl"} $Shl'Bv{{impl.base}}'(bv{{impl.base}},bv{{impl.base}}) returns(bv{{impl.base}});
function {:bvbuiltin "bvlshr"} $Shr'Bv{{impl.base}}'(bv{{impl.base}},bv{{impl.base}}) returns(bv{{impl.base}});
function {:bvbuiltin "bvult"} $Lt'Bv{{impl.base}}'(bv{{impl.base}},bv{{impl.base}}) returns(bool);
function {:bvbuiltin "bvule"} $Le'Bv{{impl.base}}'(bv{{impl.base}},bv{{impl.base}}) returns(bool);
function {:bvbuiltin "bvugt"} $Gt'Bv{{impl.base}}'(bv{{impl.base}},bv{{impl.base}}) returns(bool);
function {:bvbuiltin "bvuge"} $Ge'Bv{{impl.base}}'(bv{{impl.base}},bv{{impl.base}}) returns(bool);

procedure {:inline 1} $AddBv{{impl.base}}(src1: bv{{impl.base}}, src2: bv{{impl.base}}) returns (dst: bv{{impl.base}})
{
    if ($Lt'Bv{{impl.base}}'($Add'Bv{{impl.base}}'(src1, src2), src1)) {
        call $ExecFailureAbort();
        return;
    }
    dst := $Add'Bv{{impl.base}}'(src1, src2);
}

procedure {:inline 1} $AddBv{{impl.base}}_unchecked(src1: bv{{impl.base}}, src2: bv{{impl.base}}) returns (dst: bv{{impl.base}})
{
    dst := $Add'Bv{{impl.base}}'(src1, src2);
}

procedure {:inline 1} $SubBv{{impl.base}}(src1: bv{{impl.base}}, src2: bv{{impl.base}}) returns (dst: bv{{impl.base}})
{
    if ($Lt'Bv{{impl.base}}'(src1, src2)) {
        call $ExecFailureAbort();
        return;
    }
    dst := $Sub'Bv{{impl.base}}'(src1, src2);
}

procedure {:inline 1} $MulBv{{impl.base}}(src1: bv{{impl.base}}, src2: bv{{impl.base}}) returns (dst: bv{{impl.base}})
{
    if (src2 != 0bv{{impl.base}} &&
        $Gt'Bv{{impl.base}}'(src1, $Div'Bv{{impl.base}}'({{impl.max}}bv{{impl.base}}, src2))) {
        call $ExecFailureAbort();
        return;
    }
    dst := $Mul'Bv{{impl.base}}'(src1, src2);
}

procedure {:inline 1} $DivBv{{impl.base}}(src1: bv{{impl.base}}, src2: bv{{impl.base}}) returns (dst: bv{{impl.base}})
{
    if (src2 == 0bv{{impl.base}}) {
        call $ExecFailureAbort();
        return;
    }
    dst := $Div'Bv{{impl.base}}'(src1, src2);
}

procedure {:inline 1} $ModBv{{impl.base}}(src1: bv{{impl.base}}, src2: bv{{impl.base}}) returns (dst: bv{{impl.base}})
{
    if (src2 == 0bv{{impl.base}}) {
        call $ExecFailureAbort();
        return;
    }
    dst := $Mod'Bv{{impl.base}}'(src1, src2);
}

procedure {:inline 1} $AndBv{{impl.base}}(src1: bv{{impl.base}}, src2: bv{{impl.base}}) returns (dst: bv{{impl.base}})
{
    dst := $And'Bv{{impl.base}}'(src1,src2);
}

procedure {:inline 1} $OrBv{{impl.base}}(src1: bv{{impl.base}}, src2: bv{{impl.base}}) returns (dst: bv{{impl.base}})
{
    dst := $Or'Bv{{impl.base}}'(src1,src2);
}

procedure {:inline 1} $XorBv{{impl.base}}(src1: bv{{impl.base}}, src2: bv{{impl.base}}) returns (dst: bv{{impl.base}})
{
    dst := $Xor'Bv{{impl.base}}'(src1,src2);
}

procedure {:inline 1} $LtBv{{impl.base}}(src1: bv{{impl.base}}, src2: bv{{impl.base}}) returns (dst: bool)
{
    dst := $Lt'Bv{{impl.base}}'(src1,src2);
}

procedure {:inline 1} $LeBv{{impl.base}}(src1: bv{{impl.base}}, src2: bv{{impl.base}}) returns (dst: bool)
{
    dst := $Le'Bv{{impl.base}}'(src1,src2);
}

procedure {:inline 1} $GtBv{{impl.base}}(src1: bv{{impl.base}}, src2: bv{{impl.base}}) returns (dst: bool)
{
    dst := $Gt'Bv{{impl.base}}'(src1,src2);
}

procedure {:inline 1} $GeBv{{impl.base}}(src1: bv{{impl.base}}, src2: bv{{impl.base}}) returns (dst: bool)
{
    dst := $Ge'Bv{{impl.base}}'(src1,src2);
}

function $IsValid'bv{{impl.base}}'(v: bv{{impl.base}}): bool {
  $Ge'Bv{{impl.base}}'(v,0bv{{impl.base}}) && $Le'Bv{{impl.base}}'(v,{{impl.max}}bv{{impl.base}})
}

function {:inline} $IsEqual'bv{{impl.base}}'(x: bv{{impl.base}}, y: bv{{impl.base}}): bool {
    x == y
}

procedure {:inline 1} $int2bv{{impl.base}}(src: int) returns (dst: bv{{impl.base}})
{
    if (src > {{impl.max}}) {
        call $ExecFailureAbort();
        return;
    }
    dst := $int2bv.{{impl.base}}(src);
}

procedure {:inline 1} $bv2int{{impl.base}}(src: bv{{impl.base}}) returns (dst: int)
{
    dst := $bv2int.{{impl.base}}(src);
}

function {:builtin "(_ int2bv {{impl.base}})"} $int2bv.{{impl.base}}(i: int) returns (bv{{impl.base}});
function {:builtin "bv2nat"} $bv2int.{{impl.base}}(i: bv{{impl.base}}) returns (int);
axiom (forall n: int :: {$int2bv.{{impl.base}}(n)}
    n >= 0 && n <= {{impl.max}} ==>
    $bv2int.{{impl.base}}($int2bv.{{impl.base}}(n)) == n);
// Bitvector right-shift by 1 equals integer div 2 (unsigned right shift semantic).
// This axiom bridges the bitvector-theory and integer-theory worlds for the prover.
axiom (forall n: bv{{impl.base}} :: {$bv2int.{{impl.base}}($Shr'Bv{{impl.base}}'(n, 1bv{{impl.base}}))}
    $bv2int.{{impl.base}}($Shr'Bv{{impl.base}}'(n, 1bv{{impl.base}})) == $bv2int.{{impl.base}}(n) div 2);

{%- endfor %}

datatype $Range {
    $Range(lb: int, ub: int)
}

function {:inline} $IsValid'bool'(v: bool): bool {
  true
}

function $IsValid'num'(v: int): bool {
  true
}

function $IsValid'address'(v: int): bool {
  // TODO: restrict max to representable addresses?
  v >= 0
}

function {:inline} $IsValidRange(r: $Range): bool {
   $IsValid'u64'(r->lb) &&  $IsValid'u64'(r->ub)
}

// Intentionally not inlined so it serves as a trigger in quantifiers.
function $InRange(r: $Range, i: int): bool {
   r->lb <= i && i < r->ub
}

axiom (forall r: $Range, i:int:: r->lb <= i && i < r->ub ==> $InRange(r, i));

function {:inline} $IsEqual'num'(x: int, y: int): bool {
    x == y
}

function {:inline} $IsEqual'address'(x: int, y: int): bool {
    x == y
}

function {:inline} $IsEqual'bool'(x: bool, y: bool): bool {
    x == y
}

// ============================================================================================
// Memory

datatype $Location {
    // A global resource location: `t` identifies the resource type's memory and `a` is
    // the address, which is unique only within one resource type.
    $Global(t: int, a: int),
    // A local location. `i` is the unique index of the local.
    $Local(i: int),
    // The location of a reference outside of the verification scope, for example, a `&mut` parameter
    // of the function being verified. References with these locations don't need to be written back
    // when mutation ends.
    $Param(i: int),
    // The location of an uninitialized mutation. Using this to make sure that the location
    // will not be equal to any valid mutation locations, i.e., $Local, $Global, or $Param.
    $Uninitialized()
}

// A mutable reference which also carries its current value. Since mutable references
// are single threaded in Move, we can keep them together and treat them as a value
// during mutation until the point they are stored back to their original location.
datatype $Mutation<T> {
    $Mutation(l: $Location, p: Vec int, v: T)
}

// Representation of memory for a given type.
datatype $Memory<T> {
    $Memory(domain: [int]bool, contents: [int]T)
}

// Tuple Types (2-20 elements) for spec functions returning multiple values and
// for the parameter tuples of behavioral predicates over function values
datatype $Tuple2<T1, T2> {
    $Tuple2($0: T1, $1: T2)
}

datatype $Tuple3<T1, T2, T3> {
    $Tuple3($0: T1, $1: T2, $2: T3)
}

datatype $Tuple4<T1, T2, T3, T4> {
    $Tuple4($0: T1, $1: T2, $2: T3, $3: T4)
}

datatype $Tuple5<T1, T2, T3, T4, T5> {
    $Tuple5($0: T1, $1: T2, $2: T3, $3: T4, $4: T5)
}

datatype $Tuple6<T1, T2, T3, T4, T5, T6> {
    $Tuple6($0: T1, $1: T2, $2: T3, $3: T4, $4: T5, $5: T6)
}

datatype $Tuple7<T1, T2, T3, T4, T5, T6, T7> {
    $Tuple7($0: T1, $1: T2, $2: T3, $3: T4, $4: T5, $5: T6, $6: T7)
}

datatype $Tuple8<T1, T2, T3, T4, T5, T6, T7, T8> {
    $Tuple8($0: T1, $1: T2, $2: T3, $3: T4, $4: T5, $5: T6, $6: T7, $7: T8)
}

datatype $Tuple9<T1, T2, T3, T4, T5, T6, T7, T8, T9> {
    $Tuple9($0: T1, $1: T2, $2: T3, $3: T4, $4: T5, $5: T6, $6: T7, $7: T8, $8: T9)
}

datatype $Tuple10<T1, T2, T3, T4, T5, T6, T7, T8, T9, T10> {
    $Tuple10($0: T1, $1: T2, $2: T3, $3: T4, $4: T5, $5: T6, $6: T7, $7: T8, $8: T9, $9: T10)
}

datatype $Tuple11<T1, T2, T3, T4, T5, T6, T7, T8, T9, T10, T11> {
    $Tuple11($0: T1, $1: T2, $2: T3, $3: T4, $4: T5, $5: T6, $6: T7, $7: T8, $8: T9, $9: T10, $10: T11)
}

datatype $Tuple12<T1, T2, T3, T4, T5, T6, T7, T8, T9, T10, T11, T12> {
    $Tuple12($0: T1, $1: T2, $2: T3, $3: T4, $4: T5, $5: T6, $6: T7, $7: T8, $8: T9, $9: T10, $10: T11, $11: T12)
}

datatype $Tuple13<T1, T2, T3, T4, T5, T6, T7, T8, T9, T10, T11, T12, T13> {
    $Tuple13($0: T1, $1: T2, $2: T3, $3: T4, $4: T5, $5: T6, $6: T7, $7: T8, $8: T9, $9: T10, $10: T11, $11: T12, $12: T13)
}

datatype $Tuple14<T1, T2, T3, T4, T5, T6, T7, T8, T9, T10, T11, T12, T13, T14> {
    $Tuple14($0: T1, $1: T2, $2: T3, $3: T4, $4: T5, $5: T6, $6: T7, $7: T8, $8: T9, $9: T10, $10: T11, $11: T12, $12: T13, $13: T14)
}

datatype $Tuple15<T1, T2, T3, T4, T5, T6, T7, T8, T9, T10, T11, T12, T13, T14, T15> {
    $Tuple15($0: T1, $1: T2, $2: T3, $3: T4, $4: T5, $5: T6, $6: T7, $7: T8, $8: T9, $9: T10, $10: T11, $11: T12, $12: T13, $13: T14, $14: T15)
}

datatype $Tuple16<T1, T2, T3, T4, T5, T6, T7, T8, T9, T10, T11, T12, T13, T14, T15, T16> {
    $Tuple16($0: T1, $1: T2, $2: T3, $3: T4, $4: T5, $5: T6, $6: T7, $7: T8, $8: T9, $9: T10, $10: T11, $11: T12, $12: T13, $13: T14, $14: T15, $15: T16)
}

datatype $Tuple17<T1, T2, T3, T4, T5, T6, T7, T8, T9, T10, T11, T12, T13, T14, T15, T16, T17> {
    $Tuple17($0: T1, $1: T2, $2: T3, $3: T4, $4: T5, $5: T6, $6: T7, $7: T8, $8: T9, $9: T10, $10: T11, $11: T12, $12: T13, $13: T14, $14: T15, $15: T16, $16: T17)
}

datatype $Tuple18<T1, T2, T3, T4, T5, T6, T7, T8, T9, T10, T11, T12, T13, T14, T15, T16, T17, T18> {
    $Tuple18($0: T1, $1: T2, $2: T3, $3: T4, $4: T5, $5: T6, $6: T7, $7: T8, $8: T9, $9: T10, $10: T11, $11: T12, $12: T13, $13: T14, $14: T15, $15: T16, $16: T17, $17: T18)
}

datatype $Tuple19<T1, T2, T3, T4, T5, T6, T7, T8, T9, T10, T11, T12, T13, T14, T15, T16, T17, T18, T19> {
    $Tuple19($0: T1, $1: T2, $2: T3, $3: T4, $4: T5, $5: T6, $6: T7, $7: T8, $8: T9, $9: T10, $10: T11, $11: T12, $12: T13, $13: T14, $14: T15, $15: T16, $16: T17, $17: T18, $18: T19)
}

datatype $Tuple20<T1, T2, T3, T4, T5, T6, T7, T8, T9, T10, T11, T12, T13, T14, T15, T16, T17, T18, T19, T20> {
    $Tuple20($0: T1, $1: T2, $2: T3, $3: T4, $4: T5, $5: T6, $6: T7, $7: T8, $8: T9, $9: T10, $10: T11, $11: T12, $12: T13, $13: T14, $14: T15, $15: T16, $16: T17, $17: T18, $18: T19, $19: T20)
}

{%- for tuple in tuple_instances %}

function {:inline} $IsValid'$tup{{tuple.arity}}'{{tuple.suffix}}''(t: $Tuple{{tuple.arity}}{% for e in tuple.elements %} ({{e.name}}){% endfor %}): bool {
    {% for e in tuple.elements %}$IsValid'{{e.suffix}}'(t->${{loop.index0}}){% if not loop.last %} && {% endif %}{% endfor %}

}

{%- if tuple.has_ghost %}

function {:inline} $IsEqual'$tup{{tuple.arity}}'{{tuple.suffix}}''(t1: $Tuple{{tuple.arity}}{% for e in tuple.elements %} ({{e.name}}){% endfor %}, t2: $Tuple{{tuple.arity}}{% for e in tuple.elements %} ({{e.name}}){% endfor %}): bool {
    {% for e in tuple.elements %}$IsEqual'{{e.suffix}}'(t1->${{loop.index0}}, t2->${{loop.index0}}){% if not loop.last %} && {% endif %}{% endfor %}

}
{%- endif %}
{%- endfor %}

function {:builtin "MapConst"} $ConstMemoryDomain(v: bool): [int]bool;
function {:builtin "MapConst"} $ConstMemoryContent<T>(v: T): [int]T;
axiom $ConstMemoryDomain(false) == (lambda i: int :: false);
axiom $ConstMemoryDomain(true) == (lambda i: int :: true);


// Dereferences a mutation.
function {:inline} $Dereference<T>(ref: $Mutation T): T {
    ref->v
}

// Update the value of a mutation.
function {:inline} $UpdateMutation<T>(m: $Mutation T, v: T): $Mutation T {
    $Mutation(m->l, m->p, v)
}

// Havoc the content of the mutation, preserving location and path.
procedure {:inline 1} $HavocMutation<T>(m: $Mutation T) returns (r: $Mutation T) {
    r->l := m->l;
    r->p := m->p;
    // r->v stays uninitialized, thus havoced
}

function {:inline} $ChildMutation<T1, T2>(m: $Mutation T1, offset: int, v: T2): $Mutation T2 {
    $Mutation(m->l, ExtendVec(m->p, offset), v)
}

// Return true if two mutations share the location and path
function {:inline} $IsSameMutation<T1, T2>(parent: $Mutation T1, child: $Mutation T2 ): bool {
    parent->l == child->l && parent->p == child->p
}

// Return true if the mutation is a parent of a child which was derived with the given edge offset. This
// is used to implement write-back choices.
function {:inline} $IsParentMutation<T1, T2>(parent: $Mutation T1, edge: int, child: $Mutation T2 ): bool {
    parent->l == child->l &&
    (var pp := parent->p;
    (var cp := child->p;
    (var pl := LenVec(pp);
    (var cl := LenVec(cp);
     cl == pl + 1 &&
     (forall i: int:: i >= 0 && i < pl ==> ReadVec(pp, i) ==  ReadVec(cp, i)) &&
     $EdgeMatches(ReadVec(cp, pl), edge)
    ))))
}

// Return true if the mutation is a parent of a child, for hyper edge.
function {:inline} $IsParentMutationHyper<T1, T2>(parent: $Mutation T1, hyper_edge: Vec int, child: $Mutation T2 ): bool {
    parent->l == child->l &&
    (var pp := parent->p;
    (var cp := child->p;
    (var pl := LenVec(pp);
    (var cl := LenVec(cp);
    (var el := LenVec(hyper_edge);
     cl == pl + el &&
     (forall i: int:: i >= 0 && i < pl ==> ReadVec(pp, i) == ReadVec(cp, i)) &&
     (forall i: int:: i >= 0 && i < el ==> $EdgeMatches(ReadVec(cp, pl + i), ReadVec(hyper_edge, i)))
    )))))
}

function {:inline} $EdgeMatches(edge: int, edge_pattern: int): bool {
    edge_pattern == -1 // wildcard
    || edge_pattern == edge
}



function {:inline} $SameLocation<T1, T2>(m1: $Mutation T1, m2: $Mutation T2): bool {
    m1->l == m2->l
}

function {:inline} $HasGlobalLocation<T>(m: $Mutation T): bool {
    (m->l) is $Global
}

function {:inline} $HasLocalLocation<T>(m: $Mutation T, idx: int): bool {
    m->l == $Local(idx)
}

function {:inline} $GlobalLocationAddress<T>(m: $Mutation T): int {
    (m->l)->a
}



// Tests whether resource exists.
function {:inline} $ResourceExists<T>(m: $Memory T, addr: int): bool {
    m->domain[addr]
}

// Obtains Value of given resource.
function {:inline} $ResourceValue<T>(m: $Memory T, addr: int): T {
    m->contents[addr]
}

// Update resource.
function {:inline} $ResourceUpdate<T>(m: $Memory T, a: int, v: T): $Memory T {
    $Memory(m->domain[a := true], m->contents[a := v])
}

// Remove resource.
function {:inline} $ResourceRemove<T>(m: $Memory T, a: int): $Memory T {
    $Memory(m->domain[a := false], m->contents)
}

// Copies resource from memory s to m.
function {:inline} $ResourceCopy<T>(m: $Memory T, s: $Memory T, a: int): $Memory T {
    $Memory(m->domain[a := s->domain[a]],
            m->contents[a := s->contents[a]])
}

// ============================================================================================
// Abort Handling

var $abort_flag: bool;
var $abort_code: int;

function {:inline} $process_abort_code(code: int): int {
    code
}

const $EXEC_FAILURE_CODE: int;
axiom $EXEC_FAILURE_CODE == -1;

// TODO(wrwg): currently we map aborts of native functions like those for vectors also to
//   execution failure. This may need to be aligned with what the runtime actually does.

procedure {:inline 1} $ExecFailureAbort() {
    $abort_flag := true;
    $abort_code := $EXEC_FAILURE_CODE;
}

procedure {:inline 1} $Abort(code: int) {
    $abort_flag := true;
    $abort_code := code;
}

function {:inline} $StdError(cat: int, reason: int): int {
    reason * 256 + cat
}

// The encoding of `std::error::canonical`, which Move sources raise through
// `error::invalid_argument(r)`, `error::invalid_state(r)`, ... ; `$StdError`
// is the legacy encoding of the table natives.
function {:inline} $CanonicalError(cat: int, reason: int): int {
    cat * 65536 + reason
}

procedure {:inline 1} $InitVerification() {
    // Set abort_flag to false, and havoc abort_code
    $abort_flag := false;
    havoc $abort_code;
    // Initialize event store
    call $InitEventStore();
}

// ============================================================================================
// Instructions


// Template for cast and shift operations of bitvector types

{%- for impl in bv_instances %}
{%- for instance in sh_instances %}
{%- set base_diff = impl.base - instance %}

procedure {:inline 1} $CastBv{{instance}}to{{impl.base}}(src: bv{{instance}}) returns (dst: bv{{impl.base}})
{
    {%- if base_diff < 0 %}
    if ($Gt'Bv{{instance}}'(src, {{impl.max}}bv{{instance}})) {
            call $ExecFailureAbort();
            return;
    }
    {%- endif %}
    {%- if base_diff < 0 %}
    dst := src[{{impl.base}}:0];
    {%- elif base_diff == 0 %}
    dst := src;
    {%- else %}
    dst := 0bv{{base_diff}} ++ src;
    {%- endif %}
}

function $shlBv{{impl.base}}From{{instance}}(src1: bv{{impl.base}}, src2: bv{{instance}}) returns (bv{{impl.base}})
{
    {%- if base_diff > 0 %}
    $Shl'Bv{{impl.base}}'(src1, 0bv{{base_diff}} ++ src2)
    {%- elif base_diff == 0 %}
    $Shl'Bv{{impl.base}}'(src1, src2)
    {%- else %}
    $Shl'Bv{{impl.base}}'(src1, src2[{{impl.base}}:0])
    {%- endif %}
}

procedure {:inline 1} $ShlBv{{impl.base}}From{{instance}}(src1: bv{{impl.base}}, src2: bv{{instance}}) returns (dst: bv{{impl.base}})
{
    {%- if impl.base != 256 or instance != 8 %}
    if ($Ge'Bv{{instance}}'(src2, {{impl.base}}bv{{instance}})) {
        call $ExecFailureAbort();
        return;
    }
    {% else %}
    assume $bv2int.{{instance}}(src2) >= 0 && $bv2int.{{instance}}(src2) < 256;
    {%- endif %}

    {%- if base_diff > 0 %}
    dst := $Shl'Bv{{impl.base}}'(src1, 0bv{{base_diff}} ++ src2);
    {%- elif base_diff == 0 %}
    dst := $Shl'Bv{{impl.base}}'(src1, src2);
    {%- else %}
    dst := $Shl'Bv{{impl.base}}'(src1, src2[{{impl.base}}:0]);
    {%- endif %}
}

function $shrBv{{impl.base}}From{{instance}}(src1: bv{{impl.base}}, src2: bv{{instance}}) returns (bv{{impl.base}})
{
    {%- if base_diff > 0 %}
    $Shr'Bv{{impl.base}}'(src1, 0bv{{base_diff}} ++ src2)
    {%- elif base_diff == 0 %}
    $Shr'Bv{{impl.base}}'(src1, src2)
    {%- else %}
    $Shr'Bv{{impl.base}}'(src1, src2[{{impl.base}}:0])
    {%- endif %}
}

procedure {:inline 1} $ShrBv{{impl.base}}From{{instance}}(src1: bv{{impl.base}}, src2: bv{{instance}}) returns (dst: bv{{impl.base}})
{
    {%- if impl.base != 256 or instance != 8 %}
    if ($Ge'Bv{{instance}}'(src2, {{impl.base}}bv{{instance}})) {
        call $ExecFailureAbort();
        return;
    }
    {% else %}
    assume $bv2int.{{instance}}(src2) >= 0 && $bv2int.{{instance}}(src2) < 256;
    {%- endif %}

    {%- if base_diff > 0 %}
    dst := $Shr'Bv{{impl.base}}'(src1, 0bv{{base_diff}} ++ src2);
    {%- elif base_diff == 0 %}
    dst := $Shr'Bv{{impl.base}}'(src1, src2);
    {%- else %}
    dst := $Shr'Bv{{impl.base}}'(src1, src2[{{impl.base}}:0]);
    {%- endif %}
}

{%- endfor %}
{%- endfor %}

// Pack and Unpack are auto-generated for each type T


// ==================================================================================
// Native Vector

function {:inline} $SliceVecByRange<T>(v: Vec T, r: $Range): Vec T {
    SliceVec(v, r->lb, r->ub)
}

{%- for instance in vec_instances %}

// ----------------------------------------------------------------------------------
// Native Vector implementation for element type `{{instance.suffix}}`

{{ native::vector_module(instance=instance) -}}
{%- endfor %}

// ==================================================================================
// Native Table

{%- for instance in table_key_instances %}

// ----------------------------------------------------------------------------------
// Native Table key encoding for type `{{instance.suffix}}`

{{ native::table_key_encoding(instance=instance) -}}
{%- endfor %}

{%- for impl in table_instances %}
{%- for instance in impl.insts %}

// ----------------------------------------------------------------------------------
// Native Table implementation for type `({{instance.0.suffix}},{{instance.1.suffix}})`

{{ native::table_module(impl=impl, instance=instance) -}}
{%- endfor %}
{%- endfor %}

// ==================================================================================
// Native Hash

// Hash is modeled as an otherwise uninterpreted injection.
// In truth, it is not an injection since the domain has greater cardinality
// (arbitrary length vectors) than the co-domain (vectors of length 32).  But it is
// common to assume in code there are no hash collisions in practice.  Fortunately,
// Boogie is not smart enough to recognized that there is an inconsistency.
// FIXME: If we were using a reliable extensional theory of arrays, and if we could use ==
// instead of $IsEqual, we might be able to avoid so many quantified formulas by
// using a sha2_inverse function in the ensures conditions of Hash_sha2_256 to
// assert that sha2/3 are injections without using global quantified axioms.


function $1.hash.sha2(val: Vec int): Vec int;

// This says that Hash_sha2 is bijective.
axiom (forall v1,v2: Vec int :: {$1.hash.sha2(v1), $1.hash.sha2(v2)}
       $IsEqual'vec'u8''(v1, v2) <==> $IsEqual'vec'u8''($1.hash.sha2(v1), $1.hash.sha2(v2)));

procedure $1.hash.sha2_256(val: Vec int) returns (res: Vec int);
ensures res == $1.hash.sha2(val);     // returns Hash_sha2 Value
ensures $IsValid'vec'u8''(res);    // result is a legal vector of U8s.
ensures LenVec(res) == 32;               // result is 32 bytes.

// Spec version of Move native function.
function {:inline} $1.hash.$sha2_256(val: Vec int): Vec int {
    $1.hash.sha2(val)
}

// similarly for Hash_sha3
function $1.hash.sha3(val: Vec int): Vec int;

axiom (forall v1,v2: Vec int :: {$1.hash.sha3(v1), $1.hash.sha3(v2)}
       $IsEqual'vec'u8''(v1, v2) <==> $IsEqual'vec'u8''($1.hash.sha3(v1), $1.hash.sha3(v2)));

procedure $1.hash.sha3_256(val: Vec int) returns (res: Vec int);
ensures res == $1.hash.sha3(val);     // returns Hash_sha3 Value
ensures $IsValid'vec'u8''(res);    // result is a legal vector of U8s.
ensures LenVec(res) == 32;               // result is 32 bytes.

// Spec version of Move native function.
function {:inline} $1.hash.$sha3_256(val: Vec int): Vec int {
    $1.hash.sha3(val)
}

// ==================================================================================
// Native string

// TODO: correct implementation of strings

procedure {:inline 1} $1.string.internal_check_utf8(x: Vec int) returns (r: bool) {
}

procedure {:inline 1} $1.string.internal_sub_string(x: Vec int, i: int, j: int) returns (r: Vec int) {
}

procedure {:inline 1} $1.string.internal_index_of(x: Vec int, y: Vec int) returns (r: int) {
}

procedure {:inline 1} $1.string.internal_is_char_boundary(x: Vec int, i: int) returns (r: bool) {
}


// ==================================================================================
// Native diem_account

procedure {:inline 1} $1.DiemAccount.create_signer(
  addr: int
) returns (signer: $signer) {
    // A signer is currently identical to an address.
    signer := $signer(addr);
}

procedure {:inline 1} $1.DiemAccount.destroy_signer(
  signer: $signer
) {
  return;
}

// ==================================================================================
// Native account

procedure {:inline 1} $1.Account.create_signer(
  addr: int
) returns (signer: $signer) {
    // A signer is currently identical to an address.
    signer := $signer(addr);
}

// ==================================================================================
// Native Signer

datatype $signer {
    $signer($addr: int)
}

function {:inline} $IsValid'signer'(s: $signer): bool {
    $IsValid'address'(s->$addr)
}

function {:inline} $IsEqual'signer'(s1: $signer, s2: $signer): bool {
    s1 == s2
}

procedure {:inline 1} $1.signer.borrow_address(signer: $signer) returns (res: int) {
    res := signer->$addr;
}

function {:inline} $1.signer.$borrow_address(signer: $signer): int
{
    signer->$addr
}

function $1.signer.is_txn_signer(s: $signer): bool;

function $1.signer.is_txn_signer_addr(a: int): bool;


// ==================================================================================
// Native signature

// Signature related functionality is handled via uninterpreted functions. This is sound
// currently because we verify every code path based on signature verification with
// an arbitrary interpretation.

function $1.Signature.$ed25519_validate_pubkey(public_key: Vec int): bool;
function $1.Signature.$ed25519_verify(signature: Vec int, public_key: Vec int, message: Vec int): bool;

// Needed because we do not have extensional equality:
axiom (forall k1, k2: Vec int ::
    {$1.Signature.$ed25519_validate_pubkey(k1), $1.Signature.$ed25519_validate_pubkey(k2)}
    $IsEqual'vec'u8''(k1, k2) ==> $1.Signature.$ed25519_validate_pubkey(k1) == $1.Signature.$ed25519_validate_pubkey(k2));
axiom (forall s1, s2, k1, k2, m1, m2: Vec int ::
    {$1.Signature.$ed25519_verify(s1, k1, m1), $1.Signature.$ed25519_verify(s2, k2, m2)}
    $IsEqual'vec'u8''(s1, s2) && $IsEqual'vec'u8''(k1, k2) && $IsEqual'vec'u8''(m1, m2)
    ==> $1.Signature.$ed25519_verify(s1, k1, m1) == $1.Signature.$ed25519_verify(s2, k2, m2));


procedure {:inline 1} $1.Signature.ed25519_validate_pubkey(public_key: Vec int) returns (res: bool) {
    res := $1.Signature.$ed25519_validate_pubkey(public_key);
}

procedure {:inline 1} $1.Signature.ed25519_verify(
        signature: Vec int, public_key: Vec int, message: Vec int) returns (res: bool) {
    res := $1.Signature.$ed25519_verify(signature, public_key, message);
}


// ==================================================================================
// Native bcs::serialize

{%- for instance in bcs_instances %}

// ----------------------------------------------------------------------------------
// Native BCS implementation for element type `{{instance.suffix}}`

{{ native::bcs_module(instance=instance) -}}
{%- endfor %}


// ==================================================================================
// Native from_bcs::from_bytes

{%- for instance in from_bcs_instances %}

// ----------------------------------------------------------------------------------
// Native FROM_BCS implementation for element type `{{instance.suffix}}`

{{ native::from_bcs_module(instance=instance) -}}
{%- endfor %}


{%- if event_store_used %}

// ==================================================================================
// Event store

// Universal representation of an an event. For each concrete event type, we generate a constructor.
type $EventRep;

// Identity of an event stream: the one of an event handle, or the one of all module events.
datatype $EventStream {
{%- if handle_event_instances %}
    $HandleStream(id: {{handle_stream_type}}),
{%- endif %}
    $ModuleStream()
}

// Representation of EventStore that consists of event streams.
datatype $EventStore {
    $EventStore(counter: int, streams: [$EventStream]Multiset $EventRep)
}

// Global state holding EventStore.
var $es: $EventStore;

function {:inline} $EventStore__is_empty(es: $EventStore): bool {
    (es->counter == 0) &&
    (forall stream_id: $EventStream ::
        (var stream := es->streams[stream_id];
        IsEmptyMultiset(stream)))
}

// This function returns (es1 - es2). This function assumes that es2 is a subset of es1.
function {:inline} $EventStore__subtract(es1: $EventStore, es2: $EventStore): $EventStore {
    $EventStore(es1->counter-es2->counter,
        (lambda stream_id: $EventStream ::
        SubtractMultiset(
            es1->streams[stream_id],
            es2->streams[stream_id])))
}

function {:inline} $EventStore__is_subset(es1: $EventStore, es2: $EventStore): bool {
    (es1->counter <= es2->counter) &&
    (forall stream_id: $EventStream ::
        IsSubsetMultiset(
            es1->streams[stream_id],
            es2->streams[stream_id]
        )
    )
}

procedure {:inline 1} $EventStore__diverge(es: $EventStore) returns (es': $EventStore) {
    assume $EventStore__is_subset(es, es');
}

const $EmptyEventStore: $EventStore;
axiom $EventStore__is_empty($EmptyEventStore);

{%- endif %}

{%- if event_handle_intrinsic and handle_event_instances %}

// ==================================================================================
// Native Event module

// Generic code for dealing with mutations (havoc) still requires type and memory declarations.
type $1.event.EventHandleGenerator;
var $1.event.EventHandleGenerator_$memory: $Memory $1.event.EventHandleGenerator;

// Abstract type of event handles.
type $1.event.EventHandle;

// Global state to implement uniqueness of event handles.
var $1.event.EventHandles: [$1.event.EventHandle]bool;

procedure {:inline 1} $InitEventStore() {
    assume $EventStore__is_empty($es);
}

{%- else %}

procedure {:inline 1} $InitEventStore() {
}

{%- endif %}

{%- for instance in event_instances %}

// ----------------------------------------------------------------------------------
// Representation of events of type `{{instance.suffix}}`

{{ native::event_rep(instance=instance) }}

{%- endfor %}

{%- for instance in handle_event_instances %}

// ----------------------------------------------------------------------------------
// Handle events of type `{{instance.suffix}}`

{%- if event_handle_intrinsic %}
{{ native::event_module(instance=instance) }}
{%- endif %}
{{ native::handle_event_ops(instance=instance, stream_sel=handle_stream_sel) }}

{%- endfor %}

{%- for instance in module_event_instances %}

// ----------------------------------------------------------------------------------
// Module events of type `{{instance.suffix}}`

{{ native::module_event_ops(instance=instance) }}

{%- endfor %}

// ============================================================================================
// Type Reflection on Type Parameters

datatype $TypeParamInfo {
    $TypeParamBool(),
    $TypeParamU8(),
    $TypeParamU16(),
    $TypeParamU32(),
    $TypeParamU64(),
    $TypeParamU128(),
    $TypeParamU256(),
    $TypeParamI8(),
    $TypeParamI16(),
    $TypeParamI32(),
    $TypeParamI64(),
    $TypeParamI128(),
    $TypeParamI256(),
    $TypeParamAddress(),
    $TypeParamSigner(),
    $TypeParamVector(e: $TypeParamInfo),
    $TypeParamStruct(a: int, m: Vec int, s: Vec int)
}
