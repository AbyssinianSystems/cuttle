// SPDX-FileCopyrightText: 2026 Abyssinian Systems
// SPDX-License-Identifier: GPL-3.0-or-later

//! A layered document as a GEGL graph: a backdrop, pixel layers and one curves adjustment on top.

use crate::ffi::*;
use crate::ops::CURVE_POINTS;
use std::ffi::{CStr, c_char, c_void};
use std::ptr::{null, null_mut};

pub fn format(name: &CStr) -> *const Babl {
    // SAFETY: babl is initialised by `gegl_init`; formats live as long as the process.
    unsafe { babl_format(name.as_ptr()) }
}

pub fn rect(x: i32, y: i32, width: i32, height: i32) -> GeglRectangle {
    GeglRectangle { x, y, width, height }
}

pub fn node(graph: *mut GeglNode, op: &CStr) -> *mut GeglNode {
    // SAFETY: the variadic list is name, value pairs that end in null.
    unsafe { gegl_node_new_child(graph, c"operation".as_ptr(), op.as_ptr(), null::<c_void>()) }
}

/// Connects a node's `output` to an input pad.
pub fn connect(from: *mut GeglNode, to: *mut GeglNode, pad: &CStr) {
    assert_ne!(unsafe { gegl_node_connect(from, c"output".as_ptr(), to, pad.as_ptr()) }, 0);
}

pub fn blit(node: *mut GeglNode, scale: f64, r: GeglRectangle, format: *const Babl, out: &mut [u8]) {
    unsafe {
        let stride = r.width * babl_format_get_bytes_per_pixel(format);
        assert!(out.len() >= (stride * r.height) as usize);
        gegl_node_blit(node, scale, &r, format, out.as_mut_ptr() as *mut c_void, stride, GEGL_BLIT_DEFAULT);
    }
}

/// Pixel buffers, shared by every graph that shows them.
pub struct Layers(pub Vec<*mut GeglBuffer>);
// SAFETY: GeglBuffer reads are locked inside GEGL; the spike writes from one thread at a time.
unsafe impl Send for Layers {}
unsafe impl Sync for Layers {}

impl Layers {
    /// Smooth gradients plus noise, with soft alpha on every layer but the first.
    pub fn new(count: usize, width: i32, height: i32, storage: &CStr) -> Self {
        let bytes = format(c"R'G'B'A u8");
        let mut row = vec![[0u8; 4]; width as usize * 64];
        Self(
            (0..count)
                .map(|n| unsafe {
                    let buffer = gegl_buffer_new(&rect(0, 0, width, height), format(storage));
                    for y in (0..height).step_by(64) {
                        for (i, p) in row.iter_mut().enumerate() {
                            let (px, py) = (i % width as usize, y as usize + i / width as usize);
                            let noise = (px * 31 + py * 17 + n * 97) as u8 & 15;
                            let shade = (px / 16 + py / 8 * (n + 1)) as u8;
                            *p = [shade ^ noise, shade.wrapping_add(80), 255 - shade, if n == 0 { 255 } else { (px / 12) as u8 }];
                        }
                        let h = 64.min(height - y);
                        gegl_buffer_set(buffer, &rect(0, y, width, h), 0, bytes, row.as_ptr() as *const c_void, 0);
                    }
                    buffer
                })
                .collect(),
        )
    }
}

impl Drop for Layers {
    fn drop(&mut self) {
        self.0.iter().for_each(|b| unsafe { g_object_unref(*b as *mut c_void) });
    }
}

pub struct Graph {
    root: *mut GeglNode,
    pub out: *mut GeglNode,
    opacity: Vec<*mut GeglNode>,
    curves: *mut GeglNode,
}
// SAFETY: a graph is used by one thread at a time; it has no thread affinity.
unsafe impl Send for Graph {}

impl Graph {
    /// `srgb` blends in sRGB values instead of linear light.
    pub fn new(layers: &Layers, modes: &[&CStr], srgb: bool) -> Self {
        unsafe {
            let root = gegl_node_new();
            let source = |buffer: *mut GeglBuffer| {
                let node = node(root, c"gegl:buffer-source");
                gegl_node_set(node, c"buffer".as_ptr(), buffer, null::<c_void>());
                node
            };
            let mut below = source(layers.0[0]);
            let mut opacity = Vec::new();
            for (n, &buffer) in layers.0[1..].iter().enumerate() {
                let fade = node(root, c"gegl:opacity");
                let blend = node(root, modes[n % modes.len()]);
                if modes[n % modes.len()] != c"hadal:blend" {
                    gegl_node_set(blend, c"srgb".as_ptr(), srgb as i32, null::<c_void>());
                }
                connect(source(buffer), fade, c"input");
                connect(below, blend, c"input");
                connect(fade, blend, c"aux");
                opacity.push(fade);
                below = blend;
            }
            let curves = node(root, c"hadal:curves");
            connect(below, curves, c"input");
            let graph = Self { root, out: curves, opacity, curves };
            graph.set_curve(1.0);
            graph
        }
    }

    pub fn set_opacity(&self, layer: usize, value: f64) {
        unsafe { gegl_node_set(self.opacity[layer], c"value".as_ptr(), value, null::<c_void>()) }
    }

    /// The same gamma curve on all three channels.
    pub fn set_curve(&self, gamma: f32) {
        set_table(self.curves, |_, x| x.powf(gamma));
    }
}

impl Drop for Graph {
    fn drop(&mut self) {
        unsafe { g_object_unref(self.root as *mut c_void) }
    }
}

pub fn set_table(node: *mut GeglNode, f: impl Fn(usize, f32) -> f32) {
    let table: Vec<f32> =
        (0..3).flat_map(|c| (0..CURVE_POINTS).map(move |i| (c, i as f32 / (CURVE_POINTS - 1) as f32))).map(|(c, x)| f(c, x)).collect();
    unsafe {
        let bytes = g_bytes_new(table.as_ptr() as *const c_void, size_of_val(&table[..]) as _);
        gegl_node_set(node, c"table".as_ptr(), bytes, null::<c_void>());
        g_bytes_unref(bytes);
    }
}

pub fn configure(threads: i32) {
    unsafe {
        let config = gegl_config() as *mut c_void;
        g_object_set(config, c"threads".as_ptr(), threads, null::<c_void>());
    }
}

pub fn init() -> std::time::Duration {
    let start = std::time::Instant::now();
    unsafe {
        let config = gegl_config() as *mut c_void;
        // Before `gegl_init`, or GEGL leaves out its GPL-3.0-or-later operations.
        g_object_set(config, c"application-license".as_ptr(), c"GPL3".as_ptr(), null::<c_void>());
        gegl_init(null_mut(), null_mut());
        // No GPU path. No swap folder means memory; the value "RAM" also makes a folder of that name.
        g_object_set(config, c"use-opencl".as_ptr(), 0i32, c"swap".as_ptr(), null::<c_char>(), null::<c_void>());
    }
    crate::ops::register();
    start.elapsed()
}
