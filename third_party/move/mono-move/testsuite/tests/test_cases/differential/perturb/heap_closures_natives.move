// A vector holds both captureless closures and closures that capture heap
// values. After copying the vector and collecting, calls through both copies
// must still return the expected values. Native calls also allocate strings,
// type names, and nested vectors, decode structs and enums, and format them.
// These results must be independent of the heap poison seed and remain the
// same when frame poisoning or forced GC is also enabled.

// RUN: publish
module 0x1::type_info {
    use std::string::String;
    public native fun type_name<T>(): String;
}
module 0x1::from_bcs {
    public native fun from_bytes<T>(bytes: vector<u8>): T;
}
module 0x1::test_natives {
    native public fun split_bytes(bytes: vector<u8>, chunk: u64): vector<vector<u8>>;
}
module 0x1::string_utils {
    use std::string::String;
    public native fun native_format<T>(
        value: &T,
        type_tag: bool,
        canonicalize: bool,
        single_line: bool,
        include_int_types: bool,
    ): String;
}
module 0x1::heap_closures_natives {
    use std::bcs;
    use std::hash;
    use std::string::{Self, String};
    use std::vector;

    // Padding after `small` (before `wide`) and after `flag`.
    struct Padded has copy, drop, store {
        small: u8,
        wide: u128,
        flag: bool,
    }

    enum Choice has copy, drop, store {
        Nothing,
        Number { value: u32 },
        Record { padded: Padded, label: vector<u8> },
    }

    fun padded(seed: u64): Padded {
        Padded { small: ((seed % 256) as u8), wide: (seed as u128) << 90, flag: seed % 2 == 0 }
    }

    fun choice(seed: u64): Choice {
        let kind = seed % 3;
        if (kind == 0) {
            Choice::Nothing
        } else if (kind == 1) {
            Choice::Number { value: ((seed * 31) % 1000000 as u32) }
        } else {
            Choice::Record { padded: padded(seed), label: b"label" }
        }
    }

    fun triple(value: u64): u64 {
        value * 3
    }

    fun offset(value: u64): u64 {
        value + 11
    }

    fun choice_weight(choice: &Choice): u64 {
        match (choice) {
            Choice::Nothing => 1,
            Choice::Number { value } => (*value as u64),
            Choice::Record { padded, label } => (padded.small as u64) + vector::length(label),
        }
    }

    public fun closures(count: u64): u64 {
        let funcs = vector::empty<|u64| u64 has copy + drop>();
        let index = 0;
        while (index < count) {
            let kind = index % 5;
            if (kind == 0) {
                vector::push_back(&mut funcs, triple);
            } else if (kind == 1) {
                vector::push_back(&mut funcs, offset);
            } else if (kind == 2) {
                let points = vector[index, index + 1, index + 2];
                vector::push_back(&mut funcs, |input| input + vector::length(&points)
                    + *vector::borrow(&points, 1));
            } else if (kind == 3) {
                let name = string::utf8(b"closure-");
                string::append_utf8(&mut name, b"name");
                vector::push_back(&mut funcs, |input| input + string::length(&name));
            } else {
                let captured = choice(index);
                vector::push_back(&mut funcs, |input| input + choice_weight(&captured));
            };
            index = index + 1;
        };
        0x0::test_utils::force_gc();
        let copies = funcs;
        0x0::test_utils::force_gc();
        let acc = 0;
        let position = 0;
        while (position < vector::length(&funcs)) {
            let original = *vector::borrow(&funcs, position);
            let copied = *vector::borrow(&copies, position);
            acc = acc + original(position) + copied(acc % 17);
            position = position + 1;
        };
        acc
    }

    public fun decode(count: u64): vector<u8> {
        let out = vector::empty<u8>();
        let index = 0;
        while (index < count) {
            let original = choice(index);
            let decoded = 0x1::from_bcs::from_bytes<Choice>(bcs::to_bytes(&original));
            assert!(decoded == original, 1);
            let list = vector[padded(index), padded(index + 1)];
            let decoded_list = 0x1::from_bcs::from_bytes<vector<Padded>>(bcs::to_bytes(&list));
            assert!(decoded_list == list, 2);
            let choices = vector[choice(index), choice(index + 1), choice(index + 2)];
            let decoded_choices =
                0x1::from_bcs::from_bytes<vector<Choice>>(bcs::to_bytes(&choices));
            assert!(decoded_choices == choices, 3);
            vector::append(&mut out, bcs::to_bytes(&decoded_choices));
            index = index + 1;
        };
        out
    }

    public fun strings_and_bytes(): String {
        let text = string::utf8(b"heap-poisoning-of-new-objects");
        let part = string::sub_string(&text, 5, 14);
        let name = 0x1::type_info::type_name<vector<Choice>>();
        string::append(&mut part, name);
        let chunks = 0x1::test_natives::split_bytes(*string::bytes(&text), 4);
        let joined = vector::empty<u8>();
        let index = 0;
        while (index < vector::length(&chunks)) {
            vector::append(&mut joined, *vector::borrow(&chunks, index));
            index = index + 1;
        };
        assert!(&joined == string::bytes(&text), 1);
        let digest = hash::sha3_256(bcs::to_bytes(&chunks));
        string::append_utf8(&mut part, vector[*vector::borrow(&digest, 0) % 26 + 97]);
        part
    }

    // Formats one `Choice` of each variant.
    public fun formatted_enums(): String {
        let out = string::utf8(b"");
        let index = 0;
        while (index < 3) {
            string::append(
                &mut out,
                0x1::string_utils::native_format(&choice(index + 1), false, false, true, true)
            );
            index = index + 1;
        };
        out
    }

    public fun formatted_structs(): String {
        let list = vector[padded(1), padded(2)];
        0x1::string_utils::native_format(&list, true, false, true, false)
    }
}

// RUN: execute 0x1::heap_closures_natives::closures --args 25
// CHECK: results: 2465
// RUN: execute 0x1::heap_closures_natives::closures --args 25 --perturb heap
// CHECK: results: 2465
// RUN: execute 0x1::heap_closures_natives::closures --args 25 --perturb heap=31
// CHECK: results: 2465
// RUN: execute 0x1::heap_closures_natives::closures --args 25 --perturb poison,heap
// CHECK: results: 2465
// RUN: execute 0x1::heap_closures_natives::closures --args 25 --perturb gc,heap
// CHECK: results: 2465

// RUN: execute 0x1::heap_closures_natives::decode --args 6
// CHECK: results: 0x0300011f00000002020000000000000000000000080000000001056c6162656c03011f00000002020000000000000000000000080000000001056c6162656c000302020000000000000000000000080000000001056c6162656c00017c0000000300017c00000002050000000000000000000000140000000000056c6162656c03017c00000002050000000000000000000000140000000000056c6162656c000302050000000000000000000000140000000000056c6162656c0001d9000000
// RUN: execute 0x1::heap_closures_natives::decode --args 6 --perturb heap
// CHECK: results: 0x0300011f00000002020000000000000000000000080000000001056c6162656c03011f00000002020000000000000000000000080000000001056c6162656c000302020000000000000000000000080000000001056c6162656c00017c0000000300017c00000002050000000000000000000000140000000000056c6162656c03017c00000002050000000000000000000000140000000000056c6162656c000302050000000000000000000000140000000000056c6162656c0001d9000000
// RUN: execute 0x1::heap_closures_natives::decode --args 6 --perturb heap=31
// CHECK: results: 0x0300011f00000002020000000000000000000000080000000001056c6162656c03011f00000002020000000000000000000000080000000001056c6162656c000302020000000000000000000000080000000001056c6162656c00017c0000000300017c00000002050000000000000000000000140000000000056c6162656c03017c00000002050000000000000000000000140000000000056c6162656c000302050000000000000000000000140000000000056c6162656c0001d9000000
// RUN: execute 0x1::heap_closures_natives::decode --args 6 --perturb poison,heap
// CHECK: results: 0x0300011f00000002020000000000000000000000080000000001056c6162656c03011f00000002020000000000000000000000080000000001056c6162656c000302020000000000000000000000080000000001056c6162656c00017c0000000300017c00000002050000000000000000000000140000000000056c6162656c03017c00000002050000000000000000000000140000000000056c6162656c000302050000000000000000000000140000000000056c6162656c0001d9000000
// RUN: execute 0x1::heap_closures_natives::decode --args 6 --perturb gc,heap
// CHECK: results: 0x0300011f00000002020000000000000000000000080000000001056c6162656c03011f00000002020000000000000000000000080000000001056c6162656c000302020000000000000000000000080000000001056c6162656c00017c0000000300017c00000002050000000000000000000000140000000000056c6162656c03017c00000002050000000000000000000000140000000000056c6162656c000302050000000000000000000000140000000000056c6162656c0001d9000000

// RUN: execute 0x1::heap_closures_natives::strings_and_bytes
// CHECK: results: "poisoningvector<0x1::heap_closures_natives::Choice>r"
// RUN: execute 0x1::heap_closures_natives::strings_and_bytes --perturb heap
// CHECK: results: "poisoningvector<0x1::heap_closures_natives::Choice>r"
// RUN: execute 0x1::heap_closures_natives::strings_and_bytes --perturb heap=31
// CHECK: results: "poisoningvector<0x1::heap_closures_natives::Choice>r"
// RUN: execute 0x1::heap_closures_natives::strings_and_bytes --perturb poison,heap
// CHECK: results: "poisoningvector<0x1::heap_closures_natives::Choice>r"
// RUN: execute 0x1::heap_closures_natives::strings_and_bytes --perturb gc,heap
// CHECK: results: "poisoningvector<0x1::heap_closures_natives::Choice>r"

// V1 prints the numeric variant tag. MonoMove also prints the type, variant, and field names.
// RUN: execute 0x1::heap_closures_natives::formatted_enums
// CHECK-V1: results: "#1{ 31u32 }#2{ { 2u8, 2475880078570760549798248448u128, true }, 0x6c6162656c }#0{}"
// CHECK-V2: results: "Choice::Number { value: 31u32 }Choice::Record { padded: Padded { small: 2u8, wide: 2475880078570760549798248448u128, flag: true }, label: 0x6c6162656c }Choice::Nothing {}"
// RUN: execute 0x1::heap_closures_natives::formatted_enums --perturb heap
// CHECK-V1: results: "#1{ 31u32 }#2{ { 2u8, 2475880078570760549798248448u128, true }, 0x6c6162656c }#0{}"
// CHECK-V2: results: "Choice::Number { value: 31u32 }Choice::Record { padded: Padded { small: 2u8, wide: 2475880078570760549798248448u128, flag: true }, label: 0x6c6162656c }Choice::Nothing {}"
// RUN: execute 0x1::heap_closures_natives::formatted_enums --perturb heap=31
// CHECK-V1: results: "#1{ 31u32 }#2{ { 2u8, 2475880078570760549798248448u128, true }, 0x6c6162656c }#0{}"
// CHECK-V2: results: "Choice::Number { value: 31u32 }Choice::Record { padded: Padded { small: 2u8, wide: 2475880078570760549798248448u128, flag: true }, label: 0x6c6162656c }Choice::Nothing {}"
// RUN: execute 0x1::heap_closures_natives::formatted_enums --perturb poison,heap
// CHECK-V1: results: "#1{ 31u32 }#2{ { 2u8, 2475880078570760549798248448u128, true }, 0x6c6162656c }#0{}"
// CHECK-V2: results: "Choice::Number { value: 31u32 }Choice::Record { padded: Padded { small: 2u8, wide: 2475880078570760549798248448u128, flag: true }, label: 0x6c6162656c }Choice::Nothing {}"
// RUN: execute 0x1::heap_closures_natives::formatted_enums --perturb gc,heap
// CHECK-V1: results: "#1{ 31u32 }#2{ { 2u8, 2475880078570760549798248448u128, true }, 0x6c6162656c }#0{}"
// CHECK-V2: results: "Choice::Number { value: 31u32 }Choice::Record { padded: Padded { small: 2u8, wide: 2475880078570760549798248448u128, flag: true }, label: 0x6c6162656c }Choice::Nothing {}"

// RUN: execute 0x1::heap_closures_natives::formatted_structs
// CHECK: results: "[ 0x1::heap_closures_natives::Padded { small: 1, wide: 1237940039285380274899124224, flag: false }, 0x1::heap_closures_natives::Padded { small: 2, wide: 2475880078570760549798248448, flag: true } ]"
// RUN: execute 0x1::heap_closures_natives::formatted_structs --perturb heap
// CHECK: results: "[ 0x1::heap_closures_natives::Padded { small: 1, wide: 1237940039285380274899124224, flag: false }, 0x1::heap_closures_natives::Padded { small: 2, wide: 2475880078570760549798248448, flag: true } ]"
// RUN: execute 0x1::heap_closures_natives::formatted_structs --perturb heap=31
// CHECK: results: "[ 0x1::heap_closures_natives::Padded { small: 1, wide: 1237940039285380274899124224, flag: false }, 0x1::heap_closures_natives::Padded { small: 2, wide: 2475880078570760549798248448, flag: true } ]"
// RUN: execute 0x1::heap_closures_natives::formatted_structs --perturb poison,heap
// CHECK: results: "[ 0x1::heap_closures_natives::Padded { small: 1, wide: 1237940039285380274899124224, flag: false }, 0x1::heap_closures_natives::Padded { small: 2, wide: 2475880078570760549798248448, flag: true } ]"
// RUN: execute 0x1::heap_closures_natives::formatted_structs --perturb gc,heap
// CHECK: results: "[ 0x1::heap_closures_natives::Padded { small: 1, wide: 1237940039285380274899124224, flag: false }, 0x1::heap_closures_natives::Padded { small: 2, wide: 2475880078570760549798248448, flag: true } ]"
