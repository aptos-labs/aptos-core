module 0xbeef::move_range_memory {
    use std::vector;

    public entry fun retain_empty_vectors(size: u64, rounds: u64) {
        let current = vector::empty<u256>();
        let retired = vector::empty<vector<u256>>();
        let i = 0;
        while (i < size) {
            vector::push_back(&mut current, 0u256);
            i = i + 1;
        };

        let j = 0;
        while (j < rounds) {
            let next = vector::empty<u256>();
            vector::move_range(&mut current, 0, size, &mut next, 0);
            assert!(vector::length(&current) == 0, 1);
            assert!(vector::length(&next) == size, 2);
            vector::push_back(&mut retired, current);
            current = next;
            j = j + 1;
        };
        assert!(vector::length(&retired) == rounds, 3);
    }
}
