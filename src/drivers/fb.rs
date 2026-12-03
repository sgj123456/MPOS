//! The firmware's own screen, as `/dev/fb0`.
//!
//! A board with no virtio-gpu card still has a display: the firmware set one
//! up for its own console and left it described in the handoff record. This
//! module turns that description into the same node the card publishes, so a
//! framebuffer program does not know or care which machine it is on.
//!
//! What is *not* here is any drawing: the pixels are ordinary memory, the CPU
//! writes them directly, and there is no device to flush to. That is exactly
//! what the node's stream face promises - a `write(2)` is on the screen when
//! it returns because there is nothing else the pixels could be doing.

use alloc::sync::Arc;
use alloc::vec;
use core::cell::RefCell;
use core::sync::atomic::{AtomicBool, AtomicU32, Ordering};

use critical_section::Mutex;

use crate::mm::{self, PAGE_SIZE};

use super::virtio::gpu::{FbDev, Scanout};

/// The one screen a firmware describes, recorded by whichever boot found it.
static GLOBAL: Mutex<RefCell<Option<Arc<LinearFb>>>> = Mutex::new(RefCell::new(None));

/// Whether the text console paints onto the firmware's screen, and the task
/// that does the painting. Off until [`spawn_console`] has made the grid and
/// started the task, so a machine whose boot never asked for a screen console
/// spends nothing on this path.
static CONSOLE_LIVE: AtomicBool = AtomicBool::new(false);
static REPAINT: AtomicBool = AtomicBool::new(false);
static CONSOLE_TASK: AtomicU32 = AtomicU32::new(0);

/// The firmware's linear framebuffer: geometry, the block it lives in, and the
/// channel order its pixels use.
pub struct LinearFb {
    width: u32,
    height: u32,
    /// Pixels per scanline, from the firmware - it may pad rows to a pitch
    /// wider than the visible width, and a row copy must step by this.
    stride: u32,
    phys: usize,
    len: usize,
    /// [`crate::boot::Framebuffer`]'s channel order: `FB_FORMAT_RGBX` or
    /// `FB_FORMAT_BGRX`. A truecolour 32-bit buffer either way; the order is
    /// what a blitter needs to know to put the right channel first.
    format: u32,
}

impl LinearFb {
    /// Take the screen the loader described, and pin it.
    ///
    /// Pinned for the machine's life: the block is firmware memory the frame
    /// allocator may never take, and once userland can `mmap` it there must be
    /// no path that hands those frames to anyone else.
    pub fn install(fb: &crate::boot::Framebuffer) -> Option<Arc<Self>> {
        if fb.format != crate::boot::FB_FORMAT_RGBX && fb.format != crate::boot::FB_FORMAT_BGRX {
            return None;
        }
        if !fb.is_coherent() || fb.width == 0 || fb.height == 0 || fb.stride == 0 {
            return None;
        }
        mm::pin_frames(fb.phys, fb.len);
        let dev = Arc::new(LinearFb {
            width: fb.width,
            height: fb.height,
            stride: fb.stride,
            phys: fb.phys,
            len: fb.len,
            format: fb.format,
        });
        critical_section::with(|cs| *GLOBAL.borrow(cs).borrow_mut() = Some(dev.clone()));
        crate::drivers::devices::publish("efi-fb", publish_nodes);
        Some(dev)
    }

    pub fn dims(&self) -> (u32, u32) {
        (self.width, self.height)
    }

    pub fn fb_len(&self) -> usize {
        self.len
    }

    pub fn fb_phys(&self) -> usize {
        self.phys
    }

    pub fn stride(&self) -> u32 {
        self.stride
    }

    pub fn format(&self) -> u32 {
        self.format
    }

    /// The firmware's screen as one value, in the shape the framebuffer node
    /// answers the `FBIOGET_*` ioctls with.
    pub fn scanout(&self) -> Scanout {
        Scanout {
            width: self.width,
            height: self.height,
            fb_phys: self.phys,
            fb_len: self.len,
            stride: self.stride,
        }
    }

    /// Read pixels out of the block, clamped to it: a reader past the end sees
    /// end of input rather than whatever the firmware put after the screen.
    pub fn read(&self, offset: u64, buf: &mut [u8]) -> usize {
        let at = (offset as usize).min(self.len);
        let len = buf.len().min(self.len - at);
        unsafe {
            core::ptr::copy_nonoverlapping(
                (mm::phys_to_virt(self.phys) + at) as *const u8,
                buf.as_mut_ptr(),
                len,
            );
        }
        len
    }

    /// Write pixels into the block. No flush: the pixels are memory, and a
    /// write-through promise is kept by the copy itself.
    pub fn write(&self, offset: u64, buf: &[u8]) -> usize {
        let at = (offset as usize).min(self.len);
        let len = buf.len().min(self.len - at);
        unsafe {
            core::ptr::copy_nonoverlapping(
                buf.as_ptr(),
                (mm::phys_to_virt(self.phys) + at) as *mut u8,
                len,
            );
        }
        len
    }
}

fn publish_nodes(dev: &crate::vfs::devfs::DevFs) {
    if let Some(fb) = global() {
        dev.register_node("fb0", Arc::new(FbDev::linear(fb)));
    }
}

/// Tell the text console's painter that a grid changed.
///
/// Called from the console's write path, which runs in interrupt context on
/// this machine (the serial interrupt) - so this is two atomics and a wake,
/// never a lock. When no console was started it is a no-op.
pub fn notify() {
    if !CONSOLE_LIVE.load(Ordering::Relaxed) {
        return;
    }
    REPAINT.store(true, Ordering::Relaxed);
    let id = CONSOLE_TASK.load(Ordering::Relaxed);
    if id != 0 {
        crate::sched::wake(crate::sched::TaskId(id as usize));
    }
}

/// Make the firmware's screen a text console: one grid per virtual console,
/// painted onto the pixels the loader described.
///
/// This is the linear-framebuffer counterpart of `video::render::spawn`, which
/// does the same for a virtio-gpu card. The difference is the whole of what
/// this file is: there is no device to command, no scanout resource to attach,
/// and no flush - the pixels are ordinary memory. What stays identical is the
/// contract above the seam: the same `term` grids, the same `console` takeover,
/// so a program reading `/dev/ttyN` or `/dev/fb0` cannot tell the two apart.
///
/// A pitch wider than the visible width is refused rather than painted wrong:
/// every line `blit` writes steps by `fb_w * 4`, and a padded scanline would
/// shear the picture diagonally. QEMU's firmware GOP reports a packed width, so
/// the honest answer on a board that pads is "no console" plus the reason.
pub fn spawn_console(fb: Arc<LinearFb>) {
    use crate::term::MAX_ROWS;
    use crate::term::font::{CELL_H, CELL_W};
    use crate::term::vc::VC_COUNT;

    let (width, height) = (fb.width as usize, fb.height as usize);
    if fb.stride as usize != width {
        crate::println!(
            "fbcon: the screen's pitch is {} pixels for a {width}-wide picture; a padded row would shear the text, so the console stays on the wire",
            fb.stride
        );
        return;
    }
    let rows = (height / CELL_H).clamp(1, MAX_ROWS);
    let cols = (width / CELL_W).max(1);
    for vc in 1..=VC_COUNT as usize {
        crate::term::make_screen(vc, rows, cols);
    }
    if crate::console::vt_is_sink() {
        // The framebuffer console is one of this boot's consoles: replay the
        // boot log onto the console being shown and move output here.
        crate::console::takeover();
    } else {
        // The log stays on the wire, but a text console the compositor
        // releases must have a picture to show.
        crate::console::set_grids_live();
    }
    critical_section::with(|cs| *CONSOLE_FB.borrow(cs).borrow_mut() = Some(fb.clone()));
    CONSOLE_LIVE.store(true, Ordering::Relaxed);
    let id = crate::sched::spawn_permanent(paint_task, crate::sched::Priority::NORMAL);
    CONSOLE_TASK.store(id.0 as u32, Ordering::Relaxed);
    crate::println!(
        "fbcon: {cols}x{rows} cells on {width}x{height}, painted straight into the firmware's block"
    );
    // The first frame, before any console byte arrives: the log replayed by
    // `takeover` (or the empty grids) must be on the screen now, not when a
    // driver's next `println!` happens to land.
    notify();
}

/// The screen the paint task draws on, parked where the task can find it.
static CONSOLE_FB: Mutex<RefCell<Option<Arc<LinearFb>>>> = Mutex::new(RefCell::new(None));

/// The paint task: wake on [`notify`], copy the shown console's dirty rows into
/// the block with the channel order the firmware's format names.
///
/// It snapshots under the grid's own lock and does the million-pixel walk
/// outside it, exactly as the card's render task does, so a console write never
/// waits on a paint.
fn paint_task() {
    use crate::term::blit;
    use crate::term::font::{CELL_H, CELL_W};
    use crate::term::{Cell, DEFAULT_BG, DEFAULT_FG};

    let fb = match critical_section::with(|cs| CONSOLE_FB.borrow(cs).borrow().clone()) {
        Some(fb) => fb,
        None => return,
    };
    let (width, height) = (fb.width as usize, fb.height as usize);
    let rows = (height / CELL_H).clamp(1, crate::term::MAX_ROWS);
    let cols = (width / CELL_W).max(1);
    let blank = Cell {
        ch: b' ',
        fg: DEFAULT_FG,
        bg: DEFAULT_BG,
    };
    let mut scratch = vec![blank; rows * cols];
    // `PixelFormat::Rgb` from the firmware means red first in memory; BGRX is
    // the card's own layout and needs no swap.
    let order = if fb.format == crate::boot::FB_FORMAT_RGBX {
        blit::Order::Rgba
    } else {
        blit::Order::Bgra
    };
    let mut last_shown = 0usize;
    loop {
        crate::sched::block_until(|| REPAINT.load(Ordering::Relaxed));
        REPAINT.store(false, Ordering::Relaxed);
        let shown = crate::term::vc::active() as usize;
        let switched = shown != last_shown;
        last_shown = shown;
        if switched {
            crate::term::with_screen(shown, |g| g.mark_all_dirty());
        }
        let Some(frame) = crate::term::snapshot(shown, &mut scratch) else {
            continue;
        };
        if frame.dirty == 0 && !switched {
            continue;
        }
        let pixels = unsafe {
            core::slice::from_raw_parts_mut(
                crate::mm::phys_to_virt(fb.fb_phys()) as *mut u8,
                fb.fb_len(),
            )
        };
        if switched {
            blit::fill_background_in(pixels, width, height, DEFAULT_BG, order);
        }
        blit::paint_cells_in(
            &scratch,
            frame.rows,
            frame.cols,
            frame.cursor,
            frame.cursor_visible,
            pixels,
            width,
            height,
            (0, 0),
            if switched { u64::MAX } else { frame.dirty },
            order,
        );
    }
}

/// The screen, if this machine's firmware described one.
pub fn global() -> Option<Arc<LinearFb>> {
    critical_section::with(|cs| GLOBAL.borrow(cs).borrow().clone())
}

/// The page size a mapping of the screen is made of - the same `PAGE_SIZE`
/// the rest of the node arithmetic uses, named here so the module's own
/// contract is readable without opening `mm`.
pub const FRAME_SIZE: usize = PAGE_SIZE;
