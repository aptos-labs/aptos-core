// Copyright (c) Aptos Foundation
// Licensed pursuant to the Innovation-Enabling Source Code License, available at https://github.com/aptos-labs/aptos-core/blob/main/LICENSE

// Copyright © Aptos Foundation
// SPDX-License-Identifier: Apache-2.0

//# init --addresses templates=0x42

//# publish

/// Code generic over a trait on the MoveVM, compiled by specializing it. A
/// function with a trait bound is no Move function of its own: each
/// instantiation the module uses is a private function of it, named by the
/// template and the parts of its type arguments, with every method call a
/// direct call. `total` is used at two instantiations and `twice` calls it at
/// its own, so three functions stand for it; the method of the generic
/// implementation `Wrapper<T>` and the trait's default method are templates
/// too, and each is one function at the type it is used at.
pub mod templates {
    pub trait Shape {
        fn area(&self) -> u64;

        fn doubled(&self) -> u64 {
            self.area() + self.area()
        }
    }

    pub struct Circle {
        radius: u64,
    }

    pub struct Square {
        side: u64,
    }

    pub struct Wrapper<T> {
        inner: T,
    }

    impl Shape for Circle {
        fn area(&self) -> u64 {
            self.radius
        }
    }

    impl Shape for Square {
        fn area(&self) -> u64 {
            self.side
        }
    }

    impl<T: Shape> Shape for Wrapper<T> {
        fn area(&self) -> u64 {
            self.inner.area() + 1
        }
    }

    pub fn total<A: Shape, B: Shape>(a: &A, b: &B) -> u64 {
        a.area() + b.area()
    }

    pub fn twice<A: Shape>(a: &A) -> u64 {
        total(a, a)
    }

    /// `total` at `(Circle, Square)` is `radius + side`, and `twice` at
    /// `Square` is `2 * side` through `total` at `(Square, Square)`.
    pub fn measured(radius: u64, side: u64) -> u64 {
        let circle = Circle { radius };
        let square = Square { side };
        total(&circle, &square) + twice(&square)
    }

    /// The generic implementation's method at `Circle`, which adds one, and
    /// the trait's default method at `Square`, which doubles.
    pub fn wrapped(radius: u64, side: u64) -> u64 {
        let wrapped = Wrapper {
            inner: Circle { radius },
        };
        let square = Square { side };
        wrapped.area() + square.doubled()
    }
}

//# run 0x42::templates::measured --args 3u64 4u64

//# run 0x42::templates::wrapped --args 5u64 6u64
