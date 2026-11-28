# Probe corpus — the programs a measurement was taken with

Every `§N.M` section in `docs/notes/` states a rule this kernel implements and
the number that says Linux agrees. The program that produced that number is
here, because a measurement is only reproducible if its instrument survives.

**Why this directory exists.** These probes used to live in `` and
`` — both gitignored — so a code comment saying
"measured, see `g.c`" was a pointer to nothing on any machine
but the one that wrote it, and after a `cargo xtask clean` it was a pointer to
nothing on that machine either. Measured 2026-11-28: 613 distinct probe paths
were cited from `src/`, `arch/`, `crates/`, `xtask/` and `user/`, and **430 of
them no longer existed**. `` was empty; 947 citations named it.

**What is here, and what is not.** The sources that still existed on the
machine the corpus was gathered from, and nothing else. Compiled binaries are
*not* kept — a 26 KiB ELF says nothing a rebuild from its `.c` does not, and
`probe_clone3` and `probe_clone3.c` measure the same thing. A probe that is
gone stays gone; its number is in the `§N.M` the citing comment names, and the
comment cites the section rather than a path that cannot be walked.

**How a probe is read.** Most are C, built with `musl-gcc` and run against the
host (to get Linux's answer) and, statically, against a guest image (to get
this kernel's). Each carries a header saying what it measures, how to build it,
and what the two answers were. `probe_at_dirfd.c` is the exemplar.

**Rules for adding one.**

- The probe that settles a rule lands here **in the same commit** as the
  `§N.M` section that quotes it, and the section names it by this path.
- A code comment cites the `§N.M`, not the probe: a section is stable, a
  filename is not, and the section survives the probe being superseded.
- A probe whose number is superseded is deleted with the section that carried
  it rewritten; there is no archive of probes whose claims no longer hold.
