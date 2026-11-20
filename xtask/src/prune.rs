//! `cargo xtask prune`: throw away the build output that is cheap to make again
//! and expensive to keep.
//!
//! A session that tests on a machine leaves far more behind than it needs to:
//! every probe boots a copy of a multi-gigabyte disk image, every gate writes a
//! log, and every experiment writes a scratch tree. Left alone that is hundreds
//! of gigabytes - one measured tree held 114 GiB of hand-built probe images, 23
//! GiB of scratch and 2.9 GiB of logs against a 2 GiB machine image.
//!
//! What this removes is the *disposable* half, and nothing else:
//!
//! - `build/imgcmd/*.img` - copies of the installed image made by hand for a
//!   probe. The installed image itself (`build/mpos-*.img`) and the sweep's own
//!   media (`build/*-sweep.img`, `build/*-disk.img`) are canonical outputs that
//!   `cargo xtask run`/`test` boot, so they stay;
//! - `build/probe/` - a hand-built probe tree;
//! - `build/*.log` and `build/imgcmd/serial.log` older than a week - the gates
//!   that wrote them are cheap to re-run, and the numbers recorded in
//!   `docs/notes/` are the record, not the raw log;
//! - `build/scratch/<dir>` older than a week - probe sources and images nobody
//!   has touched since. `build/scratch` itself is never removed, and a file left
//!   in it is untouched: only whole directories age out.
//!
//! `cargo xtask clean` remains the "remove everything" door. This one keeps the
//! machine image and the current week's evidence, which is what makes it safe to
//! run between experiments.

use std::fs;
use std::path::Path;
use std::time::{Duration, SystemTime};

use anyhow::Result;

/// How old a log or a scratch directory has to be before it is disposable.
///
/// A week: long enough that an investigation which paused over a weekend still
/// has its logs, short enough that a month of sessions does not become tens of
/// gigabytes.
const KEEP: Duration = Duration::from_secs(7 * 24 * 60 * 60);

/// What one prune removed, summed for the report.
#[derive(Default)]
struct Freed {
    files: usize,
    bytes: u64,
    skipped: usize,
}

impl Freed {
    fn add_file(&mut self, path: &Path) {
        let size = fs::metadata(path).map(|meta| meta.len()).unwrap_or(0);
        if fs::remove_file(path).is_ok() {
            self.files += 1;
            self.bytes += size;
        }
    }
}

/// Remove the disposable half of `build_dir`, printing what it did.
pub fn run(build_dir: impl AsRef<Path>) -> Result<()> {
    let build_dir = build_dir.as_ref();
    let mut freed = Freed::default();
    let imgcmd = build_dir.join("imgcmd");
    prune_probe_images(&imgcmd, &mut freed)?;
    prune_tree(&build_dir.join("probe"), &mut freed);
    prune_old_files(build_dir, &mut freed)?;
    prune_old_serial(&imgcmd, &mut freed);
    prune_old_scratch(&build_dir.join("scratch"), &mut freed);

    println!(
        "prune: removed {} file(s), {:.1} MiB freed{}",
        freed.files,
        freed.bytes as f64 / (1024.0 * 1024.0),
        if freed.skipped > 0 {
            format!("; {} item(s) kept (recent or canonical)", freed.skipped)
        } else {
            String::new()
        }
    );
    Ok(())
}

/// `imgcmd/*.img`: probe copies. The canonical images live one level up.
fn prune_probe_images(imgcmd: &Path, freed: &mut Freed) -> Result<()> {
    let entries = match fs::read_dir(imgcmd) {
        Ok(entries) => entries,
        // A tree that never ran a probe has no `imgcmd` at all.
        Err(_) => return Ok(()),
    };
    for entry in entries.flatten() {
        let path = entry.path();
        if path.extension().and_then(|ext| ext.to_str()) == Some("img") {
            freed.add_file(&path);
        }
    }
    Ok(())
}

fn prune_tree(path: &Path, freed: &mut Freed) {
    if !path.exists() {
        return;
    }
    let bytes = tree_bytes(path);
    let files = count_files(path);
    if fs::remove_dir_all(path).is_ok() {
        freed.files += files;
        freed.bytes += bytes;
    }
}

fn prune_old_files(build_dir: &Path, freed: &mut Freed) -> Result<()> {
    let entries = match fs::read_dir(build_dir) {
        Ok(entries) => entries,
        Err(_) => return Ok(()),
    };
    for entry in entries.flatten() {
        let path = entry.path();
        if path.extension().and_then(|ext| ext.to_str()) != Some("log") {
            continue;
        }
        if is_old(&path) {
            freed.add_file(&path);
        } else {
            freed.skipped += 1;
        }
    }
    Ok(())
}

fn prune_old_serial(imgcmd: &Path, freed: &mut Freed) {
    let serial = imgcmd.join("serial.log");
    if serial.exists() && is_old(&serial) {
        freed.add_file(&serial);
    } else if serial.exists() {
        freed.skipped += 1;
    }
}

fn prune_old_scratch(scratch: &Path, freed: &mut Freed) {
    let Ok(entries) = fs::read_dir(scratch) else {
        return;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        // Only whole directories age out: a scratch *file* is somebody's probe
        // source and costs nothing.
        if !path.is_dir() {
            continue;
        }
        if is_old(&path) {
            prune_tree(&path, freed);
        } else {
            freed.skipped += 1;
        }
    }
}

fn is_old(path: &Path) -> bool {
    let Ok(modified) = fs::metadata(path).and_then(|meta| meta.modified()) else {
        return false;
    };
    SystemTime::now()
        .duration_since(modified)
        .map(|age| age > KEEP)
        .unwrap_or(false)
}

fn tree_bytes(path: &Path) -> u64 {
    let Ok(entries) = fs::read_dir(path) else {
        return 0;
    };
    entries
        .flatten()
        .map(|entry| {
            let path = entry.path();
            let Ok(meta) = fs::metadata(&path) else {
                return 0;
            };
            if meta.is_dir() {
                tree_bytes(&path)
            } else {
                meta.len()
            }
        })
        .sum()
}

fn count_files(path: &Path) -> usize {
    let Ok(entries) = fs::read_dir(path) else {
        return 0;
    };
    entries
        .flatten()
        .map(|entry| {
            if entry.path().is_dir() {
                count_files(&entry.path())
            } else {
                1
            }
        })
        .sum()
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;

    use super::*;

    fn scratch_dir(name: &str) -> PathBuf {
        let path = std::env::temp_dir().join(format!("mpos-prune-{}-{}", std::process::id(), name));
        let _ = fs::remove_dir_all(&path);
        fs::create_dir_all(&path).unwrap();
        path
    }

    fn write(path: &Path, bytes: usize) {
        fs::write(path, std::vec![0u8; bytes]).unwrap();
    }

    /// What prune is allowed to remove, what it must keep, and the fact that a
    /// canonical image survives even though it is a `.img` - the counterfactual
    /// is this test with `prune_probe_images` pointed at the build root, which
    /// reddens the "kept" half.
    #[test]
    fn prune_removes_the_disposable_half_only() {
        let build = scratch_dir("policy");
        let imgcmd = build.join("imgcmd");
        fs::create_dir_all(&imgcmd).unwrap();
        // Disposable: a probe copy of the image.
        write(&imgcmd.join("disk-probe.img"), 4096);
        write(&imgcmd.join("serial.log"), 16);
        // Canonical: the installed image and the sweep's own media.
        write(&build.join("mpos-uefi-x86_64.img"), 8192);
        write(&build.join("x86_64-sweep.img"), 8192);
        // A log: one recent (kept), one old (removed).
        write(&build.join("recent.log"), 32);
        write(&build.join("old.log"), 32);
        let old = SystemTime::now() - KEEP - Duration::from_secs(60);
        let old_log = fs::File::options()
            .write(true)
            .open(build.join("old.log"))
            .unwrap();
        old_log.set_modified(old).unwrap();
        drop(old_log);
        // Scratch: an old directory goes, a file stays.
        let stale = build.join("scratch").join("stale");
        fs::create_dir_all(&stale).unwrap();
        write(&stale.join("probe.c"), 64);
        let stale_at = SystemTime::now() - KEEP - Duration::from_secs(60);
        fs::File::options()
            .read(true)
            .open(&stale)
            .unwrap()
            .set_modified(stale_at)
            .unwrap();
        write(&build.join("scratch").join("kept.c"), 64);
        // A hand-built probe tree goes whole.
        fs::create_dir_all(build.join("probe")).unwrap();
        write(&build.join("probe").join("t"), 128);

        run(&build).unwrap();

        assert!(
            !imgcmd.join("disk-probe.img").exists(),
            "a probe copy is disposable"
        );
        assert!(!build.join("old.log").exists(), "an old log is disposable");
        assert!(!build.join("probe").exists(), "a probe tree is disposable");
        assert!(!stale.exists(), "an old scratch directory is disposable");
        assert!(
            build.join("mpos-uefi-x86_64.img").exists(),
            "the machine image is canonical"
        );
        assert!(
            build.join("x86_64-sweep.img").exists(),
            "the sweep's media is canonical"
        );
        assert!(
            build.join("recent.log").exists(),
            "this week's logs are evidence"
        );
        assert!(
            build.join("scratch").join("kept.c").exists(),
            "a scratch file is somebody's probe"
        );
        let _ = fs::remove_dir_all(&build);
    }
}
