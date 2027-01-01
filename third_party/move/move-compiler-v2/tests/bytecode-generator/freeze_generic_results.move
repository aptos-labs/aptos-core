// The result of a generic call is frozen at the type arguments of the call: the temporary
// for a `&mut T` result of `split<u64>` has type `&mut u64`.
module 0x42::freeze_generic_results {
    struct Pair<T> has copy, drop { left: T, right: T }

    fun split<T>(pair: &mut Pair<T>): (&mut T, &mut T) {
        (&mut pair.left, &mut pair.right)
    }

    fun shared(pair: &mut Pair<u64>): (&u64, &u64) {
        split(pair)
    }

    fun sum(): u64 {
        let pair = Pair { left: 4, right: 5 };
        let (left, right) = shared(&mut pair);
        *left + *right
    }
}
