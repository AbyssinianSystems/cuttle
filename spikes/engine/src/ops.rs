// SPDX-FileCopyrightText: 2026 Abyssinian Systems
// SPDX-License-Identifier: GPL-3.0-or-later

//! GEGL operations written in Rust, for what GEGL does not have: per-channel curves (its own
//! `gegl:contrast-curve` works on grey only) and the blend modes it lacks. Each is a GObject
//! subclass, registered at run time.

use crate::ffi::*;
use std::ffi::{CStr, c_int, c_long, c_void};
use std::mem::size_of;
use std::ptr::{null, null_mut};

pub const CURVE_POINTS: usize = 1024;

pub const MODES: [&str; 6] = ["multiply", "linear-burn", "hue", "saturation", "color", "luminosity"];

/// The blend function B(backdrop, source) of W3C Compositing, on unpremultiplied colour.
pub fn blend(mode: usize, cb: [f32; 3], cs: [f32; 3]) -> [f32; 3] {
    match mode {
        0 => std::array::from_fn(|i| cb[i] * cs[i]),
        1 => std::array::from_fn(|i| (cb[i] + cs[i] - 1.0).max(0.0)),
        2 => set_lum(set_sat(cs, sat(cb)), lum(cb)),
        3 => set_lum(set_sat(cb, sat(cs)), lum(cb)),
        4 => set_lum(cs, lum(cb)),
        _ => set_lum(cb, lum(cs)),
    }
}

fn lum(c: [f32; 3]) -> f32 {
    0.3 * c[0] + 0.59 * c[1] + 0.11 * c[2]
}

fn sat(c: [f32; 3]) -> f32 {
    c[0].max(c[1]).max(c[2]) - c[0].min(c[1]).min(c[2])
}

fn set_lum(c: [f32; 3], l: f32) -> [f32; 3] {
    let d = l - lum(c);
    let c = c.map(|v| v + d);
    let l = lum(c);
    let (n, x) = (c[0].min(c[1]).min(c[2]), c[0].max(c[1]).max(c[2]));
    c.map(|mut v| {
        if n < 0.0 {
            v = l + (v - l) * l / (l - n);
        }
        if x > 1.0 {
            v = l + (v - l) * (1.0 - l) / (x - l);
        }
        v
    })
}

fn set_sat(c: [f32; 3], s: f32) -> [f32; 3] {
    let (n, x) = (c[0].min(c[1]).min(c[2]), c[0].max(c[1]).max(c[2]));
    if x > n { c.map(|v| (v - n) * s / (x - n)) } else { [0.0; 3] }
}

/// Both operations work in GEGL's usual blending format, so a graph in that format converts nothing.
/// They use the numbers as they are: a document that blends in sRGB stores sRGB numbers under it.
unsafe fn source_format(op: *mut GeglOperation) -> *const Babl {
    unsafe { babl_format_with_space(c"RaGaBaA float".as_ptr(), gegl_operation_get_source_space(op, c"input".as_ptr())) }
}

// hadal:curves: one 1D table for each of R, G and B, sampled evenly over 0..1.

#[repr(C)]
struct Curves {
    parent: GeglOperationPointFilter,
    table: *mut GBytes,
}

/// Looks up each colour channel of a premultiplied pixel in its table of `CURVE_POINTS`.
#[inline(always)]
pub fn curve<'a>(p: [f32; 4], table: impl Fn(usize) -> &'a [f32]) -> [f32; 4] {
    let un = if p[3] > 0.0 { 1.0 / p[3] } else { 0.0 };
    std::array::from_fn(|c| {
        if c == 3 {
            return p[3];
        }
        let x = (p[c] * un).clamp(0.0, 1.0) * (CURVE_POINTS - 1) as f32;
        let k = (x as usize).min(CURVE_POINTS - 2);
        let t = table(c);
        (t[k] + (t[k + 1] - t[k]) * (x - k as f32)) * p[3]
    })
}

unsafe extern "C" fn curves_prepare(op: *mut GeglOperation) {
    unsafe {
        let format = source_format(op);
        gegl_operation_set_format(op, c"input".as_ptr(), format);
        gegl_operation_set_format(op, c"output".as_ptr(), format);
    }
}

unsafe extern "C" fn curves_process(
    op: *mut GeglOperation,
    input: *mut c_void,
    out: *mut c_void,
    n: c_long,
    _roi: *const GeglRectangle,
    _level: c_int,
) -> c_int {
    // SAFETY: GEGL passes `n` pixels of the format set in `curves_prepare`, and the property setter
    // only stores tables of three channels.
    unsafe {
        let input = std::slice::from_raw_parts(input as *const [f32; 4], n as usize);
        let out = std::slice::from_raw_parts_mut(out as *mut [f32; 4], n as usize);
        let table = (*(op as *mut Curves)).table;
        if table.is_null() {
            out.copy_from_slice(input);
            return 1;
        }
        let table = &*(g_bytes_get_data(table, null_mut()) as *const [[f32; CURVE_POINTS]; 3]);
        for (o, &i) in out.iter_mut().zip(input) {
            *o = curve(i, |c| &table[c]);
        }
    }
    1
}

unsafe extern "C" fn curves_set(object: *mut GObject, _id: u32, value: *const GValue, _spec: *mut GParamSpec) {
    unsafe {
        let this = object as *mut Curves;
        let table = g_value_dup_boxed(value) as *mut GBytes;
        if !table.is_null() && g_bytes_get_size(table) as usize != 3 * CURVE_POINTS * size_of::<f32>() {
            g_bytes_unref(table);
            return;
        }
        if !(*this).table.is_null() {
            g_bytes_unref((*this).table);
        }
        (*this).table = table;
    }
}

unsafe extern "C" fn curves_get(object: *mut GObject, _id: u32, value: *mut GValue, _spec: *mut GParamSpec) {
    unsafe { g_value_set_boxed(value, (*(object as *mut Curves)).table as *const c_void) }
}

unsafe extern "C" fn curves_class_init(class: *mut c_void, _data: *mut c_void) {
    unsafe {
        let object = &mut *(class as *mut GObjectClass);
        object.set_property = Some(curves_set);
        object.get_property = Some(curves_get);
        (*(class as *mut GeglOperationClass)).prepare = Some(curves_prepare);
        (*(class as *mut GeglOperationPointFilterClass)).process = Some(curves_process);
        let spec = g_param_spec_boxed(c"table".as_ptr(), null(), null(), g_bytes_get_type(), G_PARAM_READABLE | G_PARAM_WRITABLE);
        g_object_class_install_property(object, 1, spec);
        gegl_operation_class_set_key(class as *mut GeglOperationClass, c"name".as_ptr(), c"hadal:curves".as_ptr());
    }
}

// hadal:blend: composites `aux` over `input` with one of `MODES`.

#[repr(C)]
struct Blend {
    parent: GeglOperationPointComposer,
    mode: c_int,
}

unsafe extern "C" fn blend_prepare(op: *mut GeglOperation) {
    unsafe {
        let format = source_format(op);
        for pad in [c"input", c"aux", c"output"] {
            gegl_operation_set_format(op, pad.as_ptr(), format);
        }
    }
}

unsafe extern "C" fn blend_process(
    op: *mut GeglOperation,
    input: *mut c_void,
    aux: *mut c_void,
    out: *mut c_void,
    n: c_long,
    _roi: *const GeglRectangle,
    _level: c_int,
) -> c_int {
    // SAFETY: GEGL passes `n` pixels of the format set in `blend_prepare`; `aux` and `input` are
    // null when nothing is connected.
    unsafe {
        let n = n as usize;
        let out = std::slice::from_raw_parts_mut(out as *mut [f32; 4], n);
        if input.is_null() || aux.is_null() {
            let only = if input.is_null() { aux } else { input };
            if only.is_null() {
                out.fill([0.0; 4]);
            } else {
                std::ptr::copy(only as *const [f32; 4], out.as_mut_ptr(), n);
            }
            return 1;
        }
        let (b, s) = (input as *const [f32; 4], aux as *const [f32; 4]);
        let mode = (*(op as *mut Blend)).mode as usize;
        for (k, o) in out.iter_mut().enumerate() {
            // Read before writing: GEGL may composite in place.
            *o = composite(*b.add(k), *s.add(k), |cb, cs| blend(mode, cb, cs));
        }
    }
    1
}

/// W3C source-over with a blend function, on premultiplied pixels.
pub fn composite(b: [f32; 4], s: [f32; 4], f: impl Fn([f32; 3], [f32; 3]) -> [f32; 3]) -> [f32; 4] {
    let (ab, a_s) = (b[3], s[3]);
    let un = |c: [f32; 4]| -> [f32; 3] { std::array::from_fn(|i| if c[3] > 0.0 { c[i] / c[3] } else { 0.0 }) };
    let mixed = f(un(b), un(s));
    std::array::from_fn(|i| if i == 3 { ab + a_s - ab * a_s } else { s[i] * (1.0 - ab) + b[i] * (1.0 - a_s) + ab * a_s * mixed[i] })
}

unsafe extern "C" fn blend_set(object: *mut GObject, _id: u32, value: *const GValue, _spec: *mut GParamSpec) {
    unsafe { (*(object as *mut Blend)).mode = g_value_get_int(value) }
}

unsafe extern "C" fn blend_get(object: *mut GObject, _id: u32, value: *mut GValue, _spec: *mut GParamSpec) {
    unsafe { g_value_set_int(value, (*(object as *mut Blend)).mode) }
}

unsafe extern "C" fn blend_class_init(class: *mut c_void, _data: *mut c_void) {
    unsafe {
        let object = &mut *(class as *mut GObjectClass);
        object.set_property = Some(blend_set);
        object.get_property = Some(blend_get);
        (*(class as *mut GeglOperationClass)).prepare = Some(blend_prepare);
        (*(class as *mut GeglOperationPointComposerClass)).process = Some(blend_process);
        let flags = G_PARAM_READABLE | G_PARAM_WRITABLE;
        let spec = g_param_spec_int(c"mode".as_ptr(), null(), null(), 0, MODES.len() as c_int - 1, 0, flags);
        g_object_class_install_property(object, 1, spec);
        gegl_operation_class_set_key(class as *mut GeglOperationClass, c"name".as_ptr(), c"hadal:blend".as_ptr());
    }
}

/// Registers both operations. Call once, after `gegl_init`.
pub fn register() {
    // SAFETY: the class and instance sizes are those of the structs the callbacks cast to, and
    // each struct starts with its parent type's.
    unsafe {
        let register = |parent, name: &CStr, class_size: usize, init: GClassInitFunc, size: usize| {
            let kind = g_type_register_static_simple(parent, name.as_ptr(), class_size as u32, init, size as u32, None, 0);
            // GEGL learns of an operation when its class is first created.
            g_type_class_ref(kind);
        };
        register(
            gegl_operation_point_filter_get_type(),
            c"HadalCurves",
            size_of::<GeglOperationPointFilterClass>(),
            Some(curves_class_init),
            size_of::<Curves>(),
        );
        register(
            gegl_operation_point_composer_get_type(),
            c"HadalBlend",
            size_of::<GeglOperationPointComposerClass>(),
            Some(blend_class_init),
            size_of::<Blend>(),
        );
    }
}
