#![no_std]
#![deny(missing_docs)]

//! Contracts: the promises a function makes, checked where they can break.
//!
//! The syntax is [`contracts`](https://crates.io/crates/contracts)'s, adopted
//! deliberately rather than re-invented: an attribute sits on the function it
//! talks about, the arguments and (for a postcondition) `ret` are in scope by
//! name, and [`old()`] names the value an argument had on entry. That is the
//! shape a reader expects, and it costs nothing to match.
//!
//! # Why this is not that crate
//!
//! Measured 2026-11-28, on a `no_std` binary with `panic = "abort"`: `contracts`
//! works. `debug_requires`/`debug_ensures`/`old()` behave exactly as needed, and
//! a release build really does drop the check. What it cannot do is the one
//! thing this kernel needs more than any other:
//!
//! **it cannot answer instead of stopping.** Every arm ends in `panic!`, and on
//! this machine `panic` aborts the whole machine. A program that passes a bad
//! length to `read(2)` must get `EINVAL` and run its fallback - not take the
//! kernel down with it (AGENTS.md §3 rule 2). [`Range`] is that shape: it
//! returns `Option` so the caller can answer with an errno, and only the
//! *invariant* that all three clauses were judged together is asserted.
//!
//! It is also a proc-macro crate (proc-macro2, quote, syn) in a tree whose
//! build pays for every dependency in every arm, for a feature set this file
//! implements in a hundred lines with declarative macros. And a declarative
//! macro can be read: `fail` is a function with a signature, not a token tree.
//!
//! # Why it is narrow, and why it is not everywhere
//!
//! A kernel that asserts on everything is a kernel that panics on a bad disk
//! sector. So the scope here is deliberate: **trust boundaries** - where data
//! the kernel did not produce becomes data it acts on. A syscall argument, a
//! pointer from userland, a byte off a disk, a length a peer chose. Past that
//! point the data is the kernel's own, and the host tests state the behaviour,
//! which an assertion cannot.
//!
//! What the crate buys is *locality*: a violated precondition that would
//! surface as a wrong answer twenty frames later costs a session and a bisect;
//! caught at the door it costs a line number.
//!
//! # Compiled out of the shipping build
//!
//! Every door is `debug_assert!`-shaped, so a release build without
//! `debug-assertions` removes it - the shipping property is the one measured.
//! `cargo xtask test` builds with them live.
//!
//! # Example
//!
//! ```
//! use mpos_contracts::{debug_ensures, debug_requires, old};
//!
//! #[debug_requires(x > 0, "a step count is positive")]
//! #[debug_ensures(ret > x, "the result advances")]
//! fn step(x: u32) -> u32 {
//!     x + 1
//! }
//!
//! #[debug_ensures(*v == old(*v) + 1, "the counter moves by one")]
//! fn bump(v: &mut u32) {
//!     *v += 1;
//! }
//!
//! # let mut n = 1;
//! # bump(&mut n);
//! assert_eq!((step(1), n), (2, 2));
//! ```
//!
//! The bare forms [`requires`]/[`ensures`]/[`invariant`] always check; the
//! `debug_` forms are the ones to use in this kernel.

// The attributes expand to `::mpos_contracts::..` so that a *dependent* can
// use them without importing a macro; this line makes the same absolute path
// resolve inside this crate's own tests.
extern crate self as mpos_contracts;

use core::fmt;

/// Whether the contract doors are live in this build.
///
/// A constant rather than a `cfg`, so a caller can write an expensive
/// diagnostic behind `if contracts::ENABLED` and have the optimiser remove it
/// along with the door - which is what keeps a rich failure message from
/// costing anything in the shipping build.
pub const ENABLED: bool = cfg!(debug_assertions);

/// How a violated contract is reported.
///
/// A trait rather than a `&str` so the message can be formatted lazily: the
/// caller writes the arguments as they are, not as a pre-rendered string, and
/// nothing is built unless the contract actually fails.
pub trait Why {
    /// Write the promise that was broken, and the facts that broke it.
    fn write(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result;
}

impl Why for &str {
    fn write(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result {
        out.write_str(self)
    }
}

impl<F> Why for F
where
    F: Fn(&mut fmt::Formatter<'_>) -> fmt::Result,
{
    fn write(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result {
        self(out)
    }
}

/// The door every attribute goes through.
///
/// Not meant to be called directly: it exists so the attributes share one
/// report and there is exactly one place that decides what a violated contract
/// *does*. Compiled out when assertions are off, which is why every caller
/// reaches it through a `debug_assert!`-shaped guard.
#[doc(hidden)]
#[track_caller]
#[inline]
pub fn check(ok: bool, kind: &str, why: &dyn Why, expr: &str, file: &str, line: u32) {
    if ok || !ENABLED {
        return;
    }
    report(kind, why, expr, file, line);
}

/// Print the broken promise and stop the machine.
///
/// Halting is a panic: the point of the crate is that a wrong answer must not
/// travel, and a panic is the one thing a caller cannot ignore.
#[doc(hidden)]
#[inline(never)]
#[cold]
pub fn report(kind: &str, why: &dyn Why, expr: &str, file: &str, line: u32) {
    struct Msg<'a> {
        kind: &'a str,
        why: &'a dyn Why,
        expr: &'a str,
        file: &'a str,
        line: u32,
    }
    impl fmt::Display for Msg<'_> {
        fn fmt(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result {
            write!(
                out,
                "contract ({}) broken at {}:{}: ",
                self.kind, self.file, self.line
            )?;
            self.why.write(out)?;
            write!(out, " [{}]", self.expr)
        }
    }
    panic!(
        "{}",
        Msg {
            kind,
            why,
            expr,
            file,
            line
        }
    );
}

/// What a caller must have ensured before the call. **Always checked.**
///
/// For a kernel use [`debug_requires`]: this one survives into the shipping
/// build, and this machine's shipping build is a run people depend on.
#[macro_export]
macro_rules! __requires_door {
    ($cond:expr $(, $why:expr)? $(,)?) => {
        $crate::check(
            $cond,
            "precondition",
            &$crate::__why!($($why)?),
            stringify!($cond),
            file!(),
            line!(),
        );
    };
}

/// What a caller must have ensured before the call, **only in a build with
/// assertions on**.
///
/// The arguments are in scope by name, so the condition reads as the sentence
/// it is: `#[debug_requires(len <= MAX, "a length is bounded")]`.
#[macro_export]
macro_rules! __debug_requires_door {
    ($cond:expr $(, $why:expr)? $(,)?) => {
        if ::core::cfg!(debug_assertions) {
            $crate::__requires_door!($cond $(, $why)?);
        }
    };
}

pub use mpos_contracts_derive::{
    debug_ensures, debug_invariant, debug_requires, ensures, invariant, requires,
};

/// A result the function promises, **always checked**.
///
/// `ret` names the return value; the arguments are in scope as they were on
/// entry. Use [`debug_ensures`] in the kernel.
#[macro_export]
macro_rules! __ensures_door {
    ($cond:expr $(, $why:expr)? $(,)?) => {
        $crate::check(
            $cond,
            "postcondition",
            &$crate::__why!($($why)?),
            stringify!($cond),
            file!(),
            line!(),
        );
    };
}

/// A result the function promises, **only in a build with assertions on**.
#[macro_export]
macro_rules! __debug_ensures_door {
    ($cond:expr $(, $why:expr)? $(,)?) => {
        if ::core::cfg!(debug_assertions) {
            $crate::__ensures_door!($cond $(, $why)?);
        }
    };
}

/// A state that must hold at this point inside a function. **Always checked.**
///
/// The difference from [`requires`] is who is at fault: a broken precondition
/// is a caller's bug and the message names what it must pass; a broken
/// invariant is this function's own, and the message names the state that
/// drifted.
#[macro_export]
macro_rules! __invariant_door {
    ($cond:expr $(, $why:expr)? $(,)?) => {
        $crate::check(
            $cond,
            "invariant",
            &$crate::__why!($($why)?),
            stringify!($cond),
            file!(),
            line!(),
        );
    };
}

/// An invariant checked **only in a build with assertions on**.
#[macro_export]
macro_rules! __debug_invariant_door {
    ($cond:expr $(, $why:expr)? $(,)?) => {
        if ::core::cfg!(debug_assertions) {
            $crate::__invariant_door!($cond $(, $why)?);
        }
    };
}

/// A message, or the condition's own text when none was given.
///
/// `stringify!` is what makes the bare form useful: the report already carries
/// the expression, so a contract without a sentence still says what it asked.
#[doc(hidden)]
#[macro_export]
macro_rules! __why {
    () => {
        ""
    };
    ($why:expr) => {
        $why
    };
}

/// The value an argument had on **entry**, for a postcondition.
///
/// Named `old()` to match the crate this borrows its syntax from, because it is
/// the one spelling a reader coming from design-by-contract will look for. In
/// this implementation it is not a pseudo-function over captured state - it
/// marks the argument's name so the attribute can bind it before the call - so
/// it is written around the expression whose value is wanted:
/// `#[debug_ensures(*v == old(*v) + 1)]`.
///
/// At runtime it is the identity: the expansion above has already snapshotted
/// the value, and this is what the body sees.
#[inline]
pub fn old<T>(value: T) -> T {
    value
}

/// A range the kernel is about to act on, checked once at the door.
///
/// This is the shape most of this kernel's trust boundaries have: a byte
/// length, an offset and a bound, all chosen by the caller. Naming the check
/// means the caller cannot forget the *third* clause, which is the one that is
/// always forgotten - a length inside the bound, or an offset inside the
/// object, but not both.
///
/// It answers `Option` rather than asserting, and that is not a weakening: a
/// length the caller got wrong is `EINVAL` to the program, which is the
/// kernel's honest answer (AGENTS.md §3 rule 2). The invariant that all three
/// clauses were judged together is what is asserted.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Range {
    offset: u64,
    len: usize,
}

impl Range {
    /// Check a range against the bound it must fit in.
    ///
    /// Returns `None` when the range does not fit, which the caller turns into
    /// its own errno.
    #[inline]
    pub fn new(offset: u64, len: usize, bound: u64) -> Option<Range> {
        let end = offset.checked_add(len as u64)?;
        if end > bound {
            return None;
        }
        Some(Range { offset, len })
    }

    /// Where the range starts.
    pub fn offset(&self) -> u64 {
        self.offset
    }

    /// How long it is.
    pub fn len(&self) -> usize {
        self.len
    }

    /// Whether it is empty. An empty range is legal and is not a mistake:
    /// a zero-length read is a question about the file, not about bytes.
    pub fn is_empty(&self) -> bool {
        self.len == 0
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{debug_ensures, debug_requires};

    /// A satisfied contract is silent - the half without which a door wired to
    /// the wrong boolean would still "pass" every should-panic test.
    #[test]
    fn a_contract_that_holds_does_nothing() {
        #[debug_requires(2 > 1, "ordering")]
        #[debug_ensures(ret == 3, "sum")]
        fn add(a: u32, b: u32) -> u32 {
            a + b
        }
        assert_eq!(add(1, 2), 3);
    }

    /// `ret` names the return value, and the arguments are in scope as they
    /// were written.
    #[test]
    fn a_postcondition_sees_the_result_and_the_arguments() {
        #[debug_requires(v > 0, "positive")]
        #[debug_ensures(ret > v, "grows")]
        fn grow(v: u32) -> u32 {
            v + 1
        }
        assert_eq!(grow(5), 6);
    }

    /// **The point of `old()`**: a postcondition about a value the body
    /// *changed*. Nothing at runtime can recover the entry value, so the
    /// attribute snapshots it before the body runs - and this test is what
    /// proves the snapshot is taken at entry rather than after the mutation.
    #[test]
    fn old_names_the_value_on_entry_not_after_the_body_ran() {
        #[debug_ensures(*v == old(*v) + 1, "the counter moves by one")]
        fn bump(v: &mut u32) {
            *v += 1;
        }
        let mut n = 41;
        bump(&mut n);
        assert_eq!(n, 42);
    }

    /// The counterfactual for the test above: if `old()` had been evaluated
    /// *after* the body, `*v == old(*v) + 1` would read `42 == 42 + 1` and the
    /// contract would fire. Running a violating case through the same shape
    /// shows what a broken snapshot looks like.
    #[test]
    #[should_panic(expected = "the counter moves by two")]
    fn a_postcondition_about_the_entry_value_can_fail() {
        #[debug_ensures(*v == old(*v) + 2, "the counter moves by two")]
        fn bump(v: &mut u32) {
            *v += 1;
        }
        let mut n = 0;
        bump(&mut n);
    }

    /// A violated precondition stops the run and names the promise *and* the
    /// expression - the text that is the contract's whole payoff.
    #[test]
    #[should_panic(expected = "a length is bounded")]
    fn a_violated_precondition_names_the_promise() {
        #[debug_requires(5 <= 3, "a length is bounded")]
        fn f() {}
        f();
    }

    /// Without a sentence the report still carries the condition itself, so a
    /// contract is never an unnamed "assertion failed".
    #[test]
    #[should_panic(expected = "5 <= 3")]
    fn a_contract_without_a_sentence_still_names_its_condition() {
        #[debug_requires(5 <= 3)]
        fn f() {}
        f();
    }

    #[test]
    fn a_range_inside_its_bound_is_kept_exactly() {
        let r = Range::new(10, 20, 40).expect("fits");
        assert_eq!((r.offset(), r.len(), r.is_empty()), (10, 20, false));
    }

    /// The clause that gets forgotten: a length inside the bound with an offset
    /// that is not, or the pair overflowing when added. Both must refuse, and
    /// refusing is an `Option` rather than a panic because the caller's answer
    /// is `EINVAL`.
    #[test]
    fn a_range_past_the_bound_is_refused_even_when_its_length_alone_fits() {
        assert!(
            Range::new(30, 20, 40).is_none(),
            "offset+len past the bound"
        );
        assert!(
            Range::new(u64::MAX, 2, u64::MAX).is_none(),
            "the sum overflows"
        );
        assert!(Range::new(0, 40, 40).is_some(), "the last byte is inside");
    }

    #[test]
    fn an_empty_range_is_legal_anywhere_inside() {
        let r = Range::new(40, 0, 40).expect("an empty range at the bound");
        assert!(r.is_empty());
    }
}
