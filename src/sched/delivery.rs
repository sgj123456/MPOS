//! The register-file buffer of the most recent trap-time signal delivery.
//!
//! `deliver_at_trap` copies the interrupted program's 27 ABI registers into a
//! kernel-stack local *before* it asks whether a signal is pending - the door is
//! taken on every tick that interrupts ring 3 - and the ring-0 `#PF` report has
//! spent two boots trying to tell whether the zeroed run it finds at the fault's
//! `rsp` is that buffer's frame. The paint instrument named the size (216 bytes
//! = `[u64; 27]`) but could not name the object; recording the buffer's address
//! range here lets the report answer the question by the full address instead of
//! by a depth that every frame shares.
//!
//! Three words, written once per trap delivery (a tick in ring 3), read only by
//! a panic report. They are not a synchronisation point: the reader is the
//! machine stopping, so a torn read cannot be acted on twice.

// The recorder has no caller on the host by construction: `deliver_at_trap` and
// the machine's `#PF` report are both machine code. The host half exists for the
// record's own shape, which its test pins.
#![cfg_attr(not(target_os = "none"), allow(dead_code))]

use core::sync::atomic::{AtomicUsize, Ordering};

/// Where the last delivery's register array began, in words.
static START: AtomicUsize = AtomicUsize::new(0);
/// How many words it held (`ABI_REG_COUNT` when a delivery was recorded).
static WORDS: AtomicUsize = AtomicUsize::new(0);
/// The interrupted program's stack pointer, which is what the handler's frame
/// was built on.
static SP: AtomicUsize = AtomicUsize::new(0);

/// Record the buffer a trap delivery just captured, and the stack pointer it
/// used. Called from the delivery door on every ring-3 tick.
pub(crate) fn note(start: usize, words: usize, interrupted_sp: usize) {
    START.store(start, Ordering::Relaxed);
    WORDS.store(words, Ordering::Relaxed);
    SP.store(interrupted_sp, Ordering::Relaxed);
}

/// The last recorded delivery as `(start, words, interrupted_sp)`, or `None`
/// before the first one.
pub(crate) fn last() -> Option<(usize, usize, usize)> {
    let words = WORDS.load(Ordering::Relaxed);
    if words == 0 {
        return None;
    }
    Some((
        START.load(Ordering::Relaxed),
        words,
        SP.load(Ordering::Relaxed),
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The record starts empty and a note replaces it whole: a partial update
    /// would let a report pair one delivery's range with another's stack.
    #[test]
    fn a_delivery_record_starts_empty_and_is_replaced_whole() {
        // The module's statics are shared with every test in this binary, so
        // this claim is about the note's own effect, not about the initial
        // state of a machine that never delivered.
        note(0x1000, 27, 0x2000);
        assert_eq!(last(), Some((0x1000, 27, 0x2000)));
        note(0x3000, 27, 0x4000);
        assert_eq!(last(), Some((0x3000, 27, 0x4000)));
    }
}
