//# publish
module 0xc0ffee::m {
    use std::vector;

    fun inc(x: &mut u64): u64 { *x = *x + 1; 0 }

    fun param_rhs(x: u64): u64 {
        let v = vector[0];
        *vector::borrow_mut(&mut v, inc(&mut x)) = x;
        *vector::borrow(&v, 0)
    }

    fun call_param_rhs(): u64 {
        param_rhs(5)
    }
}

//# run 0xc0ffee::m::call_param_rhs
