# console

**Home:** `src/console.rs`, `src/logging.rs` · **Owns:** the kernel log ring, the wire(s) it reaches, and the move onto the framebuffer

## What it owns

The console is the kernel's voice, and this module is the one place that decides what that voice is made of and where it lands. `src/console.rs` wraps the machine's raw sink - reached only through `hal::Console`, never a port or a register …

## Key files

Note: comments in `src/console.rs` still name `drivers::serial` as the module that keeps no lock; the wire now lives in `mpos-arch` (`arch/src/arch/*/serial.rs` / `pl011.rs`) behind `hal::Console`, so that name is stale (an observation …

## Contracts

The **machine seam** is `hal::Console` (baseline: `init`, `write_bytes`, `interrupt_driven`) plus the optional `hal::SerialRing` (`tx_space`, `tx_submit`, `tx_wait_now`, `tx_stop_waiting`) and `hal::ConsoleInput` (`poll_input` …

## What userspace sees

The console's userspace surface is shared with the tty and is owned jointly with `src/vfs/tty.rs`. `docs/uapi/` carries the rows: the `0x54xx` termios/`TIOC*` family (owner `src/vfs/tty.rs`, `src/vfs/pty.rs`), and the `'V'` (VT) and `'K'` …

## Pins

`src/console.rs` and `src/vfs/vcmux.rs` have no `#[cfg(test)]` module of their own (grep), so their logic is pinned through the callers above - the console list, the termios layouts, the discipline, and the machine tests. `t-aa-ptyprobe` …

## Evidence and open work

The reasoning behind the framebuffer takeover, the mux port to both machines and the logging gate is in `docs/notes/` §13.16 and §13.23; the framebuffer console's own landing is §13.26; the `t-tty-vtime` freeze is §12.4a, and its read-path …

