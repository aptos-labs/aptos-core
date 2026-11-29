// exclude_for: lean
// (Lean: the true claims `add_all` and `add_all_ref` are not established automatically.)
// A closure writes one field of a captured `&mut` struct, and the function
// claims that another field is unchanged. The loop of the inline function
// gives back only that the struct is the fold of the closure; that the fold
// keeps the field needs induction, which a lemma over a restatement of the
// fold supplies. The consuming loop reads its input through a generated
// name, so its lemma reaches the fold only because the names of free
// variables do not matter.
module 0x42::folds_of_frame_lemma {
    use std::vector;

    /// Consumes the vector, back to front.
    inline fun for_each<T>(v: vector<T>, f: |T|) {
        let remaining = vector::length(&v);
        while (remaining > 0) {
            f(vector::pop_back(&mut v));
            remaining = remaining - 1;
        } spec {
            invariant remaining <= len(old(v));
            invariant remaining == len(v);
            invariant forall j in 0..remaining: v[j] == old(v)[j];
            invariant folds_of<f>(
                |j| old(v)[len(old(v)) - 1 - j],
                len(old(v)) - remaining
            );
        };
        vector::destroy_empty(v)
    }

    inline fun for_each_ref<T>(v: &vector<T>, f: |&T|) {
        let i = 0;
        let n = vector::length(v);
        while (i < n) {
            f(vector::borrow(v, i));
            i = i + 1;
        } spec {
            invariant i <= n;
            invariant n == len(v);
            invariant folds_of<f>(v, i);
        };
    }

    spec fun spec_fold<T, Acc>(f: |Acc, &T| Acc, v: vector<T>, init: Acc, end: u64): Acc {
        if (end == 0) init
        else result_of<f>(spec_fold(f, v, init, end - 1), v[end - 1])
    }

    spec fun spec_fold_idx<Acc>(f: |Acc, u64| Acc, init: Acc, end: u64): Acc {
        if (end == 0) init
        else result_of<f>(spec_fold_idx(f, init, end - 1), end - 1)
    }

    struct Book has drop {
        sum: u64,
        total: u64,
    }

    // ===== consuming, with the lemma =====

    spec lemma fold_keeps_total(keys: vector<u64>, b: Book, n: u64) {
        ensures spec_fold_idx<Book>(
            |acc: Book, j| update_field(acc, sum, acc.sum + keys[len(keys) - 1 - j]), b, n).total
            == b.total;
    } proof {
        if (n > 0) {
            apply fold_keeps_total(keys, b, n - 1);
        }
    }

    fun add_all(self: &mut Book, keys: vector<u64>) {
        for_each(keys, |k| self.sum = self.sum + k);
    }
    spec add_all {
        pragma aborts_if_is_partial;
        ensures self.total == old(self).total;
    } proof {
        forall ks: vector<u64>, b: Book, n: u64
            {spec_fold_idx<Book>(
                |acc: Book, j| update_field(acc, sum, acc.sum + ks[len(ks) - 1 - j]), b, n)}
            apply fold_keeps_total(ks, b, n);
    }

    fun add_all_wrong(self: &mut Book, keys: vector<u64>) {
        for_each(keys, |k| self.sum = self.sum + k);
    }
    spec add_all_wrong {
        pragma aborts_if_is_partial;
        ensures self.sum == old(self).sum; // error: the closure writes `sum`
    } proof {
        forall ks: vector<u64>, b: Book, n: u64
            {spec_fold_idx<Book>(
                |acc: Book, j| update_field(acc, sum, acc.sum + ks[len(ks) - 1 - j]), b, n)}
            apply fold_keeps_total(ks, b, n);
    }

    // ===== by reference, with the lemma =====

    spec lemma fold_ref_keeps_total(keys: vector<u64>, b: Book, n: u64) {
        ensures spec_fold<u64, Book>(
            |acc: Book, k| update_field(acc, sum, acc.sum + k), keys, b, n).total == b.total;
    } proof {
        if (n > 0) {
            apply fold_ref_keeps_total(keys, b, n - 1);
        }
    }

    fun add_all_ref(self: &mut Book, keys: &vector<u64>) {
        for_each_ref(keys, |k| self.sum = self.sum + *k);
    }
    spec add_all_ref {
        pragma aborts_if_is_partial;
        ensures self.total == old(self).total;
    } proof {
        forall b: Book, n: u64
            {spec_fold<u64, Book>(|acc: Book, k| update_field(acc, sum, acc.sum + k), keys, b, n)}
            apply fold_ref_keeps_total(keys, b, n);
    }

    fun add_all_ref_wrong(self: &mut Book, keys: &vector<u64>) {
        for_each_ref(keys, |k| self.sum = self.sum + *k);
    }
    spec add_all_ref_wrong {
        pragma aborts_if_is_partial;
        ensures self.sum == old(self).sum; // error: the closure writes `sum`
    } proof {
        forall b: Book, n: u64
            {spec_fold<u64, Book>(|acc: Book, k| update_field(acc, sum, acc.sum + k), keys, b, n)}
            apply fold_ref_keeps_total(keys, b, n);
    }
}

// A restatement writes a length the way the invariant has it: here with the
// `vector` function, as `std::vector::for_each_reverse` does.
module 0x42::folds_of_frame_lemma_length {
    use std::vector;

    spec fun spec_fold_idx<Acc>(f: |Acc, u64| Acc, init: Acc, end: u64): Acc {
        if (end == 0) init
        else result_of<f>(spec_fold_idx(f, init, end - 1), end - 1)
    }

    inline fun for_each(v: vector<u64>, f: |u64|) {
        let remaining = vector::length(&v);
        while (remaining > 0) {
            f(vector::pop_back(&mut v));
            remaining = remaining - 1;
        } spec {
            invariant remaining <= len(old(v));
            invariant remaining == len(v);
            invariant forall j in 0..remaining: v[j] == old(v)[j];
            invariant folds_of<f>(
                |j| old(v)[vector::length(old(v)) - 1 - j],
                len(old(v)) - remaining
            );
        };
        vector::destroy_empty(v)
    }

    fun sum_restated_length(v: vector<u64>): u64 {
        let s = 0;
        for_each(v, |x| s = s + x);
        s
    }
    spec sum_restated_length {
        pragma aborts_if_is_partial;
        ensures result == spec_fold_idx<u64>(|acc, j| acc + v[vector::length(v) - 1 - j], 0, len(v));
    }
}
