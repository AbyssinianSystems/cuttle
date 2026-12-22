// SPDX-FileCopyrightText: 2026 Abyssinian Systems
// SPDX-License-Identifier: GPL-3.0-or-later

//! Engine spike for cuttle#2. `engine-spike CASE`, one case per process so that memory and crashes
//! stay apart. Prints Markdown. See README.md for what each case answers.

mod brush;
mod doc;
mod ops;

#[allow(warnings, clippy::all)]
mod ffi {
    include!(concat!(env!("OUT_DIR"), "/bindings.rs"));
}

use doc::*;
use ffi::*;
use half::f16;
use std::ffi::{CStr, c_void};
use std::ptr::null;
use std::time::Instant;

const EDGE: i32 = 256;
const MODES: [&CStr; 4] = [c"svg:src-over", c"svg:screen", c"svg:overlay", c"hadal:blend"];

fn main() {
    let case = std::env::args().nth(1).unwrap_or_default();
    let started = init();
    match case.as_str() {
        "start" => start(started),
        "blend" => blend_modes(),
        "curves" => curves(),
        "native" => native(),
        "render" => render(),
        "scale" => preview_scale(),
        "own-graphs" => own_graphs(),
        "shared-graph" => shared_graph(),
        "brush" => brush_latency(),
        "seams" => seams(),
        "profile" => profile(),
        "bad-input" => bad_input(),
        _ => {
            eprintln!("cases: start blend curves render native scale own-graphs shared-graph brush seams profile bad-input");
            std::process::exit(2);
        }
    }
}

struct Times(Vec<f64>);

impl Times {
    fn of(runs: usize, mut f: impl FnMut(usize)) -> Self {
        let mut ms: Vec<f64> = (0..runs)
            .map(|i| {
                let t = Instant::now();
                f(i);
                t.elapsed().as_secs_f64() * 1e3
            })
            .collect();
        ms.sort_by(f64::total_cmp);
        Self(ms)
    }
    fn p50(&self) -> f64 {
        self.0[self.0.len() / 2]
    }
    fn p99(&self) -> f64 {
        self.0[(self.0.len() * 99).div_ceil(100) - 1]
    }
    fn max(&self) -> f64 {
        *self.0.last().unwrap()
    }
}

fn random(seed: &mut u32) -> f32 {
    *seed = seed.wrapping_mul(1664525).wrapping_add(1013904223);
    (*seed >> 8) as f32 / (1 << 24) as f32
}

fn proc_status(key: &str) -> String {
    let text = std::fs::read_to_string("/proc/self/status").unwrap_or_default();
    let kb = text.lines().find(|l| l.starts_with(key)).and_then(|l| l.split_whitespace().nth(1)?.parse::<u64>().ok());
    kb.map_or("n/a".into(), |k| format!("{} MB", k / 1024))
}

fn start(started: std::time::Duration) {
    let mut n = 0;
    unsafe { gegl_list_operations(&mut n) };
    println!("- start: {:.0} ms, {n} operations, {} resident", started.as_secs_f64() * 1e3, proc_status("VmRSS"));
}

/// A graph of one two-input operation over memory buffers.
fn run_pair(op: &CStr, srgb: Option<bool>, mode: Option<usize>, fmt: &CStr, b: &[[f32; 4]], s: &[[f32; 4]]) -> Vec<[f32; 4]> {
    let side = (b.len() as f64).sqrt() as i32;
    let r = rect(0, 0, side, side);
    let mut out = vec![[0f32; 4]; b.len()];
    unsafe {
        let graph = gegl_node_new();
        let source = |pixels: &[[f32; 4]]| {
            let buffer = gegl_buffer_new(&r, format(fmt));
            gegl_buffer_set(buffer, &r, 0, format(fmt), pixels.as_ptr() as *const c_void, 0);
            let n = node(graph, c"gegl:buffer-source");
            gegl_node_set(n, c"buffer".as_ptr(), buffer, null::<c_void>());
            g_object_unref(buffer as *mut c_void);
            n
        };
        let n = node(graph, op);
        if let Some(srgb) = srgb {
            gegl_node_set(n, c"srgb".as_ptr(), srgb as i32, null::<c_void>());
        }
        if let Some(mode) = mode {
            gegl_node_set(n, c"mode".as_ptr(), mode as i32, null::<c_void>());
        }
        connect(source(b), n, c"input");
        connect(source(s), n, c"aux");
        let bytes = std::slice::from_raw_parts_mut(out.as_mut_ptr() as *mut u8, size_of_val(&out[..]));
        blit(n, 1.0, r, format(fmt), bytes);
        g_object_unref(graph as *mut c_void);
    }
    out
}

fn worst(a: &[[f32; 4]], b: &[[f32; 4]]) -> f32 {
    a.iter()
        .zip(b)
        .flat_map(|(a, b)| (0..4).map(move |i| (a[i] - b[i]).abs()))
        .fold(0.0, |m, d| if d.is_nan() { f32::NAN } else { m.max(d) })
}

/// Blend modes against the W3C Compositing formulas, on random pixels.
fn blend_modes() {
    type F = fn(f32, f32) -> f32;
    fn hard(b: f32, s: f32) -> f32 {
        if s <= 0.5 { 2.0 * b * s } else { b + (2.0 * s - 1.0) - b * (2.0 * s - 1.0) }
    }
    let modes: [(&CStr, F); 11] = [
        (c"svg:src-over", |_, s| s),
        (c"gegl:multiply", |b, s| b * s),
        (c"svg:screen", |b, s| b + s - b * s),
        (c"svg:overlay", |b, s| hard(s, b)),
        (c"svg:darken", f32::min),
        (c"svg:lighten", f32::max),
        (c"svg:color-dodge", |b, s| {
            if b == 0.0 {
                0.0
            } else if s >= 1.0 {
                1.0
            } else {
                (b / (1.0 - s)).min(1.0)
            }
        }),
        (c"svg:color-burn", |b, s| {
            if b >= 1.0 {
                1.0
            } else if s <= 0.0 {
                0.0
            } else {
                1.0 - ((1.0 - b) / s).min(1.0)
            }
        }),
        (c"svg:hard-light", hard),
        (c"gegl:soft-light", |b, s| {
            let d = if b <= 0.25 { ((16.0 * b - 12.0) * b + 4.0) * b } else { b.sqrt() };
            if s <= 0.5 { b - (1.0 - 2.0 * s) * b * (1.0 - b) } else { b + (2.0 * s - 1.0) * (d - b) }
        }),
        (c"svg:difference", |b, s| (b - s).abs()),
    ];
    let pixels = |seed: u32, alpha: bool| -> Vec<[f32; 4]> {
        let mut seed = seed;
        (0..256 * 256)
            .map(|_| {
                let a = if alpha { random(&mut seed) } else { 1.0 };
                [random(&mut seed) * a, random(&mut seed) * a, random(&mut seed) * a, a]
            })
            .collect()
    };
    let formats = [c"RaGaBaA float", c"R~aG~aB~aA float"];
    println!("Worst channel error over 65,536 random pixels (1.0 = full scale):\n");
    println!("| Operation | Linear, opaque | Linear, alpha | sRGB, opaque | sRGB, alpha |\n| --- | --- | --- | --- | --- |");
    for (op, f) in modes {
        let has_srgb = op != c"gegl:multiply";
        let mut cells = vec![];
        for (srgb, fmt) in formats.iter().enumerate() {
            for alpha in [false, true] {
                let (b, s) = (pixels(1, alpha), pixels(2, alpha));
                let got = run_pair(op, has_srgb.then_some(srgb == 1), None, fmt, &b, &s);
                let want: Vec<_> =
                    b.iter().zip(&s).map(|(b, s)| ops::composite(*b, *s, |b, s| std::array::from_fn(|i| f(b[i], s[i])))).collect();
                cells.push(format!("{:.5}", worst(&got, &want)));
            }
        }
        println!("| `{}` | {} |", op.to_str().unwrap(), cells.join(" | "));
    }
    println!("\nRust operation `hadal:blend` through GEGL against the same function called directly (random pixels with alpha):\n");
    for (mode, name) in ops::MODES.iter().enumerate() {
        let (b, s) = (pixels(1, true), pixels(2, true));
        let got = run_pair(c"hadal:blend", None, Some(mode), formats[0], &b, &s);
        let want: Vec<_> = b.iter().zip(&s).map(|(b, s)| ops::composite(*b, *s, |b, s| ops::blend(mode, b, s))).collect();
        println!("- {name}: {:.6}", worst(&got, &want));
    }
}

/// Runs one operation over a red-green-blue ramp and returns the pixels.
fn run_filter(op: &CStr, set: impl Fn(*mut GeglNode)) -> Vec<[f32; 4]> {
    let fmt = format(c"RaGaBaA float");
    let r = rect(0, 0, 256, 1);
    let ramp: Vec<[f32; 4]> = (0..256).map(|i| [i as f32 / 255.0, 0.5, 1.0 - i as f32 / 255.0, 1.0]).collect();
    let mut out = vec![0u8; 256 * 16];
    unsafe {
        let graph = gegl_node_new();
        let buffer = gegl_buffer_new(&r, fmt);
        gegl_buffer_set(buffer, &r, 0, fmt, ramp.as_ptr() as *const c_void, 0);
        let source = node(graph, c"gegl:buffer-source");
        gegl_node_set(source, c"buffer".as_ptr(), buffer, null::<c_void>());
        let n = node(graph, op);
        set(n);
        connect(source, n, c"input");
        blit(n, 1.0, r, fmt, &mut out);
        g_object_unref(graph as *mut c_void);
        g_object_unref(buffer as *mut c_void);
    }
    out.as_chunks::<4>().0.as_chunks::<4>().0.iter().map(|p| p.map(f32::from_ne_bytes)).collect()
}

fn curves() {
    let out = run_filter(c"gegl:contrast-curve", |n| unsafe {
        let curve = gegl_curve_new(0.0, 1.0);
        for v in [0.0, 1.0] {
            gegl_curve_add_point(curve, v, v);
        }
        gegl_node_set(n, c"curve".as_ptr(), curve, null::<c_void>());
        g_object_unref(curve as *mut c_void);
    });
    let grey = out.iter().all(|p| (p[0] - p[1]).abs() < 1e-3 && (p[1] - p[2]).abs() < 1e-3);
    println!("- `gegl:contrast-curve`, straight-line curve: output is {}", if grey { "grey, colour is lost" } else { "coloured" });

    let gammas = [0.5f32, 1.0, 2.0];
    let out = run_filter(c"hadal:curves", |n| set_table(n, |c, x| x.powf(gammas[c])));
    let error = out
        .iter()
        .enumerate()
        .skip(8) // A square root bends too sharply near zero for a table of straight lines.
        .flat_map(|(i, p)| {
            let input = [i as f32 / 255.0, 0.5, 1.0 - i as f32 / 255.0];
            (0..3).map(move |c| (p[c] - input[c].powf(gammas[c])).abs())
        })
        .fold(0.0, f32::max);
    println!("- `hadal:curves` (Rust), another curve per channel: worst error {error:.6}");
}

fn tile_rects(width: i32, height: i32) -> Vec<GeglRectangle> {
    let steps = |n: i32| (0..n).step_by(EDGE as usize);
    steps(height).flat_map(|y| steps(width).map(move |x| rect(x, y, EDGE.min(width - x), EDGE.min(height - y)))).collect()
}

/// A full redraw after an edit, for each way to store and blend.
fn render() {
    let (w, h) = (3840, 2160);
    let cores = std::thread::available_parallelism().unwrap().get();
    let tiles = tile_rects(w, h);
    println!("3840 x 2160 redraw after an opacity change, {cores} cores, ms p50 / worst of 5:\n");
    println!(
        "| Layers | Blending | Storage | Output | One region, GEGL threads | 256 px tiles, GEGL threads | 256 px tiles, own workers |\n| --- | --- | --- | --- | --- | --- | --- |"
    );
    let float = c"RaGaBaA float";
    // `R'G'B'A` is sRGB. The other three hold numbers that GEGL takes as linear and never re-encodes.
    let rows = [
        (5, true, c"R'G'B'A u8", c"R'G'B'A u8"),
        (5, false, c"R'G'B'A u8", c"R'G'B'A u8"),
        (5, false, c"RaGaBaA half", float),
        (5, false, c"RGBA u8", c"RGBA u8"),
        (5, false, float, float),
        (20, false, float, float),
    ];
    for (count, perceptual, storage, output) in rows {
        let layers = Layers::new(count, w, h, storage);
        let graph = Graph::new(&layers, &MODES[..3], perceptual);
        let mut out = vec![0u8; (w * h * 16) as usize];
        let mut tile = vec![0u8; (EDGE * EDGE * 16) as usize];
        configure(cores as i32);
        let whole = Times::of(5, |i| {
            graph.set_opacity(0, 0.3 + i as f64 * 0.02);
            blit(graph.out, 1.0, rect(0, 0, w, h), format(output), &mut out);
        });
        let tiled = Times::of(5, |i| {
            graph.set_opacity(0, 0.31 + i as f64 * 0.02);
            tiles.iter().for_each(|r| blit(graph.out, 1.0, *r, format(output), &mut tile));
        });
        configure(1);
        let graphs: Vec<_> = (0..cores).map(|_| Graph::new(&layers, &MODES[..3], perceptual)).collect();
        let workers = Times::of(5, |i| {
            in_parallel(&graphs, &tiles, |graph, _, r| {
                graph.set_opacity(0, 0.32 + i as f64 * 0.02);
                TILE.with_borrow_mut(|tile| blit(graph.out, 1.0, *r, format(output), tile));
            });
        });
        let show = |t: &Times| format!("{:.0} / {:.0}", t.p50(), t.max());
        println!(
            "| {count} | {} | `{}` | `{}` | {} | {} | {} |",
            if perceptual { "sRGB" } else { "linear" },
            storage.to_str().unwrap(),
            output.to_str().unwrap(),
            show(&whole),
            show(&tiled),
            show(&workers)
        );
    }
}

thread_local! {
    static TILE: std::cell::RefCell<Vec<u8>> = std::cell::RefCell::new(vec![0; (EDGE * EDGE * 16) as usize]);
}

/// Runs `f` for every tile, one thread for each item of `workers`.
fn in_parallel<W: Send>(workers: &[W], tiles: &[GeglRectangle], f: impl Fn(&W, usize, &GeglRectangle) + Sync) {
    struct Owned<'a, W>(&'a W);
    // SAFETY: each worker goes to exactly one thread, which is the only one to use it.
    unsafe impl<W: Send> Send for Owned<'_, W> {}
    let next = std::sync::atomic::AtomicUsize::new(0);
    std::thread::scope(|s| {
        for worker in workers {
            let (worker, next, f) = (Owned(worker), &next, &f);
            s.spawn(move || {
                let worker = { worker }.0;
                while let k = next.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
                    && let Some(r) = tiles.get(k)
                {
                    f(worker, k, r);
                }
            });
        }
    });
}

/// The same five layers in plain Rust, to know what the machine can do.
fn native() {
    let (w, h) = (3840usize, 2160usize);
    let cores = std::thread::available_parallelism().unwrap().get();
    let tiles = tile_rects(w as i32, h as i32);
    println!(
        "The same redraw in plain Rust (sRGB blending, premultiplied floats, same modes, opacity and curves), ms p50 / worst of 10:\n"
    );
    println!("| Layers | 1 thread | {cores} threads |\n| --- | --- | --- |");
    for count in [5, 20] {
        let layers: Vec<Vec<[f32; 4]>> = (0..count)
            .map(|n| {
                (0..w * h)
                    .map(|i| {
                        let a = if n == 0 { 1.0 } else { (i % w) as f32 / w as f32 };
                        [a * (i % 97) as f32 / 97.0, a * 0.5, a * (i % 31) as f32 / 31.0, a]
                    })
                    .collect()
            })
            .collect();
        let table: Vec<f32> = (0..ops::CURVE_POINTS).map(|i| (i as f32 / (ops::CURVE_POINTS - 1) as f32).powf(1.1)).collect();
        let draw = |opacity: f32, r: &GeglRectangle, out: &mut [[f32; 4]]| {
            for y in 0..r.height as usize {
                let at = (r.y as usize + y) * w + r.x as usize;
                let out = &mut out[y * EDGE as usize..][..r.width as usize];
                out.copy_from_slice(&layers[0][at..][..r.width as usize]);
                for (n, layer) in layers[1..].iter().enumerate() {
                    let fade = if n == 0 { opacity } else { 1.0 };
                    let faded = |s: &[f32; 4]| s.map(|v| v * fade);
                    let pixels = out.iter_mut().zip(&layer[at..][..r.width as usize]);
                    match n % 3 {
                        0 => pixels.for_each(|(b, s)| {
                            let s = faded(s);
                            *b = std::array::from_fn(|i| s[i] + b[i] * (1.0 - s[3]));
                        }),
                        1 => pixels.for_each(|(b, s)| {
                            let s = faded(s);
                            *b = std::array::from_fn(|i| s[i] + b[i] - s[i] * b[i]);
                        }),
                        _ => pixels.for_each(|(b, s)| {
                            let s = faded(s);
                            let (ab, a_s) = (b[3], s[3]);
                            *b = std::array::from_fn(|i| {
                                let low = 2.0 * s[i] * b[i];
                                let high = ab * a_s - 2.0 * (ab - b[i]) * (a_s - s[i]);
                                let mixed = if 2.0 * b[i] <= ab { low } else { high };
                                if i == 3 { ab + a_s - ab * a_s } else { mixed + s[i] * (1.0 - ab) + b[i] * (1.0 - a_s) }
                            });
                        }),
                    }
                }
                out.iter_mut().for_each(|p| *p = ops::curve(*p, |_| &table));
            }
        };
        let mut cells = vec![];
        for workers in [1, cores] {
            let times = Times::of(10, |i| {
                in_parallel(&vec![(); workers], &tiles, |_, _, r| {
                    TILE.with_borrow_mut(|tile| {
                        // SAFETY: the buffer holds 256 x 256 pixels of 16 bytes, and floats have no invalid bits.
                        let (_, out, _) = unsafe { tile.align_to_mut::<[f32; 4]>() };
                        draw(0.3 + i as f32 * 0.02, r, out);
                        std::hint::black_box(out);
                    });
                });
            });
            cells.push(format!("{:.0} / {:.0}", times.p50(), times.max()));
        }
        println!("| {count} | {} |", cells.join(" | "));
    }
}

/// A slider preview of a 33 MP document in a smaller view: through GEGL's scaling, with and without
/// its reduced-size rendering, and over layers that were scaled down beforehand.
fn preview_scale() {
    let (w, h) = (7680, 4320);
    let cores = std::thread::available_parallelism().unwrap().get();
    let (bytes, float) = (c"RGBA u8", c"RaGaBaA float");
    println!("33 MP, 5 layers, whole view after a curve change, ms p50 / worst of 5 (20 in the last column):\n");
    println!("| View | GEGL scaling | With `mipmap-rendering` | Layers scaled beforehand |\n| --- | --- | --- | --- |");
    let layers = Layers::new(5, w, h, bytes);
    let graph = Graph::new(&layers, &MODES[..3], false);
    for divide in [2, 4, 8] {
        let (sw, sh) = (w / divide, h / divide);
        let mut out = vec![0u8; (sw * sh * 16) as usize];
        let mut cells = vec![];
        for mipmap in [0i32, 1] {
            configure(cores as i32);
            unsafe { g_object_set(gegl_config() as *mut c_void, c"mipmap-rendering".as_ptr(), mipmap, null::<c_void>()) };
            let times = Times::of(5, |i| {
                graph.set_curve(0.6 + (i as i32 + mipmap * 7) as f32 * 0.03);
                blit(graph.out, 1.0 / divide as f64, rect(0, 0, sw, sh), format(bytes), &mut out);
            });
            cells.push(format!("{:.0} / {:.0}", times.p50(), times.max()));
        }
        unsafe { g_object_set(gegl_config() as *mut c_void, c"mipmap-rendering".as_ptr(), 0i32, null::<c_void>()) };
        configure(1);
        let small = Layers::new(5, sw, sh, float);
        let graphs: Vec<_> = (0..cores).map(|_| Graph::new(&small, &MODES[..3], false)).collect();
        let times = Times::of(20, |i| {
            for graph in &graphs {
                graph.set_curve(0.6 + i as f32 * 0.03);
            }
            in_parallel(&graphs, &tile_rects(sw, sh), |graph, _, r| {
                TILE.with_borrow_mut(|tile| blit(graph.out, 1.0, *r, format(float), tile));
            });
        });
        cells.push(format!("{:.0} / {:.0}", times.p50(), times.max()));
        println!("| {sw} x {sh} | {} |", cells.join(" | "));
    }
}

/// Workers with a graph each, over the same pixel buffers: is the result right?
fn own_graphs() {
    configure(1);
    let layers = Layers::new(5, 1024, 1024, c"RGBA u8");
    let tiles = tile_rects(1024, 1024);
    let graphs: Vec<_> = (0..4).map(|_| Graph::new(&layers, &MODES, false)).collect();
    let draw = |graph: &Graph, r: &GeglRectangle| {
        let mut out = vec![0u8; (r.width * r.height * 4) as usize];
        blit(graph.out, 1.0, *r, format(c"RGBA u8"), &mut out);
        out
    };
    let reference: Vec<_> = tiles.iter().map(|r| draw(&graphs[0], r)).collect();
    let wrong = std::sync::atomic::AtomicUsize::new(0);
    for _ in 0..50 {
        in_parallel(&graphs, &tiles, |graph, k, r| {
            wrong.fetch_add((draw(graph, r) != reference[k]) as usize, std::sync::atomic::Ordering::Relaxed);
        });
    }
    println!("- four threads, a graph each, 800 tiles: {} with wrong pixels", wrong.into_inner());
}

/// Several threads on one graph. GEGL does not promise this works; the case shows what happens.
fn shared_graph() {
    configure(1);
    let layers = Layers::new(5, 1024, 1024, c"RGBA u8");
    let graph = Graph::new(&layers, &MODES, false);
    let tiles = tile_rects(1024, 1024);
    let draw = |node: usize| -> Vec<Vec<u8>> {
        tiles
            .iter()
            .map(|r| {
                let mut out = vec![0u8; (EDGE * EDGE * 8) as usize];
                blit(node as *mut GeglNode, 1.0, *r, format(c"RaGaBaA half"), &mut out);
                out
            })
            .collect()
    };
    let node = graph.out as usize;
    let reference = draw(node);
    let wrong: usize = std::thread::scope(|s| {
        let runs: Vec<_> = (0..4).map(|_| s.spawn(|| (0..50).filter(|_| draw(node) != reference).count())).collect();
        runs.into_iter().map(|r| r.join().unwrap()).sum()
    });
    println!("- four threads on one graph, 200 renders: {wrong} with wrong pixels");
}

/// One 60 Hz frame of painting: two pointer events, dabs, copy into the layer, redraw dirty tiles.
fn brush_latency() {
    let cores = std::thread::available_parallelism().unwrap().get();
    configure(1);
    let (w, h) = (3840, 2160);
    println!("5 layers, painting on the top one, 300 frames of two events each, a graph per core, ms p50 / p99:\n");
    println!(
        "| Radius | Mixing | Dabs | Copy to GEGL | Redraw dirty tiles | Whole frame | Dirty tiles (mean) |\n| --- | --- | --- | --- | --- | --- | --- |"
    );
    for (radius, pigment) in [(10.0, false), (50.0, false), (50.0, true), (100.0, false), (250.0, false), (250.0, true)] {
        let layers = Layers::new(5, w, h, c"RaGaBaA float");
        let graphs: Vec<_> = (0..cores).map(|_| Graph::new(&layers, &MODES[..3], false)).collect();
        let top = layers.0[4];
        unsafe { gegl_buffer_clear(top, &rect(0, 0, w, h)) };
        let mut surface = brush::Surface::new(w as usize, h as usize, true);
        let brush = brush::Brush::new(radius, 0.8, pigment);
        let (cols, rows) = surface.size();
        let edge = brush::TILE as i32;
        let mut pixels = vec![[0f32; 4]; brush::TILE * brush::TILE];
        let (mut dabs, mut copies, mut redraws, mut dirty) = (vec![], vec![], vec![], 0);
        let frames = Times::of(300, |frame| {
            // About 1,700 px a second, along a wave, with changing pressure.
            let at = |n: usize| {
                let t = n as f32 / 600.0;
                (300.0 + 3200.0 * t, 1080.0 + 600.0 * (t * 12.0).sin(), 0.5 + 0.5 * (t * 30.0).sin(), 1.0 / 120.0)
            };
            let t0 = Instant::now();
            let rects = surface.stroke(&brush, &[at(frame * 2), at(frame * 2 + 1)]);
            let t1 = Instant::now();
            let mut touched = std::collections::BTreeSet::new();
            for r in &rects {
                let (x0, y0) = (r.x.max(0) / edge, r.y.max(0) / edge);
                let (x1, y1) = ((r.x + r.width - 1) / edge, (r.y + r.height - 1) / edge);
                for y in y0..=y1.min(rows as i32 - 1) {
                    for x in x0..=x1.min(cols as i32 - 1) {
                        surface.read(x as usize, y as usize, &mut pixels);
                        let r = rect(x * edge, y * edge, edge, edge);
                        unsafe { gegl_buffer_set(top, &r, 0, format(c"RaGaBaA float"), pixels.as_ptr() as *const c_void, 0) };
                        touched.insert((y * edge / EDGE, x * edge / EDGE));
                    }
                }
            }
            let t2 = Instant::now();
            let touched: Vec<_> = touched.iter().map(|(y, x)| rect(x * EDGE, y * EDGE, EDGE, EDGE)).collect();
            in_parallel(&graphs, &touched, |graph, _, r| {
                TILE.with_borrow_mut(|tile| blit(graph.out, 1.0, *r, format(c"RaGaBaA float"), tile));
            });
            dirty += touched.len();
            let ms = |a: Instant, b: Instant| (b - a).as_secs_f64() * 1e3;
            dabs.push(ms(t0, t1));
            copies.push(ms(t1, t2));
            redraws.push(ms(t2, Instant::now()));
        });
        let show = |mut v: Vec<f64>| {
            v.sort_by(f64::total_cmp);
            let t = Times(v);
            format!("{:.1} / {:.1}", t.p50(), t.p99())
        };
        println!(
            "| {radius} | {} | {} | {} | {} | {:.1} / {:.1} | {:.1} |",
            if pigment { "spectral" } else { "normal" },
            show(dabs),
            show(copies),
            show(redraws),
            frames.p50(),
            frames.p99(),
            dirty as f64 / 300.0
        );
    }
    let paint = |threads| {
        let mut surface = brush::Surface::new(1024, 1024, threads);
        let brush = brush::Brush::new(80.0, 0.6, false);
        for i in 0..100 {
            surface.stroke(&brush, &[(100.0 + i as f32 * 8.0, 500.0, 0.7, 1.0 / 120.0)]);
        }
        surface
    };
    let (a, b, c) = (paint(true), paint(true), paint(false));
    println!("\n- same stroke twice: pixels {}", if a.same_pixels(&b) { "identical" } else { "differ" });
    println!("- same stroke with and without threads: pixels {}", if a.same_pixels(&c) { "identical" } else { "differ" });
}

/// Tiles rendered one by one must equal one render of the whole, also through a blur.
fn seams() {
    configure(4);
    let layers = Layers::new(3, 1024, 1024, c"RGBA u8");
    let graph = Graph::new(&layers, &MODES, false);
    let blur = unsafe { node(gegl_node_get_parent(graph.out), c"gegl:gaussian-blur") };
    unsafe { gegl_node_set(blur, c"std-dev-x".as_ptr(), 12.0f64, c"std-dev-y".as_ptr(), 12.0f64, null::<c_void>()) };
    connect(graph.out, blur, c"input");
    let fmt = format(c"RaGaBaA half");
    for (name, node) in [("layers and curves", graph.out), ("the same, then a 12 px blur", blur)] {
        let mut whole = vec![0u8; 1024 * 1024 * 8];
        blit(node, 1.0, rect(0, 0, 1024, 1024), fmt, &mut whole);
        let mut worst = 0f32;
        for r in tile_rects(1024, 1024) {
            let mut tile = vec![0u8; (EDGE * EDGE * 8) as usize];
            blit(node, 1.0, r, fmt, &mut tile);
            for y in 0..EDGE as usize {
                let row = EDGE as usize * 8;
                let at = ((r.y as usize + y) * 1024 + r.x as usize) * 8;
                for (a, b) in tile[y * row..][..row].as_chunks::<2>().0.iter().zip(whole[at..][..row].as_chunks::<2>().0) {
                    worst = worst.max((f16::from_ne_bytes(*a).to_f32() - f16::from_ne_bytes(*b).to_f32()).abs());
                }
            }
        }
        println!("- {name}: worst difference between tiles and one render {worst:.6}");
    }
}

/// An ICC profile through babl: write Adobe RGB out as a profile, read it back, convert a colour.
fn profile() {
    unsafe {
        let named = babl_space(c"Adobish".as_ptr());
        let mut length = 0;
        let icc = babl_space_get_icc(named, &mut length);
        let mut error = null();
        let intent = BABL_ICC_INTENT_RELATIVE_COLORIMETRIC;
        let read = babl_space_from_icc(icc, length, intent, &mut error);
        assert!(error.is_null() && !read.is_null());
        let from = babl_format_with_space(c"R'G'B' float".as_ptr(), read);
        let fish = babl_fish(from as *const c_void, format(c"R'G'B' float") as *const c_void);
        let (green, mut srgb) = ([0.5f32, 0.6, 0.4], [0f32; 3]);
        babl_process(fish, green.as_ptr() as *const c_void, srgb.as_mut_ptr() as *mut c_void, 1);
        println!("- {length} byte profile read back; (0.5, 0.6, 0.4) in it is {srgb:.4?} in sRGB");
        let junk = [7u8; 300];
        let bad = babl_space_from_icc(junk.as_ptr() as *const _, junk.len() as i32, intent, &mut error);
        println!("- junk profile: space is null: {}, error: {:?}", bad.is_null(), (!error.is_null()).then(|| CStr::from_ptr(error)));
    }
}

/// What GEGL does with requests an adapter should have refused.
fn bad_input() {
    unsafe {
        let graph = gegl_node_new();
        let unknown = node(graph, c"gegl:no-such-operation");
        let name = gegl_node_get_operation(unknown);
        println!(
            "- unknown operation: node {}, `gegl_has_operation` says {}",
            if name.is_null() { "has no operation".into() } else { format!("became {:?}", CStr::from_ptr(name)) },
            gegl_has_operation(c"gegl:no-such-operation".as_ptr()) != 0
        );
        let fade = node(graph, c"gegl:opacity");
        for value in [50.0f64, f64::NAN] {
            gegl_node_set(fade, c"value".as_ptr(), value, null::<c_void>());
            let mut got = 0f64;
            gegl_node_get(fade, c"value".as_ptr(), &mut got as *mut f64, null::<c_void>());
            println!("- opacity set to {value}: GEGL kept {got}");
        }
        gegl_node_set(fade, c"no-such-property".as_ptr(), 1.0f64, null::<c_void>());
        println!("- unknown property: still running");
    }
}
