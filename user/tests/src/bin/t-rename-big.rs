//! t-rename-big - renaming a large directory tree is not `EINVAL`.
//!
//! The reach check behind `rename(dir, ...)` asks whether the destination sits
//! inside the directory being moved. Linux walks **up** from the destination
//! (`is_subdir`); this kernel used to walk the source's whole tree downward and
//! answer "inside" once it had visited 512 directories. A Rust documentation
//! tree crosses that bound, so installing `rust-docs` failed with
//! `Invalid argument` on a rename that Linux serves
//! (`docs/notes/03-filesystem.md` §3.35).
//!
//! The shape here is the smallest one that separates the two: a directory with
//! more than 512 subdirectories, renamed beside itself. Nothing about it is
//! near the tree it moves into.

use std::fs;
use std::path::Path;

/// What the test reports: a name, and whether the claim held.
struct Report {
    failed: bool,
}

impl Report {
    fn check(&mut self, name: &str, ok: bool) {
        println!("{}  {}", if ok { "ok:  " } else { "FAIL:" }, name);
        self.failed |= !ok;
    }
}

/// A directory the test owns outright, emptied before use.
fn scratch() -> &'static Path {
    let dir = Path::new("/tmp/t-rename-big_dir");
    let _ = fs::remove_dir_all(dir);
    fs::create_dir(dir).expect("create the scratch directory");
    dir
}

fn main() {
    println!("t-rename-big");
    let mut r = Report { failed: false };
    let dir = scratch();
    let big = dir.join("big");
    let moved = dir.join("moved");
    fs::create_dir(&big).expect("create the tree's root");

    // One more directory than the old visit bound, so the test would have been
    // refused by it rather than by anything about the destination.
    let mut made = 0;
    for i in 0..513 {
        match fs::create_dir(big.join(format!("d{i}"))) {
            Ok(()) => made += 1,
            Err(e) => {
                println!("FAIL: creating child {i}: {e}");
                r.failed = true;
                break;
            }
        }
    }
    r.check("513 subdirectories were made", made == 513);

    let renamed = fs::rename(&big, &moved);
    r.check(
        "renaming a 513-directory tree beside itself is served",
        renamed.is_ok(),
    );
    if let Err(e) = &renamed {
        println!("      rename answered {e}");
    }
    r.check("the old name is gone", !big.exists());
    r.check(
        "the new name holds the tree",
        moved.join("d512").is_dir() && moved.join("d0").is_dir(),
    );

    let _ = fs::remove_dir_all(dir);
    println!("{}", if r.failed { "FAILED" } else { "PASS" });
    std::process::exit(if r.failed { 1 } else { 0 });
}
