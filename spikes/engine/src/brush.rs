// SPDX-FileCopyrightText: 2026 Abyssinian Systems
// SPDX-License-Identifier: GPL-3.0-or-later

//! libmypaint painting into tiles this process owns.

use crate::ffi::*;
use std::ffi::c_int;
use std::mem::MaybeUninit;

pub const TILE: usize = MYPAINT_TILE_SIZE as usize;
/// One in libmypaint's 16-bit fixed point.
const ONE: f32 = 32768.0;

type Tile = [[u16; 4]; TILE * TILE];

/// Premultiplied RGBA tiles. `raw` comes first: libmypaint hands its callbacks a pointer to it.
#[repr(C)]
pub struct Surface {
    raw: MyPaintTiledSurface2,
    cols: usize,
    rows: usize,
    tiles: Vec<Tile>,
    /// Gets the writes outside the canvas, one for each thread libmypaint may use.
    outside: Vec<Tile>,
}

unsafe extern "C" fn tile_start(raw: *mut MyPaintTiledSurface2, request: *mut MyPaintTileRequest) {
    // SAFETY: `raw` is the first field of a live `Surface`. libmypaint asks for each tile once at
    // a time, so threads get different tiles; the pointers are taken without a `&mut Surface`.
    unsafe {
        let this = raw as *mut Surface;
        let (x, y) = ((*request).tx, (*request).ty);
        let inside = x >= 0 && y >= 0 && (x as usize) < (*this).cols && (y as usize) < (*this).rows;
        (*request).buffer = if inside {
            let tiles = &raw const (*this).tiles;
            (*tiles).as_ptr().add(y as usize * (*this).cols + x as usize) as *mut u16
        } else {
            let outside = &raw const (*this).outside;
            (*outside).as_ptr().add((*request).thread_id as usize) as *mut u16
        };
    }
}

unsafe extern "C" fn tile_end(_raw: *mut MyPaintTiledSurface2, _request: *mut MyPaintTileRequest) {}

impl Surface {
    pub fn new(width: usize, height: usize, threads: bool) -> Box<Self> {
        let (cols, rows) = (width.div_ceil(TILE), height.div_ceil(TILE));
        // SAFETY: `init` fills every field that libmypaint reads.
        unsafe {
            let mut raw = MaybeUninit::<MyPaintTiledSurface2>::zeroed().assume_init();
            mypaint_tiled_surface2_init(&mut raw, Some(tile_start), Some(tile_end));
            raw.threadsafe_tile_requests = threads as c_int;
            let blank: Tile = [[0; 4]; TILE * TILE];
            Box::new(Self { raw, cols, rows, tiles: vec![blank; cols * rows], outside: vec![blank; 64] })
        }
    }

    /// Paints one batch of (x, y, pressure, seconds since the last point); returns the dirty rects.
    pub fn stroke(&mut self, brush: &Brush, points: &[(f32, f32, f32, f64)]) -> Vec<MyPaintRectangle> {
        unsafe {
            let raw = &raw mut *self as *mut MyPaintSurface2;
            mypaint_surface_begin_atomic(mypaint_surface2_to_surface(raw));
            for &(x, y, pressure, dt) in points {
                mypaint_brush_stroke_to_2(brush.0, raw, x, y, pressure, 0.0, 0.0, dt, 1.0, 0.0, 0.0);
            }
            let mut rects = [MyPaintRectangle { x: 0, y: 0, width: 0, height: 0 }; 16];
            let mut roi = MyPaintRectangles { num_rectangles: rects.len() as c_int, rectangles: rects.as_mut_ptr() };
            mypaint_surface2_end_atomic(raw, &mut roi);
            rects[..roi.num_rectangles as usize].iter().copied().filter(|r| r.width > 0 && r.height > 0).collect()
        }
    }

    /// The tile at a tile position, as premultiplied floats.
    pub fn read(&self, x: usize, y: usize, out: &mut [[f32; 4]]) {
        for (o, p) in out.iter_mut().zip(&self.tiles[y * self.cols + x]) {
            *o = p.map(|v| v as f32 / ONE);
        }
    }

    pub fn size(&self) -> (usize, usize) {
        (self.cols, self.rows)
    }

    pub fn same_pixels(&self, other: &Self) -> bool {
        self.tiles == other.tiles
    }
}

impl Drop for Surface {
    fn drop(&mut self) {
        // SAFETY: `raw` was initialised in `new` and is not used after this.
        unsafe { mypaint_tiled_surface2_destroy(&mut self.raw) }
    }
}

pub struct Brush(*mut MyPaintBrush);

impl Brush {
    /// A round brush whose opacity follows pressure. `pigment` turns on spectral colour mixing.
    pub fn new(radius: f32, hardness: f32, pigment: bool) -> Self {
        unsafe {
            let brush = mypaint_brush_new();
            mypaint_brush_from_defaults(brush);
            for (setting, value) in [
                (MYPAINT_BRUSH_SETTING_RADIUS_LOGARITHMIC, radius.ln()),
                (MYPAINT_BRUSH_SETTING_HARDNESS, hardness),
                // A dab every tenth of the diameter.
                (MYPAINT_BRUSH_SETTING_DABS_PER_ACTUAL_RADIUS, 5.0),
                (MYPAINT_BRUSH_SETTING_DABS_PER_BASIC_RADIUS, 0.0),
                (MYPAINT_BRUSH_SETTING_OPAQUE, 0.0),
                (MYPAINT_BRUSH_SETTING_OPAQUE_MULTIPLY, 1.0),
                (MYPAINT_BRUSH_SETTING_COLOR_H, 0.05),
                (MYPAINT_BRUSH_SETTING_COLOR_S, 0.9),
                (MYPAINT_BRUSH_SETTING_COLOR_V, 0.8),
                (MYPAINT_BRUSH_SETTING_PAINT_MODE, pigment as u8 as f32),
            ] {
                mypaint_brush_set_base_value(brush, setting, value);
            }
            let (setting, input) = (MYPAINT_BRUSH_SETTING_OPAQUE, MYPAINT_BRUSH_INPUT_PRESSURE);
            mypaint_brush_set_mapping_n(brush, setting, input, 2);
            mypaint_brush_set_mapping_point(brush, setting, input, 0, 0.0, 0.0);
            mypaint_brush_set_mapping_point(brush, setting, input, 1, 1.0, 1.0);
            let brush = Self(brush);
            // libmypaint 1.6.1 reads its computed settings before the first step has computed them, so
            // the first stroke of a new brush runs on whatever was in memory. A stroke that goes
            // nowhere fills them in; the reset then clears the state it left.
            let mut scratch = Surface::new(1, 1, false);
            scratch.stroke(&brush, &[(0.0, 0.0, 0.0, 0.01), (0.0, 0.0, 0.0, 0.01)]);
            mypaint_brush_reset(brush.0);
            brush
        }
    }
}

impl Drop for Brush {
    fn drop(&mut self) {
        // SAFETY: `new` holds the only reference.
        unsafe { mypaint_brush_unref(self.0) }
    }
}
