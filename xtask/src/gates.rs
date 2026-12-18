//! The target gate as a rule rather than a habit (NOTES.md §11.2 Step F).
//!
//! `src/lib.rs` decides which modules the host build compiles, and that
//! decision is a per-module judgement: a module belongs on the host when its
//! logic touches no hardware, no port I/O, no virtio ring and no real clock -
//! and, the half that keeps being forgotten, *its dependencies must be
//! host-compiled too, transitively*. Nothing in the compiler objects when that
//! judgement is applied in a way that contradicts itself, and that is the
//! failure this file exists to catch: a `#[cfg(test)]` module written inside a
//! file that only a `target_os = "none"` build ever reaches. The annotation
//! says "run me on the host", the gate says the host never sees the file, and
//! the test has therefore never run. `src/net/socket.rs` carried three of those
//! (ARCHITECTURE.md §9 V-11) until Step F settled it.
//!
//! The check is deliberately textual and crude - a `cfg` is matched, not
//! evaluated - because that is what makes it cheap enough to run on every
//! `cargo xtask test`. Its own tests build a two-file tree of both shapes, so a
//! checker that has stopped being able to tell "gated" from "ungated" fails
//! loudly rather than reporting a clean tree (the lesson `t-ioctl`'s wrong
//! `RNDADDENTROPY` constant taught: a check that cannot tell a credit from a
//! drain agrees with itself and pins nothing).

use std::collections::HashSet;
use std::fs;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result};

/// A test module that can never run: the file it lives in is reachable only
/// through a module gated `target_os = "none"`, so no host build compiles it.
#[derive(Debug)]
pub struct DeadTest {
    /// The file, relative to the workspace root where that is possible.
    pub file: PathBuf,
    /// 1-based line of the `#[cfg(...)]` attribute that claims the host.
    pub line: usize,
    /// The module path whose gate makes it dead, e.g. `crate::net`.
    pub gated_by: String,
}

/// Every `#[cfg(test)]` in the tree that a `target_os = "none"` gate hides from
/// the host build. Empty is the healthy answer.
pub fn dead_host_tests(root: &Path) -> Result<Vec<DeadTest>> {
    let entry = root.join("src/lib.rs");
    let mut out = Vec::new();
    let mut seen = HashSet::new();
    visit(&entry, false, String::from("crate"), &mut out, &mut seen)?;
    Ok(out)
}

/// Walks the module tree the way the compiler resolves it - `mod x;` in
/// `dir/mod.rs` is `dir/x.rs` or `dir/x/mod.rs` - carrying the gate state down
/// so a child of a machine-only module is machine-only whatever its own
/// attribute says.
fn visit(
    file: &Path,
    machine_only: bool,
    module_path: String,
    out: &mut Vec<DeadTest>,
    seen: &mut HashSet<PathBuf>,
) -> Result<()> {
    // A `#[path]` include can name the same file twice; and a module reached
    // twice would report its dead tests twice.
    if !seen.insert(file.to_path_buf()) {
        return Ok(());
    }
    let text =
        fs::read_to_string(file).with_context(|| format!("Failed to read {}", file.display()))?;

    if machine_only {
        for (line, attribute) in cfg_attributes(&text) {
            if attribute_mentions(&attribute, "test") {
                out.push(DeadTest {
                    file: file.to_path_buf(),
                    line,
                    gated_by: module_path.clone(),
                });
            }
        }
    }

    for (name, gate) in module_declarations(&text) {
        let Some(child) = resolve_module(file, &name) else {
            // An inline `mod x { … }`, or a declaration this walk cannot
            // resolve; either way there is no separate file to inspect.
            continue;
        };
        let child_machine_only = machine_only || gate_is_machine_only(&gate);
        visit(
            &child,
            child_machine_only,
            format!("{module_path}::{name}"),
            out,
            seen,
        )?;
    }
    Ok(())
}

/// The `mod name;` declarations in `text`, each with the `#[cfg(...)]`
/// attribute immediately above it (`""` when there is none).
///
/// "Immediately above" allows blank lines, doc comments and further attributes
/// between the two, and is cleared by anything else - which is what stops the
/// gate on one declaration from being read as the gate on the next.
fn module_declarations(text: &str) -> Vec<(String, String)> {
    let mut out = Vec::new();
    let mut pending: Option<String> = None;
    for line in logical_lines(text) {
        let trimmed = line.trim();
        if let Some(attribute) = as_attribute(&line) {
            if attribute.starts_with("#[cfg(") {
                pending = Some(attribute);
            }
            continue;
        }
        if trimmed.is_empty() || trimmed.starts_with("//") {
            continue;
        }
        match mod_declaration(trimmed) {
            Some(name) => out.push((name, pending.take().unwrap_or_default())),
            None => pending = None,
        }
    }
    out
}

/// The `#[cfg(...)]` attributes in `text` with their 1-based line numbers.
fn cfg_attributes(text: &str) -> Vec<(usize, String)> {
    let mut out = Vec::new();
    for (line, number) in numbered_logical_lines(text) {
        if let Some(attribute) = as_attribute(&line)
            && attribute.starts_with("#[cfg(")
        {
            out.push((number, attribute));
        }
    }
    out
}

/// The lines of `text` with each attribute reassembled into one, so an
/// attribute written across several lines is still one string.
fn logical_lines(text: &str) -> Vec<String> {
    numbered_logical_lines(text)
        .into_iter()
        .map(|(line, _)| line)
        .collect()
}

fn numbered_logical_lines(text: &str) -> Vec<(String, usize)> {
    let lines: Vec<&str> = text.lines().collect();
    let mut out = Vec::new();
    let mut i = 0;
    while i < lines.len() {
        let start = i + 1;
        if !lines[i].trim_start().starts_with("#[") {
            out.push((lines[i].to_owned(), start));
            i += 1;
            continue;
        }
        let mut attribute = lines[i].trim().to_owned();
        while !balanced(&attribute) && i + 1 < lines.len() {
            i += 1;
            attribute.push(' ');
            attribute.push_str(lines[i].trim());
        }
        out.push((attribute, start));
        i += 1;
    }
    out
}

/// `Some(name)` for a `mod name;` declaration (with or without a visibility),
/// `None` for everything else - including an inline `mod name { … }`, which has
/// no file of its own to walk into.
fn mod_declaration(line: &str) -> Option<String> {
    let line = line.trim_end_matches(';').trim();
    let line = line
        .strip_prefix("pub(crate) ")
        .or_else(|| line.strip_prefix("pub "))
        .unwrap_or(line);
    let name = line.strip_prefix("mod ")?;
    if !name.is_empty() && name.chars().all(|c| c.is_alphanumeric() || c == '_') {
        Some(name.to_owned())
    } else {
        None
    }
}

/// `file`'s directory plus the module `name`'s path, in the two shapes Rust
/// accepts.
fn resolve_module(file: &Path, name: &str) -> Option<PathBuf> {
    let dir = file.parent()?;
    let base = match file.file_name()?.to_str()? {
        "mod.rs" | "lib.rs" | "main.rs" => dir.to_path_buf(),
        _ => dir.join(file.file_stem()?),
    };
    let flat = base.join(format!("{name}.rs"));
    if flat.exists() {
        return Some(flat);
    }
    let nested = base.join(name).join("mod.rs");
    if nested.exists() {
        return Some(nested);
    }
    None
}

/// Whether a declaration's attribute puts the module in the host build at all.
///
/// Crude on purpose: `#[cfg(all(any(target_os = "none", test), …))]` (the boot
/// handoff's own gate) names the host by way of `test`, so it is *not*
/// machine-only, while `#[cfg(target_os = "none")]` and
/// `#[cfg(all(target_os = "none", target_arch = "x86_64"))]` are.
fn gate_is_machine_only(attribute: &str) -> bool {
    if attribute.is_empty() {
        return false;
    }
    let squeezed = attribute.replace(' ', "");
    squeezed.contains("target_os=\"none\"")
        && !squeezed.contains("not(target_os=\"none\")")
        && !attribute_mentions(attribute, "test")
}

/// Whether `attribute` names `word` as a whole token, so that `test` matches
/// `#[cfg(test)]` and `#[cfg(all(test, …))]` but not a name it happens to be
/// inside.
fn attribute_mentions(attribute: &str, word: &str) -> bool {
    attribute
        .split(|c: char| !(c.is_alphanumeric() || c == '_'))
        .any(|token| token == word)
}

/// Whether every `[` and `(` opened in `attribute` has been closed - i.e.
/// whether the attribute is complete or continues on the next line.
fn balanced(attribute: &str) -> bool {
    let opens = attribute.matches(['[', '(']).count();
    let closes = attribute.matches([']', ')']).count();
    opens <= closes
}

/// `Some(attribute)` when the line is one, with the whole attribute
/// reassembled and trailing text dropped.
fn as_attribute(line: &str) -> Option<String> {
    let trimmed = line.trim();
    if !trimmed.starts_with("#[") {
        return None;
    }
    let mut depth = 0i32;
    for (at, c) in trimmed.char_indices() {
        match c {
            '[' => depth += 1,
            ']' => {
                depth -= 1;
                if depth == 0 {
                    return Some(trimmed[..=at].to_owned());
                }
            }
            _ => {}
        }
    }
    Some(trimmed.to_owned())
}

// ---------------------------------------------------------------------------
// The other rule this file carries: no test opening in the boot's own code
// ---------------------------------------------------------------------------

/// Where a test opening could grow back: the boot's own code, and only that.
///
/// Not a walk of the kernel: a boot-time `if testing { … }` can only be written
/// where the boot is written, which is the wiring layer's bodies, the harness
/// beside them and the machine layer's own aarch64 boot. A gate over the whole
/// tree would be a gate over prose - and this list is the reason it is a list:
/// three comments in it say `mpos.selftest` *on purpose*, to record what the
/// kernel stopped reading, so the walk skips comments and the rule is about code.
const BOOT_CODE: &[&str] = &[
    "src/board/flow.rs",
    "src/board/kunit.rs",
    "src/board/mod.rs",
    "src/board/report.rs",
    "src/board/steps.rs",
    "src/board/suites.rs",
    "src/drivers/virtio/probe.rs",
    "arch/src/arch/aarch64/mod.rs",
];

/// A test opening that has grown back into the boot's own code.
#[derive(Debug)]
pub struct TestOpening {
    /// The file, relative to the workspace root.
    pub file: String,
    /// 1-based line.
    pub line: usize,
    /// Which shape it is, as a sentence for the failure message.
    pub what: &'static str,
    /// The offending text, trimmed.
    pub code: String,
}

/// Every way the boot has grown a way to know it is being tested. Empty is the
/// healthy answer.
///
/// The three shapes are the three the refactor removed, each of which the
/// compiler cannot see because it is a *word* rather than a type
/// (`docs/NOTES.md` §15.19, §15.23):
///
/// - the kernel reading a test word off its own command line, which is what
///   `mpos.selftest` was;
/// - `feature = "selftest"` outside a `#[cfg]`, i.e. a check that survives into
///   the shipping kernel and decides something at run time. Inside a `#[cfg]` it
///   is the mechanism - the only place a test build may differ;
/// - an `M*` marker literal (`"M5_VIRTIO_OK"`), the vocabulary whose writers were
///   the checks. A check that comes back should speak in sentences; a reader
///   cannot tell a marker nothing parses from a mechanism.
pub fn test_openings(root: &Path) -> Result<Vec<TestOpening>> {
    let mut out = Vec::new();
    for relative in BOOT_CODE {
        let path = root.join(relative);
        let text =
            fs::read_to_string(&path).with_context(|| format!("reading {}", path.display()))?;
        for (line, number) in numbered_logical_lines(&text) {
            if line.trim_start().starts_with("//") {
                continue;
            }
            let mut note = |what: &'static str, code: &str| {
                out.push(TestOpening {
                    file: (*relative).to_owned(),
                    line: number,
                    what,
                    code: code.trim().to_owned(),
                })
            };
            if line.contains("mpos.selftest") {
                note("reads a test word off the command line", &line);
            }
            if line.contains("feature = \"selftest\"") && as_attribute(&line).is_none() {
                note("asks the test feature at run time", &line);
            }
            for literal in string_literals(&line) {
                if is_marker_literal(literal) {
                    note("prints an `M*` marker", literal);
                }
            }
        }
    }
    Ok(out)
}

/// Every `"…"` on a line, by the crude rule this file's header argues for: the
/// quotes are matched, not parsed. An escaped quote inside a string can split one
/// literal into two, which costs nothing here - neither half can be `"M`+digit.
fn string_literals(line: &str) -> Vec<&str> {
    let mut out = Vec::new();
    let mut rest = line;
    while let Some(open) = rest.find('"') {
        let after = &rest[open + 1..];
        let Some(close) = after.find('"') else { break };
        out.push(&after[..close]);
        rest = &after[close + 1..];
    }
    out
}

/// Whether `literal` has the milestone markers' shape: `M`, a digit, `_`, then
/// capitals and underscores - `M5_VIRTIO_OK`, `M8_OK`. `MPOS_SWITCH_ROOT_OK` (the
/// init script's own line, which is not the kernel's to police) is not one, and
/// neither is any word a boot line would begin with.
fn is_marker_literal(literal: &str) -> bool {
    let bytes = literal.as_bytes();
    bytes.len() > 3
        && bytes[0] == b'M'
        && bytes[1].is_ascii_digit()
        && bytes[2] == b'_'
        && bytes[3..]
            .iter()
            .all(|b| b.is_ascii_uppercase() || *b == b'_')
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A workspace of two files: one behind a `target_os = "none"` gate with a
    /// host test in it, one ungated with the same test. The checker has to
    /// report the first and only the first - a checker that cannot tell the two
    /// apart would pass on a tree that has the defect.
    fn scratch_tree(name: &str, gated_cfg: &str, child_cfg: &str) -> PathBuf {
        let dir =
            std::env::temp_dir().join(format!("mpos-xtask-gates-{name}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(dir.join("src/gated")).unwrap();
        fs::write(
            dir.join("src/lib.rs"),
            format!("{gated_cfg}\npub mod gated;\npub mod open;\n"),
        )
        .unwrap();
        fs::write(
            dir.join("src/gated/mod.rs"),
            format!("pub mod inner;\n\n{child_cfg}\nmod tests {{}}\n"),
        )
        .unwrap();
        fs::write(dir.join("src/gated/inner.rs"), "pub fn f() {}\n").unwrap();
        fs::write(dir.join("src/open.rs"), "#[cfg(test)]\nmod tests {}\n").unwrap();
        dir
    }

    #[test]
    fn a_host_test_behind_a_machine_gate_is_reported() {
        let dir = scratch_tree(
            "gated",
            "#[cfg(target_os = \"none\")]",
            "#[cfg(all(test, not(target_os = \"none\")))]",
        );
        let found = dead_host_tests(&dir).unwrap();
        assert_eq!(
            found.len(),
            1,
            "expected exactly the gated file's test: {found:?}"
        );
        assert!(found[0].file.ends_with("src/gated/mod.rs"), "{found:?}");
        assert_eq!(found[0].gated_by, "crate::gated");
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_test_in_an_ungated_file_is_left_alone() {
        let dir = scratch_tree(
            "open",
            "#[cfg(target_os = \"none\")]",
            "#[cfg(all(test, not(target_os = \"none\")))]",
        );
        // The ungated sibling carries the same annotation and must not be
        // reported: only the machine-gated one is dead.
        let found = dead_host_tests(&dir).unwrap();
        assert!(
            !found.iter().any(|d| d.file.ends_with("src/open.rs")),
            "an ungated file's test is not dead: {found:?}"
        );
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_gate_that_names_the_host_by_way_of_test_is_not_machine_only() {
        // The boot handoff's own gate: `all(any(target_os = "none", test), …)`
        // is compiled for the host, so its tests are alive.
        let dir = scratch_tree(
            "boot",
            "#[cfg(all(any(target_os = \"none\", test), target_arch = \"x86_64\"))]",
            "#[cfg(test)]",
        );
        let found = dead_host_tests(&dir).unwrap();
        assert!(found.is_empty(), "{found:?}");
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn the_tree_has_no_host_test_behind_a_machine_gate() {
        let root = crate::utils::project_root().expect("the workspace root");
        let dead = dead_host_tests(&root).expect("the module walk");
        assert!(
            dead.is_empty(),
            "a `#[cfg(test)]` module the host never compiles: {dead:#?}\n\
             Either host-compile the file, or move the pins to a program that runs \
             (NOTES.md §11.2 Step F)."
        );
    }

    /// The real tree's inventory holds the invariant its document states.
    ///
    /// The fixture test above proves the checker can *see* drift; this one is
    /// the claim about this repository, and it is the one that would have
    /// reddened on 2026-11-12 (three arms without rows, two rows without arms).
    /// Both are needed and neither substitutes for the other: a checker that
    /// only ever runs on a synthetic tree can agree with itself forever.
    #[test]
    fn the_syscall_inventory_covers_every_dispatch_arm() {
        let root = crate::utils::project_root().expect("the workspace root");
        let drift = syscall_inventory(&root).expect("the inventory read");
        assert!(
            drift.is_empty(),
            "the dispatch and docs/uapi/01-syscall-table.md disagree: {drift:#?}\n\
             A served call without a §1.0 row is the review finding that document \
             exists to make (docs/uapi/index.md)."
        );
    }

    /// The boot's own code, with every listed file present and empty, so a test
    /// can give one of them the shape it is about.
    fn scratch_boot_tree(name: &str) -> PathBuf {
        let dir =
            std::env::temp_dir().join(format!("mpos-xtask-boot-{name}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        for file in BOOT_CODE {
            let path = dir.join(file);
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            fs::write(&path, "fn f() {}\n").unwrap();
        }
        dir
    }

    /// All three shapes are reported, which is the half that keeps the gate from
    /// agreeing with itself: a checker that cannot tell an opening from ordinary
    /// code would pass on a tree that has one.
    #[test]
    fn every_shape_of_test_opening_is_reported() {
        let dir = scratch_boot_tree("shapes");
        fs::write(
            dir.join("src/board/flow.rs"),
            "fn f() {\n\
             \x20   let word = \"mpos.selftest\";\n\
             \x20   let testing = cfg!(feature = \"selftest\");\n\
             \x20   println!(\"M8_OK\");\n\
             }\n",
        )
        .unwrap();
        let found = test_openings(&dir).unwrap();
        assert_eq!(found.len(), 3, "{found:#?}");
        let _ = fs::remove_dir_all(&dir);
    }

    /// A comment may name all three, and the tree's own comments do - they are
    /// the record of what the kernel stopped doing. Prose is not an opening: a
    /// gate that fired on it would be switched off within a week.
    #[test]
    fn a_comment_that_names_the_vocabulary_is_not_an_opening() {
        let dir = scratch_boot_tree("prose");
        fs::write(
            dir.join("src/board/suites.rs"),
            "// M8_OK used to be printed here, and `mpos.selftest` was read here.\n\
             //! Not gated on `feature = \"selftest\"` any more.\n\
             fn f() {}\n",
        )
        .unwrap();
        let found = test_openings(&dir).unwrap();
        assert!(found.is_empty(), "{found:#?}");
        let _ = fs::remove_dir_all(&dir);
    }

    /// The vocabulary's shape, and the one line that only looks like it: the
    /// initramfs script's own `MPOS_SWITCH_ROOT_OK` is not the kernel's.
    #[test]
    fn only_the_marker_shape_counts() {
        assert!(is_marker_literal("M5_VIRTIO_OK"));
        assert!(is_marker_literal("M8_OK"));
        assert!(!is_marker_literal("MPOS_SWITCH_ROOT_OK"));
        assert!(!is_marker_literal("M5_"));
        assert!(!is_marker_literal("M5_virtio"));
        assert!(!is_marker_literal("virtio-gpu: /dev/fb0 is driven at"));
    }

    #[test]
    fn the_boot_has_no_test_opening() {
        let root = crate::utils::project_root().expect("the workspace root");
        let openings = test_openings(&root).expect("the boot code walk");
        assert!(
            openings.is_empty(),
            "a test opening in the boot's own code: {openings:#?}\n\
             The boot is told what to build by the build rather than by a word or \
             a run-time check (NOTES.md §15.19), and its log speaks in sentences \
             rather than `M*` markers (§15.24)."
        );
    }

    /// The inventory check finds both directions of drift, and only drift.
    ///
    /// Built as a two-file tree so the checker is exercised on a shape that
    /// *has* the defect - the point this file's header makes about the
    /// `RNDADDENTROPY` constant: a checker that cannot tell a correct tree from
    /// a broken one agrees with itself and pins nothing. The fixture carries one
    /// arm with no row and one row with no arm, and the check must report
    /// exactly those two.
    #[test]
    fn inventory_drift_is_reported_in_both_directions() {
        let dir = std::env::temp_dir().join(format!("mpos-xtask-inventory-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(dir.join("docs/uapi")).unwrap();
        fs::create_dir_all(dir.join("src/syscall/linux")).unwrap();
        fs::write(
            dir.join("src/syscall/linux/mod.rs"),
            "match nr {\n    nr::READ => 1,\n    nr::WRITE => 2,\n    nr::GHOST => 3,\n}\n",
        )
        .unwrap();
        fs::write(
            dir.join("docs/uapi/01-syscall-table.md"),
            "### 1.0 Every served call\n\n| Syscall | Nr |\n|---|---|\n| `read` | 0 |\n| `write` | 1 |\n| `phantom` | 9 |\n\n### 1.1 Refused\n\n| `ignored` | 9 |\n",
        )
        .unwrap();
        let drift = syscall_inventory(&dir).unwrap();
        let said: Vec<&str> = drift.iter().map(|d| d.what.as_str()).collect();
        assert!(
            said.iter()
                .any(|w| w.contains("`ghost`") && w.contains("no §1.0 row")),
            "an arm with no row must be reported: {said:?}"
        );
        assert!(
            said.iter()
                .any(|w| w.contains("`phantom`") && w.contains("no dispatch arm")),
            "a row with no arm must be reported: {said:?}"
        );
        // §1.1's rows are not this count, and neither is a matched correct pair.
        assert!(!said.iter().any(|w| w.contains("`ignored`")), "{said:?}");
        assert!(!said.iter().any(|w| w.contains("`read`")), "{said:?}");
        assert_eq!(drift.len(), 2, "exactly the two defects: {said:?}");
    }

    /// A fuzz workspace where one target file is undeclared and one declaration
    /// names a file that is not there.
    fn scratch_fuzz_tree(name: &str) -> PathBuf {
        let dir =
            std::env::temp_dir().join(format!("mpos-xtask-fuzz-{name}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(dir.join("fuzz/fuzz_targets")).unwrap();
        fs::write(
            dir.join("fuzz/Cargo.toml"),
            "[workspace]\n\n\
             [[bin]]\nname = \"built\"\npath = \"fuzz_targets/built.rs\"\n\n\
             [[bin]]\nname = \"ghost\"\npath = \"fuzz_targets/ghost.rs\"\n",
        )
        .unwrap();
        fs::write(dir.join("fuzz/fuzz_targets/built.rs"), "fn main() {}\n").unwrap();
        // Declared and present: the pair that must not be reported.
        // Neither declared nor present-but-shared: `support` is a module.
        fs::write(dir.join("fuzz/fuzz_targets/support.rs"), "pub fn f() {}\n").unwrap();
        // Present and undeclared: the defect this check exists for.
        fs::write(dir.join("fuzz/fuzz_targets/forgotten.rs"), "fn main() {}\n").unwrap();
        dir
    }

    /// Both directions, and neither of the two shapes that are legitimate: a
    /// check that cannot tell a declared target from a stray file agrees with
    /// itself and pins nothing (this file's header, and 06805ae's lesson).
    #[test]
    fn a_fuzz_target_is_reported_when_it_is_not_declared_and_when_it_is_missing() {
        let dir = scratch_fuzz_tree("both");
        let drift = fuzz_targets_declared(&dir).unwrap();
        let said: Vec<&str> = drift.iter().map(|d| d.what.as_str()).collect();
        assert!(
            said.iter()
                .any(|w| w.contains("forgotten.rs") && w.contains("no `[[bin]]")),
            "an undeclared target file must be reported: {said:?}"
        );
        assert!(
            said.iter()
                .any(|w| w.contains("ghost") && w.contains("does not exist")),
            "a declaration naming no file must be reported: {said:?}"
        );
        // `support` is a module and `built` is a correct pair: neither is drift.
        // (`built` is checked as a path, not as a word: the finding for the
        // undeclared file ends "so it is never built", which contains it.)
        assert!(!said.iter().any(|w| w.contains("support")), "{said:?}");
        assert!(
            !said.iter().any(|w| w.contains("fuzz_targets/built.rs")),
            "{said:?}"
        );
        assert_eq!(drift.len(), 2, "exactly the two defects: {said:?}");
        let _ = fs::remove_dir_all(&dir);
    }

    /// The real tree's fuzz workspace declares every target it holds.
    #[test]
    fn every_fuzz_target_is_declared() {
        let root = crate::utils::project_root().expect("the workspace root");
        let drift = fuzz_targets_declared(&root).expect("the fuzz manifest read");
        assert!(
            drift.is_empty(),
            "the fuzz workspace and its manifest disagree: {drift:#?}\n\
             A `fuzz_targets/*.rs` with no `[[bin]]` is a file cargo never builds \
             - it reads as coverage and is none (AGENTS.md §5's 'a new test \
             program silently never built', in its fuzz shape)."
        );
    }

    /// The instrument's byte scan can tell the two builds apart. A scanner that
    /// answered `None` for both would pass a tree that ships the heartbeat
    /// table - the one thing the check exists to catch - so the loud image here
    /// is a positive control, not a courtesy.
    #[test]
    fn the_instrument_scan_tells_a_silenced_image_from_a_loud_one() {
        let dir = std::env::temp_dir().join(format!(
            "mpos-xtask-gates-instrument-{}",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        let loud = dir.join("loud.elf");
        let silent = dir.join("silent.elf");
        let mut image = b"\x7fELF\x02\x01".to_vec();
        image.extend(b"mpos: heartbeat age=0ms fill-owner=none -- live slots:\n");
        image.extend([0u8; 64]);
        fs::write(&loud, &image).unwrap();
        // An image that carries the *other* `mpos:` lines - a syscall trace, a
        // slot line - and not the instrument's own header.
        fs::write(
            &silent,
            b"\x7fELF\x02\x01mpos: syscall 9 -> ENOSYS\nmpos:   slot 3 pid 4 park 2\n",
        )
        .unwrap();
        assert_eq!(
            hang_instrument_offset(&loud).unwrap(),
            Some(6),
            "the marker starts right after the ELF magic"
        );
        assert_eq!(hang_instrument_offset(&silent).unwrap(), None);
        let _ = fs::remove_dir_all(&dir);
    }
}

// ---------------------------------------------------------------------------
// The uapi inventory's own invariant
// ---------------------------------------------------------------------------

/// One way the syscall inventory and the dispatch disagree.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InventoryDrift {
    /// The section of `docs/uapi/01-syscall-table.md` the row lives in.
    pub section: &'static str,
    /// What is wrong, in the words the gate prints.
    pub what: String,
}

/// Every syscall the dispatch has an arm for must have exactly one row in
/// §1.0 of `docs/uapi/01-syscall-table.md`, and every §1.0 row must name an arm.
///
/// This is the inventory's stated invariant - "what matters is *arms = rows*: a
/// syscall landing without a row here is the review finding" - and until this
/// function existed it was a sentence nobody re-ran. Re-measured 2026-11-12 it
/// was false in **both** directions: three arms had no row (`sync_file_range`,
/// `futex2_wake`, `futex2_wait`) and two rows named numbers that are not
/// syscalls at all (`futex_wake`/`futex_wait` at 454/455 - operation words,
/// listed again correctly under their real names beside them).
///
/// The check is textual and crude for the reason the rest of this file is: it
/// costs a file read, so it can run on every sweep, and a check that is not run
/// is a check that has already failed (the `RNDADDENTROPY` lesson in this file's
/// header - a checker that agrees with itself pins nothing).
///
/// Two exclusions, each stated rather than silent:
/// * a name numbered in the machine tables but deliberately unserved still has
///   its own row, which is why the comparison is against the *dispatch arms*
///   and not against the number tables - a number with a `_ => ENOSYS`
///   fall-through and no row is the finding;
/// * `### 1.1`/`### 1.2` rows are the refusals and the sub-gaps, and they are
///   not part of this count, so only `### 1.0`'s table is read.
pub fn syscall_inventory(root: &Path) -> Result<Vec<InventoryDrift>, String> {
    let doc = root.join("docs/uapi/01-syscall-table.md");
    let dispatch = root.join("src/syscall/linux/mod.rs");
    let text = fs::read_to_string(&doc).map_err(|e| format!("{}: {e}", doc.display()))?;
    let dispatch_text =
        fs::read_to_string(&dispatch).map_err(|e| format!("{}: {e}", dispatch.display()))?;

    // The arms: every `nr::NAME` the dispatch matches on.
    let mut arms: HashSet<String> = HashSet::new();
    for line in dispatch_text.lines() {
        let mut rest = line;
        while let Some(at) = rest.find("nr::") {
            rest = &rest[at + 4..];
            let name: String = rest
                .chars()
                .take_while(|c| c.is_ascii_uppercase() || c.is_ascii_digit() || *c == '_')
                .collect();
            if !name.is_empty() {
                arms.insert(name.to_ascii_lowercase());
            }
        }
    }

    // §1.0's rows only: the section runs from its heading to the next one.
    let mut rows: HashSet<String> = HashSet::new();
    let mut in_section = false;
    for line in text.lines() {
        if line.starts_with("### ") || line.starts_with("## ") {
            in_section = line.trim_start_matches('#').trim_start().starts_with("1.0");
            continue;
        }
        if !in_section {
            continue;
        }
        let Some(rest) = line.strip_prefix("| `") else {
            continue;
        };
        let name: String = rest.chars().take_while(|c| *c != '`').collect();
        if !name.is_empty()
            && name
                .chars()
                .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '_')
        {
            rows.insert(name);
        }
    }

    let mut drift = Vec::new();
    for arm in arms.difference(&rows) {
        drift.push(InventoryDrift {
            section: "1.0",
            what: format!("`{arm}` has a dispatch arm but no §1.0 row"),
        });
    }
    for row in rows.difference(&arms) {
        drift.push(InventoryDrift {
            section: "1.0",
            what: format!("`{row}` has a §1.0 row but no dispatch arm"),
        });
    }
    drift.sort_by(|a, b| a.what.cmp(&b.what));
    Ok(drift)
}

// ---------------------------------------------------------------------------
// The fuzz workspace's own bookkeeping
// ---------------------------------------------------------------------------

/// One way the fuzz workspace and its manifest disagree.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FuzzDrift {
    /// What is wrong, in the words the gate prints.
    pub what: String,
}

/// The module `fuzz/fuzz_targets/` holds that is not a fuzzing target: the
/// harness the targets `mod support;` for the in-memory disk and the byte
/// readers. It has no `[[bin]]` because it is not a program.
const FUZZ_SHARED_MODULE: &str = "support";

/// Every file in `fuzz/fuzz_targets/` but the shared module must be declared as
/// a `[[bin]]`, and every declared `[[bin]]` must name a file that exists.
///
/// This is `AGENTS.md` §5's trap in its fuzz shape: "a new test program
/// silently never built". A fuzz target is a `[[bin]]` — cargo builds targets,
/// not files — so a `fuzz_targets/foo.rs` with no `[[bin]]` block is a file
/// that looks like coverage, compiles never, and is invisible to every check
/// that asks cargo what it built. The converse is the same defect from the
/// other side: a `[[bin]]` whose `path` names nothing stops the whole
/// workspace building, and the message a reader gets names the path rather
/// than the shape.
///
/// Cheap by construction — two directory walks and a line scan of one TOML —
/// so it runs beside the sweeps rather than on request. The build half (do the
/// declared targets *compile*) cannot be this function: it spawns cargo, and
/// lives in `selftest` with the other invocations.
pub fn fuzz_targets_declared(root: &Path) -> Result<Vec<FuzzDrift>, String> {
    let dir = root.join("fuzz");
    let manifest = dir.join("Cargo.toml");
    let toml = fs::read_to_string(&manifest).map_err(|e| format!("{}: {e}", manifest.display()))?;

    // The declared targets, from their `path = "fuzz_targets/<name>.rs"` lines
    // rather than from `name = ...`: the path is what cargo actually builds,
    // and a block whose two halves disagree is itself a defect this should see.
    let mut declared: Vec<String> = Vec::new();
    for line in toml.lines() {
        let Some(rest) = line.trim().strip_prefix("path = \"fuzz_targets/") else {
            continue;
        };
        let Some(name) = rest.strip_suffix(".rs\"") else {
            continue;
        };
        declared.push(name.to_string());
    }

    let entries = fs::read_dir(dir.join("fuzz_targets"))
        .map_err(|e| format!("{}: {e}", dir.join("fuzz_targets").display()))?;
    let mut files: Vec<String> = Vec::new();
    for entry in entries {
        let entry = entry.map_err(|e| format!("a fuzz_targets entry: {e}"))?;
        let path = entry.path();
        if path.extension().and_then(|e| e.to_str()) != Some("rs") {
            continue;
        }
        let Some(stem) = path.file_stem().and_then(|s| s.to_str()) else {
            continue;
        };
        if stem != FUZZ_SHARED_MODULE {
            files.push(stem.to_string());
        }
    }

    let declared_set: HashSet<&String> = declared.iter().collect();
    let file_set: HashSet<&String> = files.iter().collect();

    let mut drift = Vec::new();
    for file in &file_set {
        if !declared_set.contains(file) {
            drift.push(FuzzDrift {
                what: format!("fuzz_targets/{file}.rs has no `[[bin]]`, so it is never built"),
            });
        }
    }
    for name in &declared_set {
        if !file_set.contains(name) {
            drift.push(FuzzDrift {
                what: format!(
                    "`[[bin]] {name}` names fuzz_targets/{name}.rs, which does not exist"
                ),
            });
        }
    }
    drift.sort_by(|a, b| a.what.cmp(&b.what));
    Ok(drift)
}

/// What the boot-hang instrument writes, and the bytes that say whether a built
/// image carries it.
///
/// `src/sched/runtime/task.rs`'s `heartbeat` prints a table of every task slot
/// every five seconds. It is a build switch now (`Cargo.toml`'s `heartbeat`
/// feature; `docs/notes/` §7 R.9 says why a switch rather than a cleverer
/// condition inside it), and the property an ordinary build has to have is
/// *silence* - which no test on a booted machine can observe, because "these
/// lines did not appear" is not a claim a log can make. So the gate reads the
/// artifact: a kernel the sweep is about to boot must not contain this string.
///
/// Measured, so that this is a reading of the build rather than of the
/// optimiser's mood: the guarding `cfg!` drops the format string from both a
/// debug and an `-O` build of the same shape (the cfgstr.rs probe), and
/// the two real artifacts differ by exactly it - the same kernel built with
/// `--features heartbeat` carries `mpos: heartbeat`, the ordinary build carries
/// none of it (the mpos-heartbeat.elf probe against
/// `target/x86_64-unknown-none/debug/mpos`).
pub const HANG_INSTRUMENT_MARKER: &[u8] = b"mpos: heartbeat";

/// Where [`HANG_INSTRUMENT_MARKER`] first appears in a kernel image, or `None`
/// for an image that does not carry the instrument.
pub fn hang_instrument_offset(image: &Path) -> Result<Option<usize>, String> {
    let bytes = fs::read(image).map_err(|e| format!("{}: {e}", image.display()))?;
    Ok(bytes
        .windows(HANG_INSTRUMENT_MARKER.len())
        .position(|window| window == HANG_INSTRUMENT_MARKER))
}

/// A citation in source or notes that points into a directory git does not
/// carry, so the file it names cannot be read on any machine but the one that
/// wrote it - and, after a `cargo xtask clean`, not even there.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DanglingCitation {
    /// The file the citation is in, relative to the workspace root.
    pub file: String,
    /// 1-based line.
    pub line: usize,
    /// The path text that dangles, e.g. a probe under a scratch directory.
    pub cited: String,
}

/// The paths a citation must not name: the directories where a session kept its
/// throwaway probes. All three are gitignored, none is reproduced by a build,
/// and `build/scratch` was empty when this gate was written while 947 citations
/// named it.
///
/// Deliberately **not** on this list, because they are not dangling:
/// `build/serial.log`, `build/mpos-uefi-*.img`, `build/gate-*.log` and
/// `build/<crate>-<hash>/out` are build *output* - a run or a `cargo build`
/// writes them again, so a citation to one names something a reader can have.
/// The distinction the gate draws is "the file existed once, on one machine"
/// against "the file is what a command here produces", and only the first is a
/// defect. `docs/notes/probes/` is where the first kind is *kept* now.
const UNCARRIED: [&str; 5] = [
    "build/scratch/",
    "build/imgcmd/",
    "build/bench/",
    ".workbuddy/",
    ".qoder/",
];

/// Every citation that points into a directory the repository does not carry.
///
/// Why this is a gate rather than a style note: a citation is the *evidence* a
/// measurement's claim rests on, and the repository had 613 distinct probe
/// paths cited from `src/`, `arch/`, `crates/`, `xtask/` and `user/` while
/// **430 of them no longer existed on any disk** - `build/scratch/` was empty
/// and 947 citations named it. A comment saying "measured, see
/// a `build/scratch` path" is not a pointer, it is a sentence that reads like
/// one; the reader cannot tell it from a real citation, which is worse than no
/// citation at all.
///
/// The repair has two shapes and this gate accepts both: a probe that still
/// measures something lands in `docs/notes/probes/` and is cited there, and a
/// probe whose number is already in a `§N.M` section is cited by that section
/// (the section is the stable name; a filename is not). What it refuses is the
/// third shape, a path under a directory that will not exist tomorrow.
///
/// The scan is textual on purpose - it runs on every `cargo xtask test`, and a
/// resolver would have to guess what a relative path is relative to. Shell
/// transcripts inside fenced code blocks in `docs/` are *records of what was
/// run*, not citations, and are skipped: `docs/notes/`'s case studies quote the
/// commands that produced their numbers, and rewriting those would be forging
/// the record.
pub fn dangling_citations(root: &Path) -> Result<Vec<DanglingCitation>> {
    let mut out = Vec::new();
    for dir in ["src", "arch", "crates", "boot", "xtask", "user"] {
        visit_sources(&root.join(dir), root, &mut out)?;
    }
    visit_docs(&root.join("docs"), root, &mut out)?;
    out.sort_by(|a, b| (&a.file, a.line).cmp(&(&b.file, b.line)));
    Ok(out)
}

fn visit_sources(dir: &Path, root: &Path, out: &mut Vec<DanglingCitation>) -> Result<()> {
    let entries = match fs::read_dir(dir) {
        Ok(e) => e,
        Err(_) => return Ok(()), // a member crate that is not present
    };
    for entry in entries {
        let path = entry?.path();
        if path.is_dir() {
            visit_sources(&path, root, out)?;
            continue;
        }
        if path.extension().and_then(|e| e.to_str()) != Some("rs") {
            continue;
        }
        let text = fs::read_to_string(&path)?;
        let rel = relative(&path, root);
        // `xtask/src/prune.rs` is *about* the directories this gate refuses:
        // its job is to delete them, so naming them is its contract rather
        // than a citation. The exemption is by file and not by pattern, so it
        // cannot wave through a citation that merely looks similar.
        if rel.ends_with("xtask/src/prune.rs") {
            continue;
        }
        // The gate's own two files *document the rule*, so they quote the
        // defect it refuses. Exempt by name like `prune.rs`, for the same
        // reason: naming the directory is the contract, not a citation.
        if rel.ends_with("xtask/src/gates.rs") || rel.ends_with("xtask/src/selftest.rs") {
            continue;
        }
        for (i, line) in text.lines().enumerate() {
            // only a comment line can carry a citation in source
            let t = line.trim_start();
            if !(t.starts_with("//") || t.starts_with("/*") || t.starts_with('*')) {
                continue;
            }
            for cited in cited_paths(line) {
                out.push(DanglingCitation {
                    file: rel.clone(),
                    line: i + 1,
                    cited,
                });
            }
        }
    }
    Ok(())
}

fn visit_docs(dir: &Path, root: &Path, out: &mut Vec<DanglingCitation>) -> Result<()> {
    let entries = match fs::read_dir(dir) {
        Ok(e) => e,
        Err(_) => return Ok(()),
    };
    for entry in entries {
        let path = entry?.path();
        if path.is_dir() {
            // the probe corpus is where these files are *kept*, not cited
            if path.file_name().and_then(|n| n.to_str()) != Some("probes") {
                visit_docs(&path, root, out)?;
            }
            continue;
        }
        if path.extension().and_then(|e| e.to_str()) != Some("md") {
            continue;
        }
        let text = fs::read_to_string(&path)?;
        let rel = relative(&path, root);
        let mut fenced = false;
        for (i, line) in text.lines().enumerate() {
            if line.trim_start().starts_with("```") {
                fenced = !fenced;
                continue;
            }
            if fenced {
                continue; // a remembered command, not a citation
            }
            for cited in cited_paths(line) {
                out.push(DanglingCitation {
                    file: rel.clone(),
                    line: i + 1,
                    cited,
                });
            }
        }
    }
    Ok(())
}

/// The uncarried paths a line cites, in either citation shape: a backticked
/// path, or a bare one at a word start (the notes write both).
fn cited_paths(line: &str) -> Vec<String> {
    let mut found = Vec::new();
    for dir in UNCARRIED {
        let mut from = 0;
        while let Some(at) = line[from..].find(dir) {
            let start = from + at;
            // a citation starts a word: `build/`, not `mybuild/`
            let boundary = start == 0
                || !line[..start]
                    .chars()
                    .next_back()
                    .is_some_and(|c| c.is_alphanumeric() || c == '_' || c == '/' || c == '.');
            if !boundary {
                from = start + dir.len();
                continue;
            }
            let rest = &line[start..];
            let len = rest
                .find(|c: char| c.is_whitespace() || matches!(c, '`' | ')' | ',' | ';' | ':'))
                .unwrap_or(rest.len());
            found.push(rest[..len].trim_end_matches(['.', ',', ';']).to_string());
            from = start + len.max(dir.len());
        }
    }
    found
}

fn relative(path: &Path, root: &Path) -> String {
    path.strip_prefix(root)
        .unwrap_or(path)
        .to_string_lossy()
        .into_owned()
}

#[cfg(test)]
mod citation_tests {
    use super::*;
    use std::fs;

    fn tree(files: &[(&str, &str)]) -> std::path::PathBuf {
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .subsec_nanos();
        let dir = std::env::temp_dir().join(format!("mpos-cite-{nanos}"));
        fs::create_dir_all(dir.join("src")).unwrap();
        fs::create_dir_all(dir.join("docs")).unwrap();
        for (path, body) in files {
            let full = dir.join(path);
            fs::create_dir_all(full.parent().unwrap()).unwrap();
            fs::write(full, body).unwrap();
        }
        dir
    }

    #[test]
    fn a_source_comment_citing_a_gitignored_dir_is_reported() {
        let dir = tree(&[(
            "src/a.rs",
            "/// measured (`build/scratch/bus/g.c`), Linux agrees.\nfn f() {}\n",
        )]);
        let found = dangling_citations(&dir).unwrap();
        assert_eq!(found.len(), 1, "{found:#?}");
        assert_eq!(found[0].file, "src/a.rs");
        assert_eq!(found[0].line, 1);
        assert!(found[0].cited.contains("build/scratch"), "{found:#?}");
    }

    /// The other half of the pin, and the one that matters: the gate must be
    /// silent on the shapes the repair left behind. A probe kept in the corpus
    /// and a `§N.M` pointer are both citations a reader can follow, so a gate
    /// that fired on those would be unusable and would be switched off - which
    /// is how a check stops being one.
    #[test]
    fn kept_probes_sections_and_code_are_not_reported() {
        let dir = tree(&[
            (
                "src/a.rs",
                "/// measured (`docs/notes/probes/g.c`), and in `docs/notes/` \u{a7}3.41.\n\
                 /// the identifier build_scratch is not a citation either.\n\
                 fn f() { let p = \"build/scratch/x.c\"; }\n",
            ),
            (
                "docs/notes/01.md",
                "A citation to `build/scratch/old.c` in prose is reported.\n\
                 ```\n\
                 $ build/scratch/oom/oom\n\
                 ```\n",
            ),
        ]);
        let found = dangling_citations(&dir).unwrap();
        let files: Vec<&str> = found.iter().map(|c| c.file.as_str()).collect();
        assert_eq!(files, ["docs/notes/01.md"], "got {found:#?}");
        assert_eq!(found[0].line, 1);
    }

    /// A path is cited from many places in one file; each site is its own
    /// finding, because fixing one and not the others is the shape that leaves
    /// half a rule uncited.
    #[test]
    fn every_citing_site_is_reported() {
        let dir = tree(&[(
            "src/b.rs",
            "// a\n// `.workbuddy/probe_x.c`\n// b\n// `.workbuddy/probe_x.c`\n",
        )]);
        let found = dangling_citations(&dir).unwrap();
        assert_eq!(found.len(), 2);
        assert_eq!(found[0].line, 2);
        assert_eq!(found[1].line, 4);
    }
}

/// A row of `docs/BUGS.md` as the gate reads it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BugRow {
    /// `BUG-NNN`; the durable pointer a commit and a comment may name.
    pub id: String,
    /// 1-based line of the row in `docs/BUGS.md`.
    pub line: usize,
}

/// The one defect statement the registry made that its anchor no longer carries.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StaleAnchor {
    pub id: String,
    /// The file the row pointed at.
    pub file: String,
    /// Kept for the report's shape; anchors are phrases now, not positions.
    pub line: usize,
    /// The reason it no longer holds: the file is gone, the line is past the
    /// end, or the words moved away from it.
    pub why: String,
}

/// One bug the registry lists without an anchor its own text supports.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UnanchoredBug {
    pub id: String,
    pub line: usize,
    pub why: String,
}

/// `docs/BUGS.md` is the **one** place a bug is looked up: `docs/ROADMAP.md`
/// says what the kernel is, and this file says what is broken in it.
///
/// Why a gate rather than a convention: the tree carried 76 open-defect markers
/// spread over 43 files before this file existed, and a reader asking "what bugs
/// are left" had to grep for them, which finds neither the ones already fixed
/// nor the ones whose statement is in a note. A registry is only worth reading
/// while its rows are *true*, and the half that ages is the anchor: a `file:line`
/// stops naming the defect the moment a line above it is inserted, and a stale
/// anchor is worse than no anchor because it reads like evidence.
///
/// Four invariants, each its own failure:
///
/// - an **ID appears once** across the whole file (a duplicate is two rows that
///   will diverge, and a commit message naming `BUG-004` then means whichever
///   row a grep finds first);
/// - an **open row** (one not in the `Fixed` section) carries a
///   `file:'a phrase'` anchor, that file exists, and it still contains the
///   phrase - so an anchor whose sentence the code no longer says is caught
///   rather than silently pointing at unrelated code. A phrase survives an edit
///   that moves its line; the line number it used to carry did not;
/// - every row is in one of the four order buckets, so nothing is listed
///   without a decision about when.
pub fn bug_registry(root: &Path) -> Result<(Vec<UnanchoredBug>, Vec<StaleAnchor>, Vec<BugRow>)> {
    let path = root.join("docs/BUGS.md");
    let text = fs::read_to_string(&path).with_context(|| format!("read {}", path.display()))?;
    let mut unanchored = Vec::new();
    let mut stale = Vec::new();
    let mut rows = Vec::new();
    let mut seen: HashSet<String> = HashSet::new();
    let mut in_fixed = false;
    // A table's own header decides whether its rows are bug rows at all: the
    // decision table (`| ID | The decision | Why |`) lists choices, not
    // defects, so its rows carry no anchor and are not judged by this gate.
    let mut anchored_table = false;
    // The row shape is the markdown table the file uses: `| \`BUG-NNN\` | what | ...`.
    for (i, line) in text.lines().enumerate() {
        let n = i + 1;
        if line.starts_with("## ") {
            in_fixed = line.contains("Fixed");
            continue;
        }
        if line.starts_with("| ID |") {
            anchored_table = line.contains("Anchor");
            continue;
        }
        let Some(rest) = line.strip_prefix("| `BUG-") else {
            continue;
        };
        // `BUG-NNN` | what is broken | evidence | order | anchor |
        let Some(id_end) = rest.find('`') else {
            continue;
        };
        let id = format!("BUG-{}", &rest[..id_end]);
        if !seen.insert(id.clone()) {
            unanchored.push(UnanchoredBug {
                id,
                line: n,
                why: "the ID appears twice; an ID is a unique pointer".to_string(),
            });
            continue;
        }
        rows.push(BugRow {
            id: id.clone(),
            line: n,
        });
        // `rest` starts right after the opening backtick: the first segment is
        // the seal's tail, so the cell list begins one past it.
        let cells: Vec<String> = rest[id_end + 1..]
            .split('|')
            .map(|c| c.trim().to_string())
            .collect();
        // A row ends with `|`, so the split leaves a trailing empty segment:
        // drop both ends and what is left is the table's five cells.
        let mut cells = &cells[1..];
        if cells.last().is_some_and(|c| c.is_empty()) {
            cells = &cells[..cells.len() - 1];
        }
        if in_fixed || !anchored_table {
            continue;
        }
        // The anchor is the **last** cell of the row, by the table's own shape
        // (`| ID | what | evidence | order | anchor |`). Searching the cells for
        // anything colon-bearing picks the evidence column, which names a
        // `docs/notes/` path and parses as a line number nowhere.
        let anchor = cells.last().cloned().unwrap_or_default();
        // Strip the **outer** code span only: the phrase itself may contain a
        // backtick (`u_hwdebug_state`, `/sys/class/drm`), and a blanket
        // replace would search for a phrase the file never had.
        let at = anchor.trim().trim_matches('`').trim().to_string();
        // Two legitimate non-anchored rows: one whose only evidence is this
        // file's own text, and an empty cell (the decision table, which the
        // header check above already keeps out).
        if at.starts_with("docs/BUGS.md") || at.is_empty() {
            continue;
        }
        // The anchor is **`file:'a phrase'`**, not `file:line`. A line number
        // is a number that ages: adding forty lines to `task.rs` for the
        // robust-list walk moved two anchors here twice in one session, and
        // every such slide blocked a measurement run. A phrase has no
        // position, so it cannot slide - and "does the file still say the
        // thing the row says" is the question the gate was always trying to
        // ask.
        // `file:'a phrase'`: split on the **first** colon, because the phrase
        // may itself contain one (`SNDCTL_DSP_STEREO: ...`).
        let Some((file, phrase)) = at.split_once(':') else {
            unanchored.push(UnanchoredBug {
                id,
                line: n,
                why: format!("`{at}` is not a `file:a phrase` anchor"),
            });
            continue;
        };
        let phrase = phrase.trim().trim_matches('\'').trim();
        if phrase.is_empty() {
            unanchored.push(UnanchoredBug {
                id,
                line: n,
                why: "the anchor names a file but no phrase".to_string(),
            });
            continue;
        }
        let target = root.join(file);
        let Ok(text) = fs::read_to_string(&target) else {
            stale.push(StaleAnchor {
                id,
                file: file.to_string(),
                line: 0,
                why: "the file is gone".to_string(),
            });
            continue;
        };
        if !text.contains(phrase) {
            stale.push(StaleAnchor {
                id,
                file: file.to_string(),
                line: 0,
                why: format!("`{phrase}` is not in the file"),
            });
        }
    }
    Ok((unanchored, stale, rows))
}

/// One documentation file and how long it has grown.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DocBudget {
    /// The file, relative to the workspace root.
    pub file: String,
    /// Its line count now.
    pub lines: usize,
    /// The ceiling it is over.
    pub ceiling: usize,
    /// Its byte count now, which is the half a line ceiling cannot see: a
    /// table row is one line however many kilobytes its paragraph holds.
    pub bytes: usize,
    /// The byte ceiling it is over; `None` when only the line count is.
    pub byte_ceiling: Option<usize>,
}

/// The documentation budget: a ceiling on `docs/` and on any single file in it.
///
/// Why a gate rather than a rule in AGENTS.md: the notes are the project's
/// evidence library, and evidence accumulates. Measured before this existed -
/// `docs/notes/` grew 3.0 MiB -> 3.9 MiB across 400 commits, about 2 KiB a
/// commit, with no ceiling anywhere and nothing that would ever notice. A
/// document library that only grows stops being read, and a library nobody
/// reads is where a rule goes to be forgotten.
///
/// A ceiling alone would be a stop sign in front of a working practice, so the
/// number is set where the tree already is plus a margin that fits several
/// sessions, and the gate's message says what to do when it is hit. Three
/// answers are honest and the message names them:
///
/// 1. **Cut**, because the section says the same thing twice or records a
///    measurement the code no longer has;
/// 2. **Archive**, by moving a superseded section into
///    `docs/notes/archive/`, which is out of the library's count - a record
///    kept, a reader not made to walk it;
/// 3. **Split** a file that has outgrown a phase, into `NN-name-<topic>.md`
///    under the same `§N` prefix, which `docs/notes/index.md` already routes.
///
/// The total and the per-file ceiling are both checked because they fail
/// differently: a total that creeps is 40 files getting slightly longer, and a
/// file that creeps is one section being appended to forever
/// (`06-process-management.md` was 19,585 lines when this was written).
pub fn doc_budget(root: &Path) -> Result<Vec<DocBudget>> {
    let mut out = Vec::new();
    let mut total = 0usize;
    let mut total_bytes = 0usize;
    let docs = root.join("docs");
    if docs.exists() {
        doc_walk(&docs, root, &mut out, &mut (total, total_bytes))?;
    }
    let agents = root.join("AGENTS.md");
    if agents.exists() {
        let (lines, bytes) = doc_count(&agents, root, &mut out)?;
        total += lines;
        total_bytes += bytes;
    }
    // The roadmap's own ceiling, for the file whose narrative half was moved
    // out: `BUGS.md` must not become the place measurements are re-argued, and
    // `ROADMAP.md` must not grow its item log back.
    let roadmap = root.join("docs/ROADMAP.md");
    if let Ok(text) = fs::read_to_string(&roadmap) {
        let bytes = text.len();
        if bytes > DOC_ROADMAP_BYTES_CEILING {
            out.push(DocBudget {
                file: "docs/ROADMAP.md".to_string(),
                lines: text.lines().count(),
                ceiling: 0,
                bytes,
                byte_ceiling: Some(DOC_ROADMAP_BYTES_CEILING),
            });
        }
    }
    if total > DOC_TOTAL_CEILING || total_bytes > DOC_TOTAL_BYTES_CEILING {
        out.push(DocBudget {
            file: "docs/ (total)".to_string(),
            lines: total,
            ceiling: DOC_TOTAL_CEILING,
            bytes: total_bytes,
            byte_ceiling: (total_bytes > DOC_TOTAL_BYTES_CEILING)
                .then_some(DOC_TOTAL_BYTES_CEILING),
        });
    }
    out.sort_by(|a, b| a.file.cmp(&b.file));
    Ok(out)
}

fn doc_count(path: &Path, root: &Path, out: &mut Vec<DocBudget>) -> Result<(usize, usize)> {
    let text = fs::read_to_string(path)?;
    let lines = text.lines().count();
    let bytes = text.len();
    if lines > DOC_FILE_CEILING || bytes > DOC_FILE_BYTES_CEILING {
        out.push(DocBudget {
            file: relative(path, root),
            lines,
            ceiling: DOC_FILE_CEILING,
            bytes,
            byte_ceiling: (bytes > DOC_FILE_BYTES_CEILING).then_some(DOC_FILE_BYTES_CEILING),
        });
    }
    Ok((lines, bytes))
}

fn doc_walk(
    dir: &Path,
    root: &Path,
    out: &mut Vec<DocBudget>,
    totals: &mut (usize, usize),
) -> Result<()> {
    for entry in fs::read_dir(dir)? {
        let path = entry?.path();
        if path.is_dir() {
            // `archive/` is the record a reader is not asked to walk, and
            // `probes/` is source rather than prose: neither is prose the
            // library has to carry.
            let name = path.file_name().and_then(|n| n.to_str()).unwrap_or("");
            if name != "archive" && name != "probes" {
                doc_walk(&path, root, out, totals)?;
            }
            continue;
        }
        if path.extension().and_then(|e| e.to_str()) != Some("md") {
            continue;
        }
        let (lines, bytes) = doc_count(&path, root, out)?;
        totals.0 += lines;
        totals.1 += bytes;
    }
    Ok(())
}

/// A caller obligation a comment states instead of the code enforcing it.
pub struct CallerObligation {
    pub file: String,
    pub line: usize,
    pub text: String,
}

/// The phrases that make a comment an obligation on its caller rather than a
/// description of behaviour. Kept deliberately narrow: "must not fold" is a
/// statement about what the code does, while "the caller must" is a rule the
/// compiler cannot see - and a rule the compiler cannot see is one a reader
/// has to remember.
const OBLIGATION_PHRASES: &[&str] = &[
    "the caller must",
    "The caller must",
    "every caller must",
    "Every caller must",
    "callers must",
    "Callers must",
    "not reentrant",
    "Never call it",
    "never call it",
];

/// Count the comments that tell a caller what to do.
///
/// This is the ratchet behind the 2026-12-05 round that turned four such
/// sentences into types: `ap_entry` became private behind
/// `ap_entry_address()`, an inline directory insert answers `FitIn` instead of
/// a `bool` a reader had to decode, an inotify test's lock is a token
/// `instance` requires, and a cursor command's ordering is stated as the
/// structural guarantee it already was. The count only goes down: a new
/// obligation must be enforced by the code and pinned by a test, or the
/// ceiling is raised deliberately in the same commit with the measurement.
///
/// It is not a ban. Some obligations cannot be a type - "the caller must have
/// made the wait condition true before" describes a protocol between two
/// functions whose state lives in different tables - and for those the comment
/// is the honest home. The ratchet is what makes that an argued case rather
/// than a habit.
pub fn caller_obligations(root: &Path) -> Result<Vec<CallerObligation>> {
    let mut out = Vec::new();
    for dir in ["src", "arch/src", "boot/src"] {
        obligation_walk(&root.join(dir), root, &mut out)?;
    }
    let crates = root.join("crates");
    if crates.exists() {
        for entry in fs::read_dir(&crates)? {
            let path = entry?.path();
            if path.is_dir() {
                obligation_walk(&path.join("src"), root, &mut out)?;
            }
        }
    }
    out.sort_by(|a, b| (&a.file, a.line).cmp(&(&b.file, b.line)));
    Ok(out)
}

fn obligation_walk(dir: &Path, root: &Path, out: &mut Vec<CallerObligation>) -> Result<()> {
    if !dir.exists() {
        return Ok(());
    }
    for entry in fs::read_dir(dir)? {
        let path = entry?.path();
        if path.is_dir() {
            obligation_walk(&path, root, out)?;
            continue;
        }
        if path.extension().and_then(|e| e.to_str()) != Some("rs") {
            continue;
        }
        let text = fs::read_to_string(&path)?;
        for (index, line) in text.lines().enumerate() {
            if !line.trim_start().starts_with("//") {
                continue;
            }
            if OBLIGATION_PHRASES
                .iter()
                .any(|phrase| line.contains(phrase))
            {
                out.push(CallerObligation {
                    file: relative(&path, root),
                    line: index + 1,
                    text: line.trim().to_string(),
                });
            }
        }
    }
    Ok(())
}

/// How many comments may state an obligation on their caller.
///
/// Measured 2026-12-05 at 22, after four of them became types. Lower it when
/// the count falls (the gate says so); raising it is a deliberate act with a
/// measurement, never a way to make a red go away.
pub const CALLER_OBLIGATION_CEILING: usize = 22;

/// The total the documentation library may reach, and one file's share.
///
/// Set 2026-11-28 at 78,000 lines total (the tree measured 77,970 that day) and
/// 20,000 for one file (`06-process-management.md` measured 19,585) - so both
/// have a margin rather than needing an argument the day they land.
///
/// Lowering these is the normal direction and raising them is a deliberate act:
/// a ceiling raised to make a red go away is the ratchet that stopped
/// ratcheting, and the honest answer to "the library is too big" is to cut or
/// archive.
pub const DOC_TOTAL_CEILING: usize = 34_000;
/// One file's share of [`DOC_TOTAL_CEILING`].
pub const DOC_FILE_CEILING: usize = 21_000;
/// The library's total **bytes**, which a line ceiling cannot bound.
///
/// Measured 2026-12-18 before this existed: `docs/` plus `AGENTS.md` was
/// 39,141 lines but **1.55 MB**, and one file - `AGENTS.md`'s trap table -
/// carried 114 KB in 110 rows, 88 % of that file. A line ceiling called that
/// healthy, because each row is one line. The byte ceiling is what makes a
/// table of long paragraphs visible, and it is why the 2026-12-18 round
/// compressed `AGENTS.md` 129 KB -> 42 KB without losing a rule: every row
/// keeps its symptom, its rule and its `docs/notes/` pointer.
pub const DOC_TOTAL_BYTES_CEILING: usize = 2_700_000;
/// One file's share, in bytes.
///
/// Measured 2026-12-18 across the library: `AGENTS.md` compressed 129 KB ->
/// 42 KB in this round, and the eight files still over a 60 KB share are the
/// prose the notes and the two planning documents legitimately carry -
/// `ROADMAP.md` 730 KB, `05-work-list.md` 1 039 KB, `06-process-management.md`
/// 199 KB - the library totals 3.10 MB. The per-file ceiling is therefore a
/// **ratchet at the measured spread** rather than a cliff: it exists so a new
/// 100 KB line-block cannot arrive unnoticed, which is the shape `AGENTS.md`
/// had (114 KB in 110 rows, invisible to a line count). Cutting those files is
/// its own round with its own measurements; lowering this constant as they are
/// cut is the normal direction.
pub const DOC_FILE_BYTES_CEILING: usize = 1_060_000;
/// The roadmap's own share. Its item log moved to
/// `docs/notes/archive/roadmap-history.md` (out of the library's count), so the
/// file that held 730 KB of measurement narrative as its main body now holds
/// the conclusions and pointers those narratives produced. Set just above the
/// file's measured size after that move, so the narrative cannot creep back in
/// a row at a time - which is exactly how it got there.
pub const DOC_ROADMAP_BYTES_CEILING: usize = 200_000;

#[cfg(test)]
mod caller_obligation_tests {
    use super::*;
    use std::fs;

    fn tree(body: &str) -> std::path::PathBuf {
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .subsec_nanos();
        let dir = std::env::temp_dir().join(format!("mpos-obl-{nanos}"));
        fs::create_dir_all(dir.join("src")).unwrap();
        fs::write(dir.join("src/a.rs"), body).unwrap();
        dir
    }

    #[test]
    fn an_obligation_is_counted_and_a_statement_about_the_code_is_not() {
        let dir = tree(
            "// The caller must hold the lock\n             // a gap must not fold into a neighbour\n             // the caller must not read this as one record\n",
        );
        let found = caller_obligations(&dir).unwrap();
        let lines: Vec<usize> = found.iter().map(|row| row.line).collect();
        assert_eq!(lines, vec![1, 3]);
        fs::remove_dir_all(&dir).unwrap();
    }
}
#[cfg(test)]
mod doc_budget_tests {
    use super::*;
    use std::fs;

    fn tree(files: &[(&str, usize)]) -> std::path::PathBuf {
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .subsec_nanos();
        let dir = std::env::temp_dir().join(format!("mpos-docbudget-{nanos}"));
        fs::create_dir_all(dir.join("docs")).unwrap();
        for (path, lines) in files {
            let full = dir.join(path);
            fs::create_dir_all(full.parent().unwrap()).unwrap();
            fs::write(full, "x\n".repeat(*lines)).unwrap();
        }
        dir
    }

    /// A library inside both ceilings is silent: the gate has to be quiet on a
    /// healthy tree or it becomes noise people route around.
    #[test]
    fn a_library_within_budget_says_nothing() {
        let dir = tree(&[("docs/notes/01-a.md", 100), ("docs/b.md", 50)]);
        assert!(doc_budget(&dir).unwrap().is_empty());
    }

    /// One file over its share is reported by name - and the *other* file in
    /// the same tree is not, because a gate that named every file would not say
    /// which one to open.
    #[test]
    fn one_oversized_file_is_named_and_its_neighbours_are_not() {
        let dir = tree(&[
            ("docs/notes/big.md", DOC_FILE_CEILING + 10),
            ("docs/notes/small.md", 10),
        ]);
        let over = doc_budget(&dir).unwrap();
        assert_eq!(over.len(), 1, "{over:#?}");
        assert!(over[0].file.ends_with("big.md"), "{over:#?}");
        assert_eq!(over[0].ceiling, DOC_FILE_CEILING);
    }

    /// A file inside the line ceiling but past the byte ceiling is reported:
    /// the shape this gate grew for, and the one a line count calls healthy -
    /// 110 table rows of long paragraphs are 110 lines and 114 KB.
    #[test]
    fn one_long_line_per_paragraph_is_still_oversized() {
        let dir = tree(&[("docs/table.md", 110)]);
        // Rewrite it as the shape under test: few lines, each long.
        // One row per 400-byte line: at the real ceiling's scale, the number
        // of rows that fits is whatever exceeds it.
        let row = format!("| {} | {} |\n", "s".repeat(200), "r".repeat(200));
        let rows = DOC_FILE_BYTES_CEILING / row.len() + 1;
        let text = row.repeat(rows);
        fs::write(dir.join("docs/table.md"), text).unwrap();
        let over = doc_budget(&dir).unwrap();
        let row = over.iter().find(|r| r.file.ends_with("table.md"));
        assert!(
            row.is_some(),
            "300 rows of 400-byte paragraphs must trip a byte ceiling: {over:#?}"
        );
        let row = row.unwrap();
        assert!(row.lines < DOC_FILE_CEILING, "{row:#?}");
        assert_eq!(row.byte_ceiling, Some(DOC_FILE_BYTES_CEILING), "{row:#?}");
    }

    /// The archive is where a superseded section goes, so its size must not be
    /// counted - a gate that charged for it would make archiving pointless and
    /// leave cutting as the only answer.
    #[test]
    fn the_archive_is_outside_the_budget() {
        let dir = tree(&[("docs/notes/archive/old.md", DOC_FILE_CEILING + 500)]);
        assert!(doc_budget(&dir).unwrap().is_empty());
    }
}

// --- The mask is not a lock ----------------------------------------------

/// One use of `critical_section::Mutex` in a file that may not carry one.
#[derive(Debug)]
pub struct MaskedMutex {
    /// The file, relative to the workspace root.
    pub file: String,
    /// 1-based line of the naming.
    pub line: usize,
    /// The line itself, trimmed.
    pub text: String,
}

/// The files that may name `mpos_irq::Masked`, each for its own reason.
///
/// A mask is not a lock: it excludes nothing but this core's own interrupt
/// handlers. Reaching a datum two cores can touch through one is the `RefCell`
/// alias the four-core port measured; [`crate::gates::masked_mutex_uses`] keeps
/// the shape from coming back. The two entries are the shapes where the mask is
/// answered for, or where the whole answer is documented beside the use:
///
/// - `src/mm/heap.rs` keeps `SpinLock` as the cross-core half and the mask only
///   to turn a same-core re-entrant allocation into a panic instead of a second
///   `&mut`;
/// - `src/sched/runtime/mod.rs` keeps the scheduler's task table, which one
///   core owns by construction (`table_mut` is its only door).
pub const MASKED_MUTEX_ALLOWED: &[&str] = &["src/mm/heap.rs", "src/sched/runtime/mod.rs"];

/// Every use of `mpos_irq::Masked` outside [`MASKED_MUTEX_ALLOWED`].
///
/// Textual on purpose: it runs on every sweep, and the thing it is preventing is
/// a *shape* a type system cannot see through (the container is a legitimate
/// `Sync` type; only the core count makes it wrong).
pub fn masked_mutex_uses(root: &Path) -> Result<Vec<MaskedMutex>> {
    let mut out = Vec::new();
    for dir in ["src", "crates", "arch", "boot"] {
        walk_masked_mutex(&root.join(dir), root, &mut out)?;
    }
    out.sort_by(|a, b| (a.file.as_str(), a.line).cmp(&(b.file.as_str(), b.line)));
    Ok(out)
}

fn walk_masked_mutex(dir: &Path, root: &Path, out: &mut Vec<MaskedMutex>) -> Result<()> {
    let entries = match fs::read_dir(dir) {
        Ok(entries) => entries,
        // A checkout without `boot/` is still a checkout worth checking.
        Err(_) => return Ok(()),
    };
    for entry in entries {
        let entry = entry?;
        let path = entry.path();
        let name = entry.file_name();
        let name = name.to_string_lossy();
        if name == "target" || name == "build" || name == "build-test" || name == ".git" {
            continue;
        }
        if path.is_dir() {
            walk_masked_mutex(&path, root, out)?;
            continue;
        }
        if path.extension().and_then(|e| e.to_str()) != Some("rs") {
            continue;
        }
        let file = relative(&path, root);
        if MASKED_MUTEX_ALLOWED.contains(&file.as_str()) {
            continue;
        }
        let text = fs::read_to_string(&path)
            .with_context(|| format!("Failed to read {}", path.display()))?;
        for (index, line) in text.lines().enumerate() {
            if line.trim_start().starts_with("//") {
                continue;
            }
            if !line.contains("mpos_irq::Masked") {
                continue;
            }
            out.push(MaskedMutex {
                file: file.to_string(),
                line: index + 1,
                text: line.trim().to_string(),
            });
        }
    }
    Ok(())
}

#[cfg(test)]
mod masked_mutex_tests {
    use super::*;

    #[test]
    fn an_allowed_file_is_not_reported_and_a_bare_one_is() {
        let dir = std::env::temp_dir().join(format!("mpos-xtask-masked-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(dir.join("src/mm")).unwrap();
        fs::write(
            dir.join("src/mm/heap.rs"),
            "// mpos_irq::Masked only in a comment\nstatic B: mpos_irq::Masked<u8> = mpos_irq::Masked::new(0);\n",
        )
        .unwrap();
        fs::write(
            dir.join("src/bad.rs"),
            "static C: mpos_irq::Masked<u8> = mpos_irq::Masked::new(0);\n",
        )
        .unwrap();
        let found = masked_mutex_uses(&dir).unwrap();
        assert_eq!(found.len(), 1, "{found:?}");
        assert_eq!(found[0].file, "src/bad.rs");
        assert_eq!(found[0].line, 1);
    }
}

/// One aarch64 fault entry and the report claims it takes.
#[derive(Debug)]
pub struct FaultClaim {
    /// The entry's function name: `synchronous` or `unexpected`.
    pub entry: String,
    /// How many `claim_the_dump()` calls the entry makes before it records.
    pub calls: usize,
    /// 1-based line of the `extern "C" fn` line.
    pub line: usize,
}

/// Every aarch64 fault entry takes the dump claim exactly once.
///
/// The fault report's design is "mask interrupts and let only one core print",
/// and `claim_the_dump` halts the core that loses the claim. Two commits each
/// added the call to the same two entries (`b471c051` and `d76478e5`), so the
/// second call always lost its own claim and halted the faulting core before it
/// read `ESR_EL1` - the report and the test build's record after it were
/// unreachable. What that produced was a gate lane silent for 90 s with a core
/// halted in the claim's `wfi` loop and no exception on the wire at all
/// (`docs/notes/17-smp-deferral.md`). Nothing in the compiler can see the
/// property, so it is counted here, beside the other structural checks.
pub fn fault_claims(root: &Path) -> Result<Vec<FaultClaim>> {
    let file = root.join("arch/src/arch/aarch64/vectors.rs");
    let text = match fs::read_to_string(&file) {
        Ok(text) => text,
        Err(_) => return Ok(Vec::new()), // a tree that does not carry the port
    };
    let lines: Vec<&str> = text.lines().collect();
    let mut out = Vec::new();
    for (index, line) in lines.iter().enumerate() {
        let trimmed = line.trim();
        let name = ["synchronous", "unexpected"]
            .into_iter()
            .find(|name| trimmed.starts_with(&format!("extern \"C\" fn {name}(")));
        let Some(name) = name else {
            continue;
        };
        let mut calls = 0;
        for line in &lines[index + 1..] {
            let trimmed = line.trim();
            if trimmed == "claim_the_dump();" {
                calls += 1;
            }
            // Both entries read `ESR_EL1` as their first act after the claim;
            // anything before that is the claim itself.
            if trimmed.starts_with("let esr") || trimmed.starts_with("extern \"C\" fn ") {
                break;
            }
        }
        out.push(FaultClaim {
            entry: name.to_string(),
            calls,
            line: index + 1,
        });
    }
    Ok(out)
}

#[cfg(test)]
mod fault_claim_tests {
    use super::*;

    fn tree(body: &str) -> std::path::PathBuf {
        let dir = std::env::temp_dir().join(format!("mpos-xtask-claim-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(dir.join("arch/src/arch/aarch64")).unwrap();
        fs::write(dir.join("arch/src/arch/aarch64/vectors.rs"), body).unwrap();
        dir
    }

    #[test]
    fn one_claim_is_clean_and_two_are_named() {
        let dir = tree(
            "extern \"C\" fn synchronous() -> ! {\n    claim_the_dump();\n    let esr = 1;\n}\n\
             extern \"C\" fn unexpected() -> ! {\n    claim_the_dump();\n    claim_the_dump();\n    let esr = 1;\n}\n",
        );
        let found = fault_claims(&dir).unwrap();
        let _ = fs::remove_dir_all(&dir);
        assert_eq!(found.len(), 2, "{found:?}");
        assert_eq!(found[0].calls, 1);
        assert_eq!(found[0].entry, "synchronous");
        assert_eq!(found[1].calls, 2, "{found:?}");
        assert_eq!(found[1].entry, "unexpected");
    }
}

/// One source file and how much code it holds **outside** its tests.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SourceSize {
    /// The file, relative to the workspace root.
    pub file: String,
    /// Lines that are not the file's own top-level `mod tests` block.
    pub code: usize,
    /// The ceiling it is over.
    pub ceiling: usize,
}

/// A source file's ceiling, and why the dimension is **code, not lines**.
///
/// `docs/notes/11-architectural-debt.md` §11.1.11 settled the policy: a long
/// file is a symptom, and the disease is a file holding several subsystems'
/// concerns. A line count cannot see that disease - `src/vfs/ext4/mod.rs` is
/// 16,420 lines and **10,298 of them are its own image-level test block**,
/// which is one responsibility and belongs in one place. So the gate counts
/// what a reader of the *code* has to hold, and the test block is excluded.
///
/// The two ceilings are a ratchet, not a verdict:
///
/// - [`SOURCE_FILE_CODE_CEILING`] fails. A file over it holds more than one
///   subsystem and must be split by responsibility - the shape
///   `sched/runtime/`, `syscall/linux/fs/`, `drivers/drm/` and `vfs/ext4/`
///   were already given.
/// - [`SOURCE_FILE_CODE_WARN`] is printed and does not fail, because
///   `syscall/linux/fs/file.rs`'s 10,159 lines are one responsibility (the
///   `f*` syscall family) whose split is already drawn - file half vs ioctl
///   half - and a further split would be by line count, which §11.1.11
///   refused.
pub const SOURCE_FILE_CODE_CEILING: usize = 12_000;
/// Over this, the gate says so and names the file, without failing.
pub const SOURCE_FILE_CODE_WARN: usize = 8_000;

/// Every `.rs` file under `src/` whose non-test code is past
/// [`SOURCE_FILE_CODE_CEILING`], plus the ones past
/// [`SOURCE_FILE_CODE_WARN`] as a separate list.
///
/// The test block is found the way the compiler resolves it: a top-level
/// `mod tests {` at column zero whose attribute line above mentions `test`.
/// Everything from it to the file's end is excluded - the shape every test
/// module in this tree has.
pub fn source_sizes(root: &Path) -> Result<(Vec<SourceSize>, Vec<SourceSize>)> {
    let mut over = Vec::new();
    let mut warn = Vec::new();
    walk_sizes(&root.join("src"), root, &mut over, &mut warn)?;
    over.sort_by(|a, b| (&a.file, a.ceiling).cmp(&(&b.file, b.ceiling)));
    warn.sort_by(|a, b| (&a.file, a.ceiling).cmp(&(&b.file, b.ceiling)));
    Ok((over, warn))
}

fn walk_sizes(
    dir: &Path,
    root: &Path,
    over: &mut Vec<SourceSize>,
    warn: &mut Vec<SourceSize>,
) -> Result<()> {
    let entries = match fs::read_dir(dir) {
        Ok(entries) => entries,
        Err(_) => return Ok(()),
    };
    for entry in entries {
        let entry = entry?;
        let path = entry.path();
        if path.is_dir() {
            walk_sizes(&path, root, over, warn)?;
            continue;
        }
        if path.extension().and_then(|e| e.to_str()) != Some("rs") {
            continue;
        }
        let text = fs::read_to_string(&path)?;
        let lines: Vec<&str> = text.lines().collect();
        let mut code = lines.len();
        for (i, line) in lines.iter().enumerate() {
            if !line.starts_with("mod tests {") {
                continue;
            }
            let attributed = i
                .checked_sub(1)
                .and_then(|j| lines.get(j))
                .is_some_and(|above| above.contains("test"));
            if attributed {
                code = i;
                break;
            }
        }
        let file = relative(&path, root);
        if code > SOURCE_FILE_CODE_CEILING {
            over.push(SourceSize {
                file,
                code,
                ceiling: SOURCE_FILE_CODE_CEILING,
            });
        } else if code > SOURCE_FILE_CODE_WARN {
            warn.push(SourceSize {
                file,
                code,
                ceiling: SOURCE_FILE_CODE_WARN,
            });
        }
    }
    Ok(())
}

#[cfg(test)]
mod source_size_tests {
    use super::*;

    fn tree(body: &str) -> std::path::PathBuf {
        // Unique per call: the two cases run in parallel and one's cleanup
        // would erase the other's tree mid-walk.
        use std::sync::atomic::{AtomicUsize, Ordering};
        static NEXT: AtomicUsize = AtomicUsize::new(0);
        let n = NEXT.fetch_add(1, Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!("mpos-xtask-size-{}-{n}", std::process::id()));
        fs::create_dir_all(dir.join("src/vfs")).unwrap();
        fs::write(dir.join("src/vfs/x.rs"), body).unwrap();
        dir
    }

    /// A big **test** block is not code: `ext4/mod.rs` is 16 KB lines and
    /// 10 KB of those are its own test module, which is one responsibility.
    #[test]
    fn a_test_block_does_not_count_towards_the_ceiling() {
        let dir = tree(&format!(
            "pub fn f() {{}}\n#[cfg(test)]\nmod tests {{\n{}\\n}}\n",
            "fn t() {}\n".repeat(SOURCE_FILE_CODE_CEILING + 100)
        ));
        let (over, warn) = source_sizes(&dir).unwrap();
        let _ = fs::remove_dir_all(&dir);
        assert!(over.is_empty(), "{over:#?} {warn:#?}");
    }

    /// Code past the ceiling is named; code between warn and ceiling is only
    /// reported.
    #[test]
    fn the_two_ceilings_report_differently() {
        let dir = tree(&format!(
            "pub fn f() {{}}\n{}",
            "fn g() {}\n".repeat(SOURCE_FILE_CODE_WARN + 100)
        ));
        let (over, warn) = source_sizes(&dir).unwrap();
        let _ = fs::remove_dir_all(&dir);
        assert!(over.is_empty(), "{over:#?}");
        assert_eq!(warn.len(), 1, "{warn:#?}");
        assert_eq!(warn[0].ceiling, SOURCE_FILE_CODE_WARN);
    }
}

// ---------------------------------------------------------------------------
// The rules `AGENTS.md` §3 and §4 state, as shapes the tree cannot spell again
// ---------------------------------------------------------------------------
//
// Each of the three below is a defect this repository has already paid for
// once, whose fix landed and whose *shape* is what must not come back. They are
// counted textually for the same reason `masked_mutex_uses` is: the property is
// about how a line is written, not about a type the compiler can check. The
// count is the ratchet - an allow-list names the sites that are answered for,
// and a site that is not on it fails the gate.

/// One line that spells a forbidden shape.
#[derive(Debug)]
pub struct ForbiddenShape {
    /// The file, relative to the workspace root where that is possible.
    pub file: String,
    /// 1-based line number.
    pub line: usize,
    /// The line itself, trimmed, so a red log says which sentence to read.
    pub text: String,
}

/// `critical_section::Mutex` as a **real** shared-state form.
///
/// The tree's rule (`AGENTS.md` §3, `src/sync/mod.rs`) is that cross-core
/// state is `Locked`/`RefLock`, which carry an owner word and a mask so a
/// same-core retake nests and a second core spins. `critical_section::Mutex`
/// binds only the *compiler* to mask, so it hands a second core the same
/// `RefMut` - the `RefCell already borrowed` a core that never took the borrow
/// died of (`docs/notes/` §12.4a). The form has **zero** real uses today;
/// mentions in comments and docs are how it is explained, so a comment line is
/// skipped exactly as `masked_mutex_uses` skips one.
pub fn critical_section_mutex(root: &Path) -> Result<Vec<ForbiddenShape>> {
    let mut out = Vec::new();
    for dir in ["src", "arch/src", "boot/src", "crates"] {
        walk_forbidden(&root.join(dir), root, &mut out, &|line: &str| {
            // A comment or doc line explains the form; only real code is the
            // defect. `masked_mutex_uses` skips comments the same way.
            !line.trim().starts_with("//") && line.contains("critical_section::Mutex")
        })?;
    }
    out.sort_by(|a, b| (a.file.as_str(), a.line).cmp(&(b.file.as_str(), b.line)));
    Ok(out)
}

/// A wait's deadline built from the **tick counter** rather than a nanosecond
/// instant.
///
/// `hal::ticks()` counts ticks; every park's deadline is a `since_boot_nanos`
/// instant. Mixing the two is the aarch64 sweep freeze of 2026-10-24: the park
/// answers `Deadline` at once, the caller re-parks under the critical section,
/// the asserted timer PPI is never delivered, the tick counter freezes and the
/// expiry check never fires (`docs/notes/` §6.24). `block_until_deadline`'s
/// tick multiply was deleted for it; this keeps a new caller from writing the
/// bug again by spelling `deadline: hal::ticks() + ...` in a `ItimerState` or a
/// sleep. The two allowed sites are **interval timers**, whose deadline is a
/// tick of *their own* clock by contract (`ItimerClock::Wall`) and is compared
/// against that same counter - which is the one shape where a tick is the right
/// unit.
/// The lines that may build a deadline from `hal::ticks()`, each for its own
/// reason.
///
/// An **interval timer** is the one kind whose deadline is a tick *of its own
/// clock* by contract: `ItimerState.clock` is `ItimerClock::Wall`, and
/// `check_itimers` compares the deadline against that same counter, so a
/// nanosecond instant would be the wrong unit rather than a bug. These are the
/// two wall-clock arming sites (one in the selftest suite's fixture, one in
/// `setitimer`'s `alarm`). A new entry needs the same sentence: which clock the
/// deadline is a tick of, and where that clock is compared.
/// The tick-deadline exemption is a **word at the site, not a line number**.
///
/// It used to be `TICK_DEADLINE_ALLOWED`, a `(file, line)` list. Adding forty
/// lines to `task.rs` for the robust-list walk shifted the allowed line from
/// 6640 to 6672, and the gate went red on a site nobody had touched - a gate
/// whose answer depends on where an unrelated edit landed teaches the next
/// author to rewrite the constant rather than to read the reason. So the one
/// legitimate shape carries its reason inline: an `ItimerState` whose
/// `clock:` is `ItimerClock::Wall` and whose `deadline:` is built from
/// `hal::ticks()` is a deadline in the right unit **because `check_itimers`
/// compares it against that same counter** - the contraction the old comment
/// described. Anything else still reddens.
///
/// The marker is deliberately spelled the same as the field it justifies, so a
/// reader of the code sees the gate's answer without opening this file.
pub const TICK_DEADLINE_MARKER: &str = "itimer-wall-clock-deadline";

pub fn tick_relative_deadlines(root: &Path) -> Result<Vec<ForbiddenShape>> {
    // `hal::ticks()` followed by `+`/`saturating_add`/`-` inside a deadline
    // construction is the shape. A bare `hal::ticks()` reading (a comparison,
    // a snapshot) is a legitimate use and is not reported.
    let looks_like = |line: &str| {
        let trimmed = line.trim();
        if trimmed.starts_with("//") {
            return false;
        }
        let has_ticks = line.contains("hal::ticks()");
        if !has_ticks {
            return false;
        }
        // The deadline-shaped uses: assignment into a `deadline`/`remaining`
        // field, or an arithmetic span. A `deadline.saturating_sub(hal::ticks())`
        // is the *read* side and is fine; the construct side adds ticks.
        let adds = line.contains("ticks() +")
            || line.contains("ticks()).saturating_add")
            || line.contains("ticks().saturating_add")
            || line.contains("ticks() + 1");
        adds && (line.contains("deadline") || line.contains("deadline_ticks"))
    };
    let mut out = Vec::new();
    walk_forbidden(&root.join("src"), root, &mut out, &looks_like)?;
    // Exempt by the shape's own words: an interval timer's wall-clock deadline,
    // built in the same literal as its `clock:` beside it.
    out.retain(|row| !row.text.contains(TICK_DEADLINE_MARKER));
    out.sort_by(|a, b| (a.file.as_str(), a.line).cmp(&(b.file.as_str(), b.line)));
    Ok(out)
}

/// A `pid` argument bound to a name that is then thrown away.
///
/// A handler that binds `let (_pid, …)` says, in the underscore, that the
/// number was parsed only to be discarded - while the call still acts on a
/// task. That is how `sched_getaffinity`/`sched_setaffinity` answered a
/// collected child, a stranger's number and `-1` all with `0` where Linux
/// answers `ESRCH`: a request *about* somebody was answered about the caller
/// (`docs/notes/` §6.92, item 205). The rule is that a door taking a pid
/// **resolves** it (`resolve_pid`/`pid_task`) and never indexes a table with
/// it.
///
/// A pid namespace makes this a correctness rule even on a machine that never
/// unshares: inside one, the group is `1` and its child `2`, while their slots
/// are global numbers far above both (`docs/notes/` §6.91).
pub fn unindexed_pid_binds(root: &Path) -> Result<Vec<ForbiddenShape>> {
    let looks_like = |line: &str| {
        let trimmed = line.trim();
        if trimmed.starts_with("//") {
            return false;
        }
        // `let (_pid, …) = …` and `let (_tgid, …) = …` are the shape; using
        // the bound number is the fix, and the underscore is the tell.
        (trimmed.starts_with("let (_pid,")
            || trimmed.starts_with("let (_pid ")
            || trimmed.starts_with("let (_tgid,")
            || trimmed.starts_with("let (_tgid "))
            // A door that indexes the table with a bare number is the other
            // half of the same defect.
            || (line.contains("tasks[pid") && !line.contains("pid_task"))
            || (line.contains("tasks[tgid") && !line.contains("pid_task"))
    };
    let mut out = Vec::new();
    walk_forbidden(&root.join("src/syscall"), root, &mut out, &looks_like)?;
    out.sort_by(|a, b| (a.file.as_str(), a.line).cmp(&(b.file.as_str(), b.line)));
    Ok(out)
}

/// The shared walk the three gates above use: every `.rs` file under `dir`,
/// line by line, reporting the lines `looks_like` accepts.
fn walk_forbidden<F: Fn(&str) -> bool>(
    dir: &Path,
    root: &Path,
    out: &mut Vec<ForbiddenShape>,
    looks_like: &F,
) -> Result<()> {
    let entries = match fs::read_dir(dir) {
        Ok(entries) => entries,
        // A checkout without one of the trees is still a checkout worth
        // checking; the caller's own roots are the constant.
        Err(_) => return Ok(()),
    };
    for entry in entries {
        let entry = entry?;
        let path = entry.path();
        let name = entry.file_name();
        let name = name.to_string_lossy();
        if name == "target" || name == "build" || name == "build-test" || name == ".git" {
            continue;
        }
        if path.is_dir() {
            walk_forbidden(&path, root, out, looks_like)?;
            continue;
        }
        if path.extension().and_then(|e| e.to_str()) != Some("rs") {
            continue;
        }
        let text = fs::read_to_string(&path)
            .with_context(|| format!("Failed to read {}", path.display()))?;
        for (index, line) in text.lines().enumerate() {
            if looks_like(line) {
                out.push(ForbiddenShape {
                    file: relative(&path, root),
                    line: index + 1,
                    text: line.trim().to_string(),
                });
            }
        }
    }
    Ok(())
}

#[cfg(test)]
mod forbidden_shape_tests {
    use super::*;

    fn tree(files: &[(&str, &str)]) -> std::path::PathBuf {
        // A unique name per call: the three cases run in parallel, and a
        // shared directory let one case's `remove_dir_all` erase another's
        // tree mid-walk - the failure that made this helper grow a counter.
        use std::sync::atomic::{AtomicUsize, Ordering};
        static NEXT: AtomicUsize = AtomicUsize::new(0);
        let n = NEXT.fetch_add(1, Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!("mpos-xtask-shape-{}-{n}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        for (path, body) in files {
            let full = dir.join(path);
            fs::create_dir_all(full.parent().unwrap()).unwrap();
            fs::write(full, body).unwrap();
        }
        dir
    }

    #[test]
    fn a_real_masked_mutex_is_reported_and_a_comment_is_not() {
        let dir = tree(&[(
            "src/lib.rs",
            "// never critical_section::Mutex<RefCell<T>>\nstatic X: critical_section::Mutex<u8> = todo!();\n",
        )]);
        let found = critical_section_mutex(&dir).unwrap();
        let _ = fs::remove_dir_all(&dir);
        assert_eq!(found.len(), 1, "{found:?}");
        assert_eq!(found[0].file, "src/lib.rs");
        assert_eq!(found[0].line, 2);
    }

    #[test]
    fn a_tick_relative_deadline_is_reported_and_a_read_is_not() {
        let dir = tree(&[(
            "src/lib.rs",
            "let a = ItimerState { deadline: hal::ticks() + 5, .. };\nlet left = deadline.saturating_sub(hal::ticks());\n",
        )]);
        let found = tick_relative_deadlines(&dir).unwrap();
        let _ = fs::remove_dir_all(&dir);
        assert_eq!(found.len(), 1, "{found:?}");
        assert_eq!(found[0].line, 1);
    }

    /// The registry's own four failures, each its own case - because a check
    /// that cannot tell a stale anchor from a real one agrees with itself and
    /// pins nothing (the gate module's header states).
    ///
    /// The anchors are `file:'a phrase'`. The fourth case is the reason for the
    /// shape: `BUG-001`'s phrase sits on line 2 of a three-line file, and a file
    /// that grew a line above it would have staled a `file:2` anchor while the
    /// sentence it names is untouched.
    #[test]
    fn a_registry_row_is_judged_by_its_anchor() {
        let bugs = "\
# Known bugs

| ID | What | Evidence | Fix order | Anchor |
|---|---|---|---|---|
| `BUG-001` | A mapped page whose read fails is SIGSEGV | e | now | `src/a.rs:'read fails is SIGSEGV'` |
| `BUG-002` | Something gone | e | next | `src/missing.rs:'a phrase'` |
| `BUG-003` | A word that is not there | e | next | `src/a.rs:'a sentence nobody wrote'` |
| `BUG-004` | Duplicated row | e | now | `src/a.rs:'read fails is SIGSEGV'` |
| `BUG-004` | And its twin | e | now | `src/a.rs:'read fails is SIGSEGV'` |
| `BUG-005` | An anchor with no phrase | e | now | `src/a.rs` |

## Fixed

| `BUG-900` | something old | fixed by |
| `BUG-900` | and named twice here too | fixed by |
";
        let dir = tree(&[
            ("docs/BUGS.md", bugs),
            (
                "src/a.rs",
                "// a line inserted above says nothing\n// a mapped page whose read fails is SIGSEGV\n// and one below\n",
            ),
        ]);
        let (unanchored, stale, rows) = bug_registry(&dir).unwrap();
        let _ = fs::remove_dir_all(&dir);
        // BUG-001 is clean (its phrase is present though the line moved);
        // BUG-002 points at a missing file; BUG-003 quotes a sentence the file
        // never says; BUG-004 is listed twice; BUG-005 names no phrase.
        assert_eq!(rows.len(), 6, "every row is counted, fixed ones included");
        assert!(stale.iter().any(|s| s.id == "BUG-002"), "{stale:?}");
        assert!(stale.iter().any(|s| s.id == "BUG-003"), "{stale:?}");
        assert!(
            unanchored.iter().any(|u| u.id == "BUG-004"),
            "{unanchored:?}"
        );
        assert!(
            unanchored.iter().any(|u| u.id == "BUG-005"),
            "{unanchored:?}"
        );
        assert!(
            !stale.iter().any(|s| s.id == "BUG-001"),
            "the anchored row is not reported: {stale:?}"
        );
    }

    #[test]
    fn a_underscored_pid_bind_is_reported() {
        let dir = tree(&[(
            "src/syscall/x.rs",
            "let (_pid, task) = (3usize, 4);\nlet ok = resolve_pid(pid);\n",
        )]);
        let found = unindexed_pid_binds(&dir).unwrap();
        let _ = fs::remove_dir_all(&dir);
        assert_eq!(found.len(), 1, "{found:?}");
        assert_eq!(found[0].line, 1);
    }
}
