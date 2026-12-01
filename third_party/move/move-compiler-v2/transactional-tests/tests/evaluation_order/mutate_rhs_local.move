//# publish
module 0xc0ffee::m {
    use std::vector;

    fun inc(x: &mut u64): u64 { *x = *x + 1; 0 }

    fun local_rhs(): u64 {
        let x = 5;
        let v = vector[0];
        *vector::borrow_mut(&mut v, inc(&mut x)) = x;
        *vector::borrow(&v, 0)
    }

    fun arith_rhs(): u64 {
        let x = 5;
        let v = vector[0];
        *vector::borrow_mut(&mut v, inc(&mut x)) = x + 0;
        *vector::borrow(&v, 0)
    }
}

//# run 0xc0ffee::m::local_rhs

//# run 0xc0ffee::m::arith_rhs
