//! Per-core fork/COW counters, for the one class the online-placement trial
//! could not name with a print (`docs/notes/` §17).
//!
//! The failures are all forks: a child's write reaching the parent's copy, or
//! a parent's page changing under it. A print inside the fork or the fault
//! path changes the timing enough to hide the race (three `t-clone` runs
//! passed under one), so the instrument is counters the heartbeat prints
//! beside the task states. The three questions they answer:
//!
//! * did `clone_frame_ref` find a frame owned by nobody (`REF_ZERO`)?
//! * did the child start its split from the frame the parent maps
//!   (`OLD_EQ_PARENT`), and did it end **on** that same frame
//!   (`NEW_EQ_PARENT` - the parent has the child's private copy)?
//! * did the parent's hardening pass find a page already read-only
//!   (`HARDEN_RO`), which the VMA said was writable?
//!
//! Only a test build carries them: the heartbeat that prints them is selftest
//! too, and the counters would be dead weight in a production image.

use core::sync::atomic::{AtomicU32, Ordering};

use crate::percpu::MAX_CPUS;

/// One column per core the machine may bring up.
macro_rules! columns {
    ($($name:ident),* $(,)?) => {
        $(
            static $name: [AtomicU32; MAX_CPUS] = [const { AtomicU32::new(0) }; MAX_CPUS];
        )*
    };
}

columns! {
    SPLITS,
    OLD_EQ_PARENT,
    NEW_EQ_PARENT,
    NEW_EQ_PARENT_COW,
    PARENT_OTHER,
    PARENT_NONE,
    REF_ZERO,
    HARDEN,
    HARDEN_RO,
    SETTID,
    SETTID_COW,
    SETTID_WRITABLE,
    SETTID_ROOT_ELSEWHERE,
    SETTID_PTE_WRITABLE,
    SETTID_SPLIT,
    SETTID_UNSPLIT,
    SETTID_PARENT_CHILD_COPY,
    SETTID_PARENT_ELSE,
}

fn slot() -> usize {
    (crate::hal::core_index() as usize) % MAX_CPUS
}

fn bump(column: &[AtomicU32; MAX_CPUS]) {
    column[slot()].fetch_add(1, Ordering::Relaxed);
}

/// One `clone_frame_ref` and the count it answered before the increment.
pub(crate) fn note_clone_ref(before: u32) {
    if before == 0 {
        bump(&REF_ZERO);
    }
}

/// One parent-page hardening pass; `was_writable` is what
/// `set_cow_bit_quietly` answered.
pub(crate) fn note_harden(was_writable: bool) {
    bump(&HARDEN);
    if !was_writable {
        bump(&HARDEN_RO);
    }
}

/// One resolved split: the child's frame before and after, and the parent's
/// `(frame, cow)` at the same address (`None` when no parent space answers).
pub(crate) fn note_split(
    before: Option<usize>,
    after: Option<usize>,
    parent: Option<(usize, bool, bool)>,
) {
    bump(&SPLITS);
    match parent {
        Some((frame, cow, _writable)) => {
            if before == Some(frame) {
                bump(&OLD_EQ_PARENT);
            }
            if after == Some(frame) {
                bump(&NEW_EQ_PARENT);
                if cow {
                    bump(&NEW_EQ_PARENT_COW);
                }
            } else {
                bump(&PARENT_OTHER);
            }
        }
        None => bump(&PARENT_NONE),
    }
}

/// One `CLONE_CHILD_SETTID` write: was the word COW, writable, and was the
/// child's own root the active one?
pub(crate) fn note_settid(cow: bool, writable: bool, same_root: bool) {
    bump(&SETTID);
    if cow {
        bump(&SETTID_COW);
    } else {
        bump(&SETTID_WRITABLE);
    }
    if writable {
        bump(&SETTID_PTE_WRITABLE);
    }
    if !same_root {
        bump(&SETTID_ROOT_ELSEWHERE);
    }
}

/// The frames around one `CLONE_CHILD_SETTID` write: the child's before and
/// after, and the parent's after.
pub(crate) fn note_settid_frames(
    child_before: Option<usize>,
    child_after: Option<usize>,
    parent_after: Option<usize>,
) {
    if child_before != child_after && child_after.is_some() {
        bump(&SETTID_SPLIT);
    } else if child_before.is_some() {
        bump(&SETTID_UNSPLIT);
    }
    if let (Some(child), Some(parent)) = (child_after, parent_after) {
        if child == parent {
            bump(&SETTID_PARENT_CHILD_COPY);
        } else if child_before != Some(parent) {
            bump(&SETTID_PARENT_ELSE);
        }
    }
}

/// One line the heartbeat prints beside the task states: only columns that
/// have moved are named, so a healthy boot stays short.
pub(crate) fn line() -> alloc::string::String {
    let mut line = alloc::string::String::from("cow:");
    for core in 0..MAX_CPUS {
        let splits = SPLITS[core].load(Ordering::Relaxed);
        let moves = splits
            + OLD_EQ_PARENT[core].load(Ordering::Relaxed)
            + NEW_EQ_PARENT[core].load(Ordering::Relaxed)
            + NEW_EQ_PARENT_COW[core].load(Ordering::Relaxed)
            + PARENT_OTHER[core].load(Ordering::Relaxed)
            + PARENT_NONE[core].load(Ordering::Relaxed)
            + REF_ZERO[core].load(Ordering::Relaxed)
            + HARDEN[core].load(Ordering::Relaxed)
            + HARDEN_RO[core].load(Ordering::Relaxed)
            + SETTID[core].load(Ordering::Relaxed)
            + SETTID_COW[core].load(Ordering::Relaxed)
            + SETTID_WRITABLE[core].load(Ordering::Relaxed)
            + SETTID_ROOT_ELSEWHERE[core].load(Ordering::Relaxed)
            + SETTID_PTE_WRITABLE[core].load(Ordering::Relaxed)
            + SETTID_SPLIT[core].load(Ordering::Relaxed)
            + SETTID_UNSPLIT[core].load(Ordering::Relaxed)
            + SETTID_PARENT_CHILD_COPY[core].load(Ordering::Relaxed)
            + SETTID_PARENT_ELSE[core].load(Ordering::Relaxed);
        if moves == 0 {
            continue;
        }
        line.push_str(&alloc::format!(
            " c{core} split {splits} old {} new {} newcow {} other {} none {} refzero {} harden {}/{};",
            OLD_EQ_PARENT[core].load(Ordering::Relaxed),
            NEW_EQ_PARENT[core].load(Ordering::Relaxed),
            NEW_EQ_PARENT_COW[core].load(Ordering::Relaxed),
            PARENT_OTHER[core].load(Ordering::Relaxed),
            PARENT_NONE[core].load(Ordering::Relaxed),
            REF_ZERO[core].load(Ordering::Relaxed),
            HARDEN[core].load(Ordering::Relaxed),
            HARDEN_RO[core].load(Ordering::Relaxed),
        ));
        let settid = SETTID[core].load(Ordering::Relaxed);
        if settid != 0 {
            line.push_str(&alloc::format!(
                " settid {settid} cow {} writable {} root-elsewhere {};",
                SETTID_COW[core].load(Ordering::Relaxed),
                SETTID_WRITABLE[core].load(Ordering::Relaxed),
                SETTID_ROOT_ELSEWHERE[core].load(Ordering::Relaxed),
            ));
            line.push_str(&alloc::format!(
                " pte-writable {};",
                SETTID_PTE_WRITABLE[core].load(Ordering::Relaxed),
            ));
            line.push_str(&alloc::format!(
                " settid-frames split {} unsp {} parentcopy {} parentelse {};",
                SETTID_SPLIT[core].load(Ordering::Relaxed),
                SETTID_UNSPLIT[core].load(Ordering::Relaxed),
                SETTID_PARENT_CHILD_COPY[core].load(Ordering::Relaxed),
                SETTID_PARENT_ELSE[core].load(Ordering::Relaxed),
            ));
        }
    }
    line
}
