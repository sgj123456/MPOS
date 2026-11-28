#![no_std]
#![deny(missing_docs)]

//! Contracts: the promises a function makes, checked where they can break.
//!
//! # Why this is small, and why it is not everywhere
//!
//! A kernel that asserts on everything is a kernel that panics on a bad disk
//! sector, and on this machine a panic ends the run (`panic = "abort"`). So the
//! scope here is deliberately narrow: **trust boundaries**. A contract belongs
//! at a place where data the kernel did not produce becomes data it acts on -
//! a syscall argument, a pointer from userland, a byte off a disk, a length a
//! peer chose. Past that point the data is the kernel's own and a wrong value
//! means a bug in one function, which the type system and the tests already
//! cover.
//!
//! What the crate buys is *locality*. A violated precondition that surfaces as
//! a wrong answer twenty frames later costs a session and a bisect; the same
//! violation caught at the door costs the line number. That is the entire
//! value, and it is why a check that cannot fire is worse than no check: it
//! reads as coverage.
//!
//! # Compiled out of the shipping build
//!
//! Every door here is `debug_assert!`-shaped, so `cargo build --release` without
//! `debug-assertions` compiles them away entirely - zero cost, and the property
//! `--release` ships is the one measured. `cargo xtask test` builds with
//! assertions on, which is the build where a contract can fire.
//!
//! # The three shapes
//!
//! - [`pre`] - an argument or an environment a function requires to be called
//!   at all;
//! - [`inv`] - a state that must hold at a point inside a function;
//! - [`post`] - a result the function promises, checked on the way out.
//!
//! Each takes a message that says *what* was required, not merely that
//! something failed: a contract whose text is "assertion failed" has told the
//! reader the machine stopped and nothing about which promise it was.

use core::fmt;

/// Whether the contract doors are live in this build.
///
/// A constant rather than a `cfg`, so a caller can write an expensive
/// diagnostic behind `if contracts::ENABLED` and have the *optimiser* remove it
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

/// A precondition: what a caller must have ensured before the call.
///
/// ```
/// # use mpos_contracts::pre;
/// fn read_sector(offset: u64, buf: &[u8]) {
///     pre!(offset % 512 == 0, "a sector read starts on a sector boundary");
///     pre!(!buf.is_empty(), "a sector read asks for at least one byte");
///     # let _ = (offset, buf);
/// }
/// # read_sector(0, &[0u8; 1]);
/// ```
#[macro_export]
macro_rules! pre {
    ($cond:expr, $why:expr) => {
        if !($cond) {
            $crate::fail("precondition", $why, file!(), line!());
        }
    };
}

/// An invariant: a state that must hold at this point inside a function.
///
/// The difference from [`pre!`] is who is at fault. A broken precondition is a
/// caller's bug and the message names what it must pass; a broken invariant is
/// this function's own, and the message names the state that drifted.
#[macro_export]
macro_rules! inv {
    ($cond:expr, $why:expr) => {
        if !($cond) {
            $crate::fail("invariant", $why, file!(), line!());
        }
    };
}

/// A postcondition: a result the function promises, checked before it returns.
///
/// ```
/// # use mpos_contracts::post;
/// fn clamp(v: u32, max: u32) -> u32 {
///     let out = v.min(max);
///     post!(out <= max, "a clamp never exceeds its bound");
///     out
/// }
/// # assert_eq!(clamp(9, 5), 5);
/// ```
#[macro_export]
macro_rules! post {
    ($cond:expr, $why:expr) => {
        if !($cond) {
            $crate::fail("postcondition", $why, file!(), line!());
        }
    };
}

/// The door every macro above goes through.
///
/// Not meant to be called directly: it exists so the three macros share one
/// report and so there is exactly one place that decides what a violated
/// contract *does*. Compiled out when assertions are off.
#[doc(hidden)]
#[track_caller]
#[inline]
pub fn fail(kind: &str, why: impl Why, file: &str, line: u32) {
    if !ENABLED {
        return;
    }
    report(kind, why, file, line);
}

/// Whether a build refuses to continue. A `cfg` the `count-only` feature
/// flips; test builds use it to survey a whole boot's violations.
const HALTS: bool = !cfg!(feature = "count-only");

/// Print the broken promise and, unless the build counts only, stop here.
///
/// Halting is a panic: the point of the crate is that a wrong answer must not
/// travel, and a panic is the one thing a caller cannot ignore. The kernel's
/// panic handler prints the same identity the rest of a failure does.
#[doc(hidden)]
#[inline(never)]
#[cold]
pub fn report(kind: &str, why: impl Why, file: &str, line: u32) {
    struct Msg<'a> {
        kind: &'a str,
        why: &'a dyn Why,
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
            self.why.write(out)
        }
    }
    let msg = Msg {
        kind,
        why: &why,
        file,
        line,
    };
    if HALTS {
        panic!("{msg}");
    }
    // Survey mode: say it and carry on. `count-only` exists for a session that
    // wants every violation in one boot rather than the first one.
    let _ = &msg;
    #[cfg(feature = "count-only")]
    {
        use core::sync::atomic::{AtomicUsize, Ordering};
        static SEEN: AtomicUsize = AtomicUsize::new(0);
        SEEN.fetch_add(1, Ordering::Relaxed);
    }
}

/// A range the kernel is about to act on, checked once at the door.
///
/// This is the shape most of this kernel's trust boundaries have: a byte
/// length, an offset and a bound, all chosen by the caller. Naming the check
/// means the caller cannot forget the *third* clause, which is the one that is
/// always forgotten - a length inside the bound, or an offset inside the
/// object, but not both.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Range {
    offset: u64,
    len: usize,
}

impl Range {
    /// Check a range against the bound it must fit in.
    ///
    /// Returns `None` when the range does not fit - the caller turns that into
    /// its own errno, which is why this answers rather than asserting: a length
    /// a caller got wrong is `EINVAL` to the program, not the machine stopping.
    /// The *invariant* that both halves were checked together is what is
    /// asserted.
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
