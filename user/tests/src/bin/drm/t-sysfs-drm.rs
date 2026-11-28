//! `/sys/class/drm`: the class a compositor enumerates to find a display at all.
//!
//! Weston's DRM backend does not open `/dev/dri/card0` by name - it walks
//! `/sys/class/drm`, matches each sysname against `card[0-9]*`, and opens what
//! answers as its primary GPU. `udev` gives the card its seat and its `by-path`
//! link from the same class. So a machine with a working `/dev/dri/card0` and no
//! `/sys/class/drm` is a machine no compositor can find, however good the node
//! is.
//!
//! This program exists because a record said otherwise and nothing measured it.
//! `docs/notes/appendix-status-board.md` §13.26 carried "**Named, not fixed.**
//! The second machine has no `/dev/dri/card0` and no `/sys/class/drm`: both hang
//! off a *PCI function*, which only the first machine has" - but the pair of
//! nodes was ungated in `fa46174` (2026-10-09, `src/drivers/devices.rs`: "The
//! gate this block used to carry was `target_arch = "x86_64"`") and `sysfs`'s
//! `build_drm` grew the `virtual/virtio-gpu` stand-in for a machine whose bus
//! names no display function in `d17dcac` (2026-10-13). The record was last
//! touched 2026-10-12, between the two.
//!
//! What the claims split on is the one thing the two machines genuinely differ
//! in: where the card's *parent* lives. The first machine's card hangs off a PCI
//! function (`.../pci0000:00/0000:00:0N.0/drm/card0`), the second's off the
//! `virtual/virtio-gpu` stand-in. Both are the same class entry with the same
//! attributes, which is what a compositor reads. Even the first machine's
//! function *number* is not the kernel's: the same kernel read `00:05.0` under
//! the sweep's QEMU wiring and `00:03.0` under `img-command-boot-2d.sh`, so the
//! path is printed as a note rather than asserted.
//!
//! Measured on this host first (`MPOS_ON_HOST=1`): `/sys/class/drm` exists, holds
//! `card1` with `card1-DP-1`..`card1-DP-4` connector entries beside it, and
//! `card1/uevent` is `MAJOR`/`MINOR`/`DEVNAME`/`DEVTYPE`. The host's card number
//! is not this kernel's, so the claims below name `card0` only where this kernel
//! is the subject.

use mpos_user_tests::Report;

use std::fs;
use std::os::unix::fs::MetadataExt;

const CLASS: &str = "/sys/class/drm";

/// The class entry's directory, or `None` when the tree has no such class.
fn card_dir() -> Option<String> {
    let entries = fs::read_dir(CLASS).ok()?;
    for entry in entries.flatten() {
        let name = entry.file_name().to_string_lossy().into_owned();
        // The three shapes the class holds: the card itself (`card0`), the
        // render node (`renderD128`), and a connector (`card0-DP-1`). Only the
        // first is what a compositor matches `card[0-9]*` against.
        if name.starts_with("card")
            && name[4..].chars().all(|c| c.is_ascii_digit())
            && name.len() > 4
        {
            return Some(name);
        }
    }
    None
}

fn read(path: &str) -> Option<String> {
    fs::read_to_string(path).ok()
}

fn main() {
    let host = mpos_user_tests::host_run();
    let mut report = Report::new();

    // The class itself. This is the claim the record denied on one machine, and
    // the one a compositor cannot work around: libudev enumerates this class.
    let entries = fs::read_dir(CLASS).ok();
    report.check("/sys/class/drm is a readable directory", entries.is_some());

    let Some(card) = card_dir() else {
        report.check("and it holds a card entry (card[0-9]*)", false);
        report.finish();
    };
    report.check(&format!("and it holds a card entry ({card})"), true);

    // `dev` is how a reader turns the class entry into a device number without
    // opening anything - it is `major:minor` in the same two words `stat`
    // answers for the node, and they have to agree or a reader that resolves one
    // and opens the other gets a different device.
    let dev = read(&format!("{CLASS}/{card}/dev"));
    report.check(
        &format!("{card}/dev names the DRM major"),
        dev.as_deref()
            .and_then(|text| text.trim().split_once(':'))
            .is_some_and(|(major, _)| major == "226"),
    );

    // The four-line `uevent` a card has, measured on the host: `MAJOR`, `MINOR`,
    // `DEVNAME`, `DEVTYPE=drm_minor` - and none of the three words that belong to
    // a netlink message rather than to this file.
    let uevent = read(&format!("{CLASS}/{card}/uevent")).unwrap_or_default();
    let lines: Vec<&str> = uevent.lines().collect();
    report.check(
        "the card's uevent has the four lines a DRM minor has",
        lines.len() == 4
            && lines[0].starts_with("MAJOR=")
            && lines[1].starts_with("MINOR=")
            && lines[2].starts_with("DEVNAME=")
            && lines[3] == "DEVTYPE=drm_minor",
    );
    report.check(
        "and names the node under dri/",
        lines
            .get(2)
            .is_some_and(|line| line.starts_with("DEVNAME=dri/card")),
    );
    report.check(
        "and carries no netlink-only word",
        !uevent.contains("ACTION=")
            && !uevent.contains("DEVPATH=")
            && !uevent.contains("SUBSYSTEM="),
    );

    // The class entry is a *symlink* into the device tree, not a directory of its
    // own: `readlink` is how a reader climbs from the node to the device driving
    // it (`device`, then that device's own `drm/`). A plain directory here would
    // satisfy every claim above and still break the identity check libdrm does.
    let resolved = fs::read_link(format!("{CLASS}/{card}"));
    report.check(
        "the class entry is a link into /sys/devices",
        resolved
            .as_ref()
            .is_ok_and(|target| target.to_string_lossy().contains("/devices/")),
    );
    let parent = resolved
        .ok()
        .map(|target| target.to_string_lossy().into_owned())
        .unwrap_or_default();
    // Where the card hangs is the one thing the two *boards* differ in, so it is
    // noted rather than claimed: a machine whose driver declared a PCI function
    // names it, and a machine whose bus names none keeps the `virtual/virtio-gpu`
    // stand-in (`d17dcac`). Both are honest, so a claim here would pin a fact
    // about the bus rather than about the kernel - and on the first machine even
    // the function's number is the harness's, not the kernel's: the same kernel
    // read `0000:00:05.0` under the sweep's QEMU wiring and `0000:00:03.0` under
    // `img-command-boot-2d.sh`, which is why this line prints instead of asserting.
    println!("note:  {card} resolves to {parent}");
    // Which parent is the machines' one real difference, and both are honest: a
    // card whose driver declared a PCI function hangs off it, and a machine whose
    // bus names none keeps the stand-in. `d17dcac`'s doc says why inventing a
    // function would be worse.
    report.check(
        "and that link runs through a device, not a bare class directory",
        parent.contains("/drm/card"),
    );
    if !host {
        // This kernel: the node it registers is `card0`, so the entry a
        // compositor matches must be that one.
        report.check("this kernel's card is card0", card == "card0");
        // And the two doors agree - `/dev/dri/card0`'s device number is the one
        // the class entry named. This is the claim the record denied together
        // with the class, so the pair is checked together.
        let node = fs::metadata("/dev/dri/card0");
        report.check(
            "/dev/dri/card0 exists and its st_rdev is that same 226:0",
            node.is_ok_and(|meta| {
                let dev = meta.rdev();
                let major = (dev >> 8) & 0xfff;
                let minor = (dev & 0xff) | ((dev >> 12) & 0xfff00);
                major == 226 && minor == 0
            }),
        );
    }

    report.finish();
}
