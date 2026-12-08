// These guards use pattern bindings and matched variables directly and inside lambdas.
// Checks that both stay read-only until an arm is selected. The cases cover assignment,
// mutable borrows, writes through references, moves of non-copyable values, and captures
// that would move a value or expose a mutable reference.
module 0xc0ffee::m {
    enum W has copy, drop { W1(u64), W2(u64) }
    struct Coin has drop { v: u64 }
    enum E has drop { V(Coin), N }
    struct S has copy, drop { f: u64 }

    fun clamp(amount: &mut u64, limit: u64) { if (*amount > limit) *amount = limit; }
    fun bump(v: &mut u64): bool { *v = *v + 1; false }
    fun weird(w: &mut W): bool { *w = W::W2(10); false }
    fun consume(c: Coin): bool { c.v > 3 }
    fun set_f(f: &mut u64) { *f = 9; }

    // Pattern-variable assignments across primitive, tuple, and enum matches.

    fun assign_primitive(requested: u64, limit: u64): u64 {
        match (requested) {
            amount if ({ if (amount > limit) amount = limit; amount <= limit }) => amount,
            _ => 0,
        }
    }

    fun assign_primitive_tuple(a: u64, b: u64): u64 {
        match ((a, b)) {
            (x, y) if ({ x = y; x > 1 }) => x,
            _ => 0,
        }
    }

    fun assign_mixed_tuple(w: &W, k: u64): u64 {
        match ((w, k)) {
            (W::W1(_), y) if ({ y = 1; true }) => y,
            _ => 0,
        }
    }

    fun assign_enum_value(w: W): u64 {
        match (w) {
            W::W1(x) if ({ x = 5; true }) => x,
            _ => 0,
        }
    }

    fun assign_enum_ref(w: &W): u64 {
        match (w) {
            W::W1(x) if ({ x = &7; true }) => *x,
            _ => 0,
        }
    }

    // Mutable borrows, reference writes, reference transfers, and moves of bindings.

    fun borrow_primitive(requested: u64, limit: u64): u64 {
        match (requested) {
            amount if ({ clamp(&mut amount, limit); true }) => amount,
            _ => 0,
        }
    }

    fun write_through_primitive(x: &mut u64): u64 {
        match (x) {
            r if ({ *r = 2; false }) => 0,
            2 => 20,
            _ => 99,
        }
    }

    fun write_through_enum(w: &mut W): u64 {
        match (w) {
            W::W1(p) if ({ *p = 7; false }) => 0,
            W::W1(q) if (bump(q)) => 1,
            W::W1(s) if ({ let t = s; *t = 1; false }) => 2,
            _ => 99,
        }
    }

    fun move_payload(e: E): u64 {
        match (e) {
            E::V(c) if (consume(c)) => 1,
            _ => 0,
        }
    }

    // Changes to the matched value through discriminator variables.

    fun rebind_matched(w: &mut W, other: &mut W): u64 {
        match (w) {
            W::W1(_) if ({ w = other; false }) => 0,
            _ => 99,
        }
    }

    fun mutate_matched_value(x: u64): u64 {
        let y = x;
        match (y) {
            1 if ({ y = 2; false }) => 0,
            1 if ({ clamp(&mut y, 0); false }) => 1,
            _ => 99,
        }
    }

    fun mutate_through_matched_ref(w: &mut W): u64 {
        match (w) {
            W::W1(_) if (weird(w)) => 0,
            W::W1(_) if ({ *w = W::W2(1); false }) => 1,
            W::W1(_) if ({ w.0 = 3; false }) => 2,
            W::W1(_) if ({ let d = w; false }) => 3,
            _ => 99,
        }
    }

    fun nested_match_on_matched_ref(w: &mut W): u64 {
        match (w) {
            W::W1(_) if (match (w) { W::W1(p) => { *p = 1; true }, _ => false }) => 0,
            _ => 99,
        }
    }

    fun mutate_matched_tuple_elements(w: &mut W, k: u64): u64 {
        match ((w, k)) {
            (W::W1(_), 1) if (weird(w)) => 0,
            (W::W1(_), _) if ({ k = 2; false }) => 1,
            _ => 99,
        }
    }

    // Mutable reborrows of discriminator references and pattern bindings.

    fun reborrow_matched_primitive(x: &mut u64): u64 {
        match (x) {
            1 if (bump(&mut *x)) => 0,
            2 => 20,
            _ => 99,
        }
    }

    fun reborrow_binding(x: &mut u64): u64 {
        match (x) {
            r if (bump(&mut *r)) => 0,
            2 => 20,
            _ => 99,
        }
    }

    fun reborrow_matched_enum(w: &mut W): u64 {
        match (w) {
            W::W1(_) if (weird(&mut *w)) => 0,
            W::W1(p) if (bump(&mut *p)) => 1,
            W::W2(_) => 20,
            _ => 99,
        }
    }

    // Field writes and mutable field borrows of by-value variables.

    fun field_write_matched_value(s: S, k: u64): u64 {
        match ((s, k)) {
            (S { f: _ }, 1) if ({ s.f = 9; false }) => 0,
            (S { f }, _) => f,
        }
    }

    fun field_write_binding(s: S): u64 {
        match (s) {
            t if ({ t.f = 5; true }) => t.f,
            _ => 0,
        }
    }

    fun field_borrow_binding(s: S): u64 {
        match (s) {
            t if ({ set_f(&mut t.f); true }) => t.f,
            _ => 0,
        }
    }

    fun field_write_payload(e: E): u64 {
        match (e) {
            E::V(c) if ({ c.v = 5; true }) => c.v,
            _ => 0,
        }
    }

    // Closure captures that would move non-copyable pattern bindings.

    fun capture_payload_in_closure(e: E): u64 {
        match (e) {
            E::V(c) if ({ let f = || c.v > 3; f() }) => 1,
            _ => 0,
        }
    }

    fun capture_payload_in_typed_closure(e: E): u64 {
        match (e) {
            E::V(c) if ({ let f: ||bool has copy + drop = || c.v > 3; f() }) => 1,
            _ => 0,
        }
    }

    fun consume_e(e: E): bool { match (e) { E::V(c) => c.v > 3, E::N => false } }

    fun capture_matched_parameter_in_closure(e: E): u64 {
        match (e) {
            E::V(_) if ({ let f = || consume_e(e); f() }) => 1,
            _ => 0,
        }
    }

    // A guard passes a lambda to an inline function. Checks that the lambda cannot
    // assign to a pattern binding or borrow it mutably.

    struct Act(||) has copy, drop;
    enum P has copy, drop { V(S), N }

    inline fun apply(action: ||) { action() }
    inline fun apply2(action: ||) { apply(|| action()) }
    inline fun apply_arg(arg: u64, action: |u64|) { action(arg) }
    inline fun twice(first: ||, second: ||) { first(); second() }
    inline fun apply_wrapped(action: Act) { action() }
    inline fun holds(pred: || bool): bool { pred() }

    fun lambda_assign_primitive(requested: u64, limit: u64): u64 {
        match (requested) {
            amount if ({ apply(|| if (amount > limit) amount = limit); amount <= limit }) => amount,
            _ => 0,
        }
    }

    fun lambda_borrow_primitive(requested: u64, limit: u64): u64 {
        match (requested) {
            amount if ({ apply(|| { let ptr = &mut amount; if (*ptr > limit) *ptr = limit }); amount <= limit }) => amount,
            _ => 0,
        }
    }

    fun lambda_through_nested_inline(requested: u64, limit: u64): u64 {
        match (requested) {
            amount if ({ apply2(|| amount = limit); amount <= limit }) => amount,
            _ => 0,
        }
    }

    fun lambda_nested_in_lambda(requested: u64, limit: u64): u64 {
        match (requested) {
            amount if ({ apply(|| apply(|| amount = limit)); amount <= limit }) => amount,
            _ => 0,
        }
    }

    fun lambda_cross_module(requested: u64, limit: u64): u64 {
        match (requested) {
            amount if ({ 0xc0ffee::lib::apply(|| amount = limit); amount <= limit }) => amount,
            _ => 0,
        }
    }

    fun lambda_receiver_call(requested: u64, limit: u64): u64 {
        let token = 0xc0ffee::lib::token();
        match (requested) {
            amount if ({ token.run(|| amount = limit); amount <= limit }) => amount,
            _ => 0,
        }
    }

    fun lambda_for_each_ref(requested: u64, limit: u64): u64 {
        let items = vector[limit];
        match (requested) {
            amount if ({ std::vector::for_each_ref(&items, |item| if (amount > *item) amount = *item); amount <= limit }) => amount,
            _ => 0,
        }
    }

    fun lambda_second_argument(requested: u64, limit: u64): u64 {
        match (requested) {
            amount if ({ twice(|| (), || amount = limit); amount <= limit }) => amount,
            _ => 0,
        }
    }

    fun lambda_with_parameter(requested: u64, limit: u64): u64 {
        match (requested) {
            amount if ({ apply_arg(limit, |bound| if (amount > bound) amount = bound); amount <= limit }) => amount,
            _ => 0,
        }
    }

    fun lambda_wrapper_parameter(requested: u64, limit: u64): u64 {
        match (requested) {
            amount if ({ apply_wrapped(|| amount = limit); amount <= limit }) => amount,
            _ => 0,
        }
    }

    fun lambda_move_capture(requested: u64, limit: u64): u64 {
        match (requested) {
            amount if ({ apply(move || amount = limit); amount <= limit }) => amount,
            _ => 0,
        }
    }

    fun lambda_assign_tuple(first: u64, second: u64): u64 {
        match ((first, second)) {
            (lhs, rhs) if ({ apply(|| lhs = rhs); lhs > 1 }) => lhs,
            _ => 0,
        }
    }

    fun lambda_push_byte_string(bytes: vector<u8>): u64 {
        match (bytes) {
            val if ({ apply(|| std::vector::push_back(&mut val, 1)); std::vector::length(&val) > 1 }) => std::vector::length(&val),
            _ => 0,
        }
    }

    fun lambda_assign_mixed_tuple(wref: &W, num: u64, limit: u64): u64 {
        match ((wref, num)) {
            (W::W1(_), val) if ({ apply(|| val = limit); val <= limit }) => val,
            _ => 0,
        }
    }

    fun lambda_repoint_primitive_ref(num: &u64, other: &u64): u64 {
        match (num) {
            ptr if ({ apply(|| ptr = other); *ptr == 2 }) => *ptr,
            _ => 30,
        }
    }

    // Checks that a guard lambda cannot change the local or parameter being matched.

    fun lambda_assign_matched_local(num: u64): u64 {
        let val = num;
        match (val) {
            1 if ({ apply(|| val = 2); false }) => 10,
            2 => 20,
            _ => 30,
        }
    }

    fun lambda_assign_matched_param(num: u64): u64 {
        match (num) {
            1 if ({ apply(|| num = 2); false }) => 10,
            2 => 20,
            _ => 30,
        }
    }

    fun lambda_repoint_matched_param(wref: &W, other: &W): u64 {
        match (wref) {
            W::W1(_) if ({ apply(|| wref = other); false }) => 0,
            W::W1(_) => 1,
            W::W2(val) => *val,
        }
    }

    fun lambda_repoint_matched_local(other: &W): u64 {
        let orig = W::W1(1);
        let wref = &orig;
        match (wref) {
            W::W1(_) if ({ apply(|| wref = other); false }) => 0,
            W::W1(_) => 1,
            W::W2(val) => *val,
        }
    }

    fun lambda_replace_matched_enum(num: u64): u64 {
        let val = W::W1(num);
        match (val) {
            W::W1(payload) if ({ apply(|| val = W::W2(0)); true }) => payload,
            _ => 0,
        }
    }

    fun lambda_replace_matched_enum_later_arm(num: u64): u64 {
        let val = W::W1(num);
        match (val) {
            W::W1(_) if ({ apply(|| val = W::W2(0)); false }) => 1,
            W::W1(_) => 2,
            W::W2(_) => 3,
        }
    }

    fun lambda_field_write_matched_local(num: u64): u64 {
        let val = S { f: num };
        match (val) {
            S { f: 1 } if ({ apply(|| val.f = 2); false }) => 1,
            S { f: 2 } => 2,
            _ => 3,
        }
    }

    // Checks that guard lambdas cannot mutate fields bound by value or move a non-copyable payload.

    fun lambda_assign_by_value_enum(num: u64, limit: u64): u64 {
        match (W::W1(num)) {
            W::W1(amount) if ({ apply(|| amount = limit); amount <= limit }) => amount,
            _ => 0,
        }
    }

    fun lambda_assign_by_value_struct(num: u64): u64 {
        match (S { f: num }) {
            S { f: field } if ({ apply(|| field = 0); field == 0 }) => field,
            _ => 1,
        }
    }

    fun lambda_borrow_by_value_enum(num: u64, limit: u64): u64 {
        match (W::W1(num)) {
            W::W1(amount) if ({ apply(|| { let ptr = &mut amount; if (*ptr > limit) *ptr = limit }); amount <= limit }) => amount,
            _ => 0,
        }
    }

    fun lambda_field_write_payload(num: u64): u64 {
        match (P::V(S { f: num })) {
            P::V(val) if ({ apply(|| val.f = 5); val.f == 5 }) => val.f,
            _ => 0,
        }
    }

    fun lambda_move_payload(val: E): u64 {
        match (val) {
            E::V(coin) if (holds(|| consume(coin))) => 1,
            _ => 0,
        }
    }

    // Checks that guard lambdas cannot reassign bound references or write through bound or matched references.

    fun lambda_repoint_enum_binding(wref: &W): u64 {
        match (wref) {
            W::W1(val) if ({ apply(|| val = &7); true }) => *val,
            _ => 0,
        }
    }

    fun lambda_repoint_struct_binding(sref: &S): u64 {
        match (sref) {
            S { f: field } if ({ apply(|| field = &0); *field == 0 }) => *field,
            _ => 1,
        }
    }

    fun lambda_write_through_binding(wref: &mut W): u64 {
        match (wref) {
            W::W1(ptr) if (holds(|| { *ptr = 7; false })) => 0,
            _ => 99,
        }
    }

    fun lambda_write_through_matched_ref(wref: &mut W): u64 {
        match (wref) {
            W::W1(_) if (holds(|| { *wref = W::W2(1); false })) => 0,
            _ => 99,
        }
    }

    // A guard uses a local closure or calls an inline function with a lambda.
    // Checks that writes to a pattern binding or its fields are rejected even in a nested lambda.

    fun closure_field_write(num: u64): u64 {
        match (S { f: num }) {
            val if ({ let check = || { val.f = 5; val.f == 5 }; check() }) => val.f,
            _ => 0,
        }
    }

    fun closure_with_inline_lambda(requested: u64): u64 {
        match (requested) {
            amount if ({ let check = || { apply(|| amount = 0); amount == 0 }; check() }) => amount,
            _ => 1,
        }
    }

    inline fun lambda_in_inline_guard(num: u64): u64 {
        match (num) {
            val if ({ apply(|| val = 0); val == 0 }) => val,
            _ => 1,
        }
    }

    // These guards pass a closure to a non-inline function or call it locally.
    // Checks that capturing a non-copyable payload or a bound mutable reference fails.
    // Writing through that reference in the closure should produce no second error.

    fun peek_coin(coin: &Coin): bool { coin.v > 3 }
    fun run_fv(pred: || bool has drop): bool { pred() }

    fun lambda_to_non_inline_payload(val: E): u64 {
        match (val) {
            E::V(coin) if (run_fv(|| peek_coin(&coin))) => 1,
            _ => 0,
        }
    }

    fun lambda_to_cross_module_non_inline(val: E): u64 {
        match (val) {
            E::V(coin) if (0xc0ffee::lib::run_fv(|| peek_coin(&coin))) => 1,
            _ => 0,
        }
    }

    fun lambda_to_non_inline_mut_binding(wref: &mut W): u64 {
        match (wref) {
            W::W1(ptr) if (run_fv(|| *ptr > 10)) => 0,
            _ => 99,
        }
    }

    fun closure_captures_and_writes(wref: &mut W): u64 {
        match (wref) {
            W::W1(ptr) if ({ let check = || { *ptr = 7; false }; check() }) => 0,
            _ => 99,
        }
    }

    // A closure captures `ptr` and assigns to `val`.
    // Checks that both the invalid capture and the assignment are reported.
    fun closure_in_lambda_two_bindings(wref: &mut W, num: u64): u64 {
        match ((wref, num)) {
            (W::W1(ptr), val) if (holds(|| { let check = || { *ptr = 7; val = 0; false }; check() })) => val,
            _ => 99,
        }
    }
}

module 0xc0ffee::lib {
    struct Token has copy, drop {}

    public fun token(): Token { Token {} }
    public inline fun apply(action: ||) { action() }
    public inline fun run(self: &Token, action: ||) { action() }
    public fun run_fv(pred: || bool has drop): bool { pred() }
}
