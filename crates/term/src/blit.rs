//! Blit a terminal [`Grid`] into a BGRA framebuffer.
//!
//! Pixels, not abstractions: this walks each dirty text row, draws its cells'
//! glyphs as an 8x16 bitmap into the pixel buffer, and leaves everything that
//! was not dirty alone. It takes the buffer as a plain byte slice and depends
//! only on the grid, so it runs under a host test exactly as it runs on the DMA
//! framebuffer - which is why it lives beside [`super::Grid`] rather than down
//! in `drivers`, where the host build cannot reach it.
//!
//! The buffer is BGRA32, row-major - blue first in memory, red third, matching
//! what `gpu.rs` reports through `FBIOGET_VSCREENINFO` (red offset 16, green 8,
//! blue 0).

use super::font::{self, CELL_H, CELL_W};
use super::{Cell, Grid, Rgb};

/// Which channel comes first in the pixel buffer this blit is writing.
///
/// `Bgra` is the card's layout (blue at byte 0, red at byte 2) and is what
/// [`paint_cells`] has always written. `Rgba` is the firmware's own GOP layout
/// on a board whose `PixelFormat::Rgb` translates to `FB_FORMAT_RGBX`: red
/// first, blue third. The glyph walk is identical; only [`put`] differs, which
/// is why the order is a parameter rather than a second copy of the painter.
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Order {
    Bgra,
    Rgba,
}

/// Paint the grid's dirty rows into `fb` at pixel `origin`, over a buffer that
/// is `fb_w` x `fb_h` pixels (so the walk stops at the edge, and a grid bigger
/// than the screen is clipped rather than run off the end).
///
/// `dirty` is the row bitmask from [`Grid::take_dirty`]. The cursor is drawn
/// last, inverted over its cell, so it stays legible regardless of the glyph
/// under it - unless the screen has hidden it (`cursor_visible`).
///
/// The slice form is what the renderer calls: it paints from a snapshot taken
/// under the lock, so the million-pixel walk runs with interrupts live.
#[allow(clippy::too_many_arguments)]
pub fn paint_cells(
    cells: &[Cell],
    rows: usize,
    cols: usize,
    cursor: (usize, usize),
    cursor_visible: bool,
    fb: &mut [u8],
    fb_w: usize,
    fb_h: usize,
    origin: (usize, usize),
    dirty: u64,
) {
    paint_cells_in(
        cells,
        rows,
        cols,
        cursor,
        cursor_visible,
        fb,
        fb_w,
        fb_h,
        origin,
        dirty,
        Order::Bgra,
    );
}

/// [`paint_cells`], with the buffer's channel order named.
#[allow(clippy::too_many_arguments)]
pub fn paint_cells_in(
    cells: &[Cell],
    rows: usize,
    cols: usize,
    cursor: (usize, usize),
    cursor_visible: bool,
    fb: &mut [u8],
    fb_w: usize,
    fb_h: usize,
    origin: (usize, usize),
    dirty: u64,
    order: Order,
) {
    let (ox, oy) = origin;
    let stride = fb_w * 4;
    for r in 0..rows {
        if dirty & (1 << r) == 0 {
            continue;
        }
        for c in 0..cols {
            let idx = r * cols + c;
            if idx >= cells.len() {
                continue;
            }
            draw_cell(
                fb,
                stride,
                fb_w,
                fb_h,
                ox + c * CELL_W,
                oy + r * CELL_H,
                &cells[idx],
                order,
            );
        }
    }

    if cursor_visible {
        // A print at the last column leaves the cursor "wrap-pending" at
        // `col == cols`; clamp onto the grid so the block never indexes off the
        // end. The character it covers is the last one written.
        let crow = cursor.0.min(rows.saturating_sub(1));
        let ccol = cursor.1.min(cols.saturating_sub(1));
        let idx = crow * cols + ccol;
        if idx < cells.len() {
            draw_cursor(
                fb,
                stride,
                fb_w,
                fb_h,
                ox + ccol * CELL_W,
                oy + crow * CELL_H,
                &cells[idx],
                order,
            );
        }
    }
}

/// Paint a live [`Grid`]. Convenience over [`paint_cells`] for tests and any
/// caller that already holds the grid.
pub fn paint(
    grid: &Grid,
    fb: &mut [u8],
    fb_w: usize,
    fb_h: usize,
    origin: (usize, usize),
    dirty: u64,
) {
    paint_in(grid, fb, fb_w, fb_h, origin, dirty, Order::Bgra);
}

/// [`paint`], with the buffer's channel order named.
pub fn paint_in(
    grid: &Grid,
    fb: &mut [u8],
    fb_w: usize,
    fb_h: usize,
    origin: (usize, usize),
    dirty: u64,
    order: Order,
) {
    paint_cells_in(
        grid.cells(),
        grid.rows(),
        grid.cols(),
        grid.cursor(),
        grid.cursor_visible,
        fb,
        fb_w,
        fb_h,
        origin,
        dirty,
        order,
    );
}

#[allow(clippy::too_many_arguments)]
fn draw_cell(
    fb: &mut [u8],
    stride: usize,
    fb_w: usize,
    fb_h: usize,
    cx: usize,
    cy: usize,
    cell: &Cell,
    order: Order,
) {
    let glyph = font::glyph(cell.ch);
    for (py, &bits) in glyph.iter().enumerate() {
        let y = cy + py;
        if y >= fb_h {
            break;
        }
        for px in 0..CELL_W {
            let x = cx + px;
            if x >= fb_w {
                break;
            }
            let on = bits & (0x80 >> px) != 0;
            let color = if on { cell.fg } else { cell.bg };
            put(fb, stride, x, y, color, order);
        }
    }
}

/// A block cursor: the cell's glyph inverted (paper-coloured ink on an
/// ink-coloured field), so it reads as "here" without hiding the character.
#[allow(clippy::too_many_arguments)]
fn draw_cursor(
    fb: &mut [u8],
    stride: usize,
    fb_w: usize,
    fb_h: usize,
    cx: usize,
    cy: usize,
    cell: &Cell,
    order: Order,
) {
    let glyph = font::glyph(cell.ch);
    for (py, &bits) in glyph.iter().enumerate() {
        let y = cy + py;
        if y >= fb_h {
            break;
        }
        for px in 0..CELL_W {
            let x = cx + px;
            if x >= fb_w {
                break;
            }
            let on = bits & (0x80 >> px) != 0;
            let color = if on { cell.bg } else { cell.fg };
            put(fb, stride, x, y, color, order);
        }
    }
}

/// One pixel in the named channel order; out-of-range writes are dropped, not
/// clamped.
fn put(fb: &mut [u8], stride: usize, x: usize, y: usize, color: Rgb, order: Order) {
    let at = y * stride + x * 4;
    if at + 4 <= fb.len() {
        let (first, third) = match order {
            Order::Bgra => (color[2], color[0]),
            Order::Rgba => (color[0], color[2]),
        };
        fb[at] = first;
        fb[at + 1] = color[1];
        fb[at + 2] = third;
        fb[at + 3] = 0x00;
    }
}

/// Fill the whole `fb` with one colour - the paper of a fresh screen.
///
/// `paint_cells` walks the *grid's* dirty rows and leaves everything else alone,
/// which is right for a keystroke and wrong for a console switch: the region a
/// text grid never covers - the rows past `MAX_ROWS` on a tall screen, the bottom
/// and right margins where the pixels do not divide into whole cells, and above
/// all the picture a compositor left in the scanout - would otherwise survive the
/// switch as a stale band. Filling first gives the new console a clean screen to
/// paint onto, so a switch shows the console and not a band of what was there.
pub fn fill_background(fb: &mut [u8], fb_w: usize, fb_h: usize, color: Rgb) {
    fill_background_in(fb, fb_w, fb_h, color, Order::Bgra);
}

/// [`fill_background`], with the buffer's channel order named.
pub fn fill_background_in(fb: &mut [u8], fb_w: usize, fb_h: usize, color: Rgb, order: Order) {
    let (b, r) = match order {
        Order::Bgra => (color[2], color[0]),
        Order::Rgba => (color[0], color[2]),
    };
    let g = color[1];
    // Fill every whole pixel the buffer holds, and no more than `fb` can reach.
    // Driving the whole slice (rather than only `fb_w * fb_h` cells) means the
    // margins a grid leaves empty - and any pixel the scanout has but the console
    // does not - are cleared too, which is the whole point on a switch.
    let pixels = (fb_w * fb_h).min(fb.len() / 4);
    for i in 0..pixels {
        let at = i * 4;
        fb[at] = b;
        fb[at + 1] = g;
        fb[at + 2] = r;
        fb[at + 3] = 0x00;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::Grid;
    use alloc::vec;

    fn px(fb: &[u8], w: usize, x: usize, y: usize) -> [u8; 3] {
        let at = y * w * 4 + x * 4;
        [fb[at + 2], fb[at + 1], fb[at]]
    }

    #[test]
    fn painting_a_cell_writes_the_glyph_ink_and_paper() {
        let mut fb = vec![0u8; 40 * 40 * 4];
        let mut grid = Grid::new(2, 2);
        grid.feed(b"A");
        let (fg, bg) = (grid.cell(0, 0).fg, grid.cell(0, 0).bg);
        paint(&grid, &mut fb, 40, 40, (0, 0), 0b11);
        // Text row 2 -> pixel row 2; the 'A' apex is the single ink pixel there.
        assert_eq!(px(&fb, 40, 3, 2), fg, "apex pixel is ink");
        assert_eq!(px(&fb, 40, 0, 2), bg, "row's left is paper");
    }

    #[test]
    fn the_rgba_order_puts_red_first_and_blue_third() {
        // The firmware's own GOP buffer on a `PixelFormat::Rgb` screen: red at
        // byte 0, green 1, blue 2 - the opposite of the card's BGRA. Painting
        // the same grid into both must put the same colour in each channel,
        // just in the other order.
        let mut bgra = vec![0u8; 40 * 40 * 4];
        let mut rgba = vec![0u8; 40 * 40 * 4];
        let mut grid = Grid::new(2, 2);
        grid.feed(b"A");
        let (fg, bg) = (grid.cell(0, 0).fg, grid.cell(0, 0).bg);
        paint_in(&grid, &mut bgra, 40, 40, (0, 0), 0b11, Order::Bgra);
        paint_in(&grid, &mut rgba, 40, 40, (0, 0), 0b11, Order::Rgba);
        let b = px(&bgra, 40, 3, 2);
        let r = px(&rgba, 40, 3, 2);
        assert_eq!([r[2], r[1], r[0]], b, "same colour, channels swapped");
        assert_eq!(b, fg, "the BGRA copy is still the card's own layout");
        // And the paper pixel, not just the ink one.
        let b = px(&bgra, 40, 0, 2);
        let r = px(&rgba, 40, 0, 2);
        assert_eq!([r[2], r[1], r[0]], b, "paper swaps the same way");
        assert_eq!(b, bg);
        // The fill follows the order too, or a switch would flash reversed.
        let mut fill = vec![0u8; 4 * 4 * 4];
        fill_background_in(&mut fill, 4, 4, [0x11, 0x22, 0x33], Order::Rgba);
        assert_eq!(
            &fill[0..4],
            &[0x11, 0x22, 0x33, 0x00],
            "red, green, blue, pad"
        );
    }

    #[test]
    fn a_clean_row_is_left_untouched() {
        let mut fb = vec![7u8; 20 * 40 * 4];
        let grid = Grid::new(2, 2);
        paint(&grid, &mut fb, 20, 40, (0, 0), 0b00);
        let at = 16 * 20 * 4;
        assert_eq!(&fb[at..at + 4], &[7, 7, 7, 7], "no dirty row, no repaint");
    }

    #[test]
    fn fill_background_reaches_every_pixel_and_drops_the_old_picture() {
        // A buffer pre-filled with a foreign (compositor) picture: the fill must
        // clear it down to the last row, not just the cells a repaint would have
        // drawn over - the band a switch must never leave behind.
        let mut fb = vec![0xAB; 20 * 40 * 4];
        fill_background(&mut fb, 20, 40, [0x11, 0x22, 0x33]);
        assert_eq!(px(&fb, 20, 0, 0), [0x11, 0x22, 0x33], "top-left cleared");
        assert_eq!(
            px(&fb, 20, 19, 39),
            [0x11, 0x22, 0x33],
            "bottom-right cleared, past any small grid's reach"
        );
        assert_eq!(fb[40 * 20 * 4 - 1], 0x00, "alpha byte cleared like put");
    }
}
