//! t-netns-max - `/proc/sys/user/max_net_namespaces` is the ceiling the next
//! network namespace is judged against.
//!
//! A net namespace is a whole stack in `net`'s registry, and that registry
//! never frees one: the identity is a bare number, not a refcounted object
//! (`docs/notes/` §6.3's named gap). So `unshare(CLONE_NEWNET)` in a loop is
//! the user-steerable store §8.0 bounds, and the knob is Linux's
//! `/proc/sys/user/max_net_namespaces` under its own path and default shape -
//! except that this kernel keeps the count machine-wide (one user) and defaults
//! it to 64 rather than Linux's 0 = unlimited, because the stacks are heap
//! this kernel must bound.
//!
//! The program lowers the ceiling to one, calls `unshare(CLONE_NEWNET)` until
//! it is refused, and requires **`ENOMEM`** with at most one namespace made
//! under that ceiling - a ceiling already reached by earlier tests makes zero
//! successes just as valid. It restores the original number and requires the
//! next unshare to be accepted, so the knob is a live ceiling rather than a
//! latch. Nothing is freed on success: a net namespace's stack lives to the end
//! of the boot, which is the gap this ceiling exists for.

use mpos_user_tests::Report;

const MAX_FILE: &str = "/proc/sys/user/max_net_namespaces";

fn last_errno() -> i32 {
    std::io::Error::last_os_error().raw_os_error().unwrap_or(0)
}

fn read_max() -> Option<usize> {
    std::fs::read_to_string(MAX_FILE).ok()?.trim().parse().ok()
}

fn write_max(count: usize) -> bool {
    std::fs::write(MAX_FILE, format!("{count}\n")).is_ok()
}

fn make_net_namespace() -> Result<(), i32> {
    let rc = unsafe { libc::unshare(libc::CLONE_NEWNET) };
    if rc < 0 { Err(last_errno()) } else { Ok(()) }
}

fn main() {
    println!("t-netns-max");
    let mut r = Report::new();

    // Making a network namespace needs CAP_SYS_ADMIN; the payload runs as root.
    if unsafe { libc::geteuid() } != 0 {
        println!("note: not root; the net-namespace ceiling needs CAP_SYS_ADMIN");
        r.check("the net-namespace ceiling needs a privileged caller", true);
        r.finish();
    }

    let original = read_max();
    r.check(
        "max_net_namespaces reports a decimal ceiling",
        original.is_some_and(|count| count > 0),
    );
    let Some(original) = original else {
        r.finish();
    };

    let lowered = write_max(1);
    r.check("max_net_namespaces can be lowered", lowered);
    if !lowered {
        r.finish();
    }

    let mut made = 0usize;
    let mut refusal = 0;
    for _ in 0..8 {
        match make_net_namespace() {
            Ok(()) => made += 1,
            Err(error) => {
                refusal = error;
                break;
            }
        }
    }
    r.check(
        &format!("the next unshare is refused with ENOMEM (got {refusal}, made {made})"),
        refusal == libc::ENOMEM,
    );
    r.check(
        &format!("a ceiling of one made at most one namespace (made {made})"),
        made <= 1,
    );

    let restored = write_max(original);
    r.check("the original max_net_namespaces is restored", restored);
    r.check(
        "the restored ceiling accepts the next namespace",
        restored && make_net_namespace().is_ok(),
    );

    r.finish();
}
