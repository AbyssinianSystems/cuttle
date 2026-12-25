// SPDX-FileCopyrightText: 2026 Abyssinian Systems
// SPDX-License-Identifier: GPL-3.0-or-later

//! Tyrian through the shell, with the real engines in process. Pixels are compared with the raster
//! port's reference compositor.

use abyss_hadal_adapter_image::ImageEngine;
use abyss_hadal_adapter_raster::RasterEngine as Adapter;
use abyss_hadal_core::{Config, DeviceChoice, EngineHealth, EngineState, Invocation, Shell, Value};
use abyss_hadal_port_image::ImagePort;
use abyss_hadal_port_image_host::ImageHost;
use abyss_hadal_port_raster::{BlendMode, ColorSpace, Depth, DocSpec, LayerId, Plane, RasterPort, Reply, Request, TILE};
use abyss_hadal_port_raster_conformance::reference::{Tiles, composite, unpremultiply};
use abyss_hadal_tyrian::{BACKGROUND, EngineLaunch, Layers, Tyrian};
use port_harness::adapter::{Handler, RequestCtx};
use port_harness::supervisor::Launch;
use port_harness::{Hello, PortError};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

const W: u32 = 300;
const H: u32 = 270;

/// What the adapter was asked. With `hang`, it is stuck on the next edit for longer than its deadline of
/// 10 seconds, so that the supervisor starts another. While `broken`, every adapter that starts is refused.
#[derive(Default)]
struct Watch {
    asked: Mutex<Vec<&'static str>>,
    hang: AtomicBool,
    broken: AtomicBool,
}

impl Watch {
    fn take(&self) -> Vec<&'static str> {
        std::mem::take(&mut self.asked.lock().unwrap())
    }
    fn count(&self, what: &str) -> usize {
        self.asked.lock().unwrap().iter().filter(|a| **a == what).count()
    }
}

struct Watched(Adapter, Arc<Watch>);

impl Handler<RasterPort> for Watched {
    fn hello(&self) -> Hello {
        self.0.hello()
    }
    fn handle(&self, req: Request, ctx: &RequestCtx<'_, RasterPort>) -> Result<Reply, PortError> {
        let name = match &req {
            Request::SetDocument { .. } => "document",
            Request::ApplyDelta { .. } => "delta",
            Request::WriteTile { .. } => "write",
            Request::RenderTile { .. } => "render",
            Request::Close { .. } => "close",
            _ => "other",
        };
        self.1.asked.lock().unwrap().push(name);
        if name == "delta" && self.1.hang.swap(false, Ordering::SeqCst) {
            std::thread::sleep(Duration::from_secs(12));
        }
        self.0.handle(req, ctx)
    }
}

fn images() -> Arc<ImageHost> {
    let launch = || Launch::InProcess(Arc::new(|| Box::new(ImageEngine::new(false, None)) as Box<dyn Handler<ImagePort>>));
    Arc::new(ImageHost::new(move || Ok(launch())))
}

fn shell() -> (Shell, Arc<Watch>) {
    let watch = Arc::new(Watch::default());
    let seen = watch.clone();
    let launch = EngineLaunch::Custom(Arc::new(move || {
        let seen = seen.clone();
        Launch::InProcess(Arc::new(move || {
            let fake_major = seen.broken.load(Ordering::SeqCst).then_some(99);
            Box::new(Watched(Adapter::new(false, fake_major), seen.clone())) as Box<dyn Handler<RasterPort>>
        }))
    }));
    let (s, warning) = Shell::new(Config::default(), vec![Box::new(Tyrian::new(launch, images()))]);
    assert_eq!(warning, None);
    (s, watch)
}

/// A 16-bit picture with soft alpha, bigger than one tile each way.
fn sample(x: u32, y: u32) -> [u16; 4] {
    [(x * 218) as u16, (y * 242) as u16, ((x ^ y) * 100) as u16, if (x / 40 + y / 40).is_multiple_of(3) { 20_000 } else { 65_535 }]
}

fn picture(dir: &Path) -> PathBuf {
    let path = dir.join("in.png");
    let mut e = png::Encoder::new(std::fs::File::create(&path).unwrap(), W, H);
    e.set_color(png::ColorType::Rgba);
    e.set_depth(png::BitDepth::Sixteen);
    let px: Vec<u8> = (0..H).flat_map(|y| (0..W).flat_map(move |x| sample(x, y))).flat_map(u16::to_be_bytes).collect();
    e.write_header().unwrap().write_image_data(&px).unwrap();
    path
}

fn text(v: impl Into<String>) -> Value {
    Value::Text(v.into())
}
fn cmd(id: &str, args: &[(&str, Value)]) -> Invocation {
    args.iter().fold(Invocation::new(id), |i, (k, v)| i.arg(k, v.clone()))
}
fn run(s: &mut Shell, id: &str, args: &[(&str, Value)]) -> String {
    s.run(&cmd(id, args)).unwrap_or_else(|e| panic!("{id}: {e}"))
}
fn open(s: &mut Shell, path: &Path) {
    run(s, "file.open", &[("path", text(path.to_str().unwrap()))]);
}
fn layers(s: &Shell) -> &Layers {
    s.active_doc().unwrap().state_as::<Layers>().expect("a Tyrian document")
}
fn ids(s: &Shell) -> Vec<u64> {
    layers(s).entries().iter().map(|e| e.layer.id.0).collect()
}

fn shown(s: &Shell) -> Vec<[u8; 4]> {
    let image = s.active_doc().unwrap().image().expect("pixels");
    assert_eq!(image.size(), [f64::from(W), f64::from(H)]);
    (0..H).flat_map(|y| (0..W).map(move |x| (x, y))).map(|(x, y)| image.pyramid.pixel(0, x.into(), y.into())).collect()
}

/// The canvas is what the reference makes of the document's layers, within one step of 255.
fn check(s: &Shell, what: &str) {
    let spec = DocSpec { width: W, height: H, depth: Depth::U16, color_space: ColorSpace::Srgb };
    let mut tiles = Tiles::default();
    for ty in 0..H.div_ceil(TILE) {
        for tx in 0..W.div_ceil(TILE) {
            let at = |i: u32| (tx * TILE + i % TILE, ty * TILE + i / TILE);
            let px = (0..TILE * TILE).map(at).flat_map(|(x, y)| if x < W && y < H { sample(x, y) } else { [0; 4] });
            let bytes: Vec<u8> = px.flat_map(u16::to_ne_bytes).collect();
            tiles.write(Depth::U16, BACKGROUND, Plane::Pixels, (tx as i32, ty as i32), Some(&bytes));
        }
    }
    let graph = layers(s).graph();
    tiles.prune(&graph);
    let want = composite(&spec, &graph, &tiles);
    for (i, got) in shown(s).into_iter().enumerate() {
        let (x, y) = (i as u32 % W, i as u32 / W);
        let (c, a) = unpremultiply(want.pixel(x, y).unwrap());
        let want = [c[0], c[1], c[2], a].map(|v| v * 255.0);
        // The colour of a pixel nobody sees is not checked.
        let near = got.iter().zip(want).enumerate().all(|(c, (g, w))| (f64::from(*g) - w).abs() <= 1.0 || (c < 3 && a == 0.0));
        assert!(near, "{what}: pixel {x},{y} is {got:?}, not {want:?}");
    }
}

/// One of every command. Ends with layers 3, 1, 5, 2, bottom to top.
fn edits() -> Vec<Invocation> {
    let (l, above, int) = ("layer", "above", Value::Int);
    vec![
        cmd("tyrian.add_layer", &[("name", text("Sketch"))]),
        cmd("tyrian.add_fill_layer", &[("color", text("#3080C0")), (above, int(0))]),
        cmd("tyrian.add_fill_layer", &[("color", text("#FF8800A0")), ("name", text("Glow"))]),
        cmd("tyrian.set_layer_blend", &[(l, int(4)), ("mode", text("multiply"))]),
        cmd("tyrian.set_layer_opacity", &[(l, int(4)), ("opacity", Value::Float(0.6))]),
        cmd("tyrian.move_layer", &[(l, int(4)), (above, int(3))]),
        cmd("tyrian.add_fill_layer", &[("color", text("#20FF40")), (above, int(1))]),
        cmd("tyrian.set_layer_blend", &[(l, int(5)), ("mode", text("soft-light"))]),
        cmd("tyrian.set_layer_clip", &[(l, int(5)), ("clip", Value::Bool(true))]),
        cmd("tyrian.rename_layer", &[(l, int(5)), ("name", text("Tint"))]),
        cmd("tyrian.set_layer_visible", &[(l, int(4)), ("visible", Value::Bool(false))]),
        cmd("tyrian.remove_layer", &[(l, int(4))]),
    ]
}

#[test]
fn every_edit_shows_what_the_reference_shows_and_undoes() {
    let d = tempfile::tempdir().unwrap();
    let (mut s, _) = shell();
    open(&mut s, &picture(d.path()));
    assert_eq!((s.active_doc().unwrap().app(), ids(&s)), ("tyrian", vec![1]));
    check(&s, "opened");
    let mut states = vec![(layers(&s).clone(), shown(&s))];
    for edit in edits() {
        s.run(&edit).unwrap_or_else(|e| panic!("{}: {e}", edit.id));
        check(&s, &edit.id);
        states.push((layers(&s).clone(), shown(&s)));
    }
    assert_eq!(ids(&s), [3, 1, 5, 2]);
    assert_eq!(layers(&s).entry(5).unwrap().name, "Tint");
    let end = states.len() - 1;
    for (n, (state, pixels)) in states.iter().enumerate().rev().skip(1) {
        run(&mut s, "history.undo", &[]);
        assert!(layers(&s) == state && shown(&s) == *pixels, "undo to {n}");
    }
    for (n, (state, pixels)) in states.iter().enumerate().skip(1) {
        run(&mut s, "history.redo", &[]);
        assert!(layers(&s) == state && shown(&s) == *pixels, "redo to {n} of {end}");
    }
}

#[test]
fn a_recipe_gives_the_same_pixels() {
    let d = tempfile::tempdir().unwrap();
    let file = picture(d.path());
    let recipe = d.path().join("edits.recipe.hcl");
    let (mut a, _) = shell();
    open(&mut a, &file);
    // An undone addition must not shift the ids of later ones.
    run(&mut a, "tyrian.add_layer", &[]);
    run(&mut a, "history.undo", &[]);
    for edit in edits() {
        a.run(&edit).unwrap();
    }
    run(&mut a, "history.export_recipe", &[("path", text(recipe.to_str().unwrap()))]);
    let (mut b, _) = shell();
    open(&mut b, &file);
    run(&mut b, "recipe.apply", &[("path", text(recipe.to_str().unwrap()))]);
    assert_eq!(layers(&a), layers(&b));
    assert!(shown(&a) == shown(&b));
}

#[test]
fn only_what_changed_is_sent() {
    let d = tempfile::tempdir().unwrap();
    let (mut s, watch) = shell();
    open(&mut s, &picture(d.path()));
    let all = 4;
    let asked = watch.take();
    assert_eq!(asked.iter().filter(|a| **a == "write").count(), all, "{asked:?}");
    // An empty layer and a new name change no pixels.
    run(&mut s, "tyrian.add_layer", &[]);
    run(&mut s, "tyrian.rename_layer", &[("layer", Value::Int(2)), ("name", text("Ink"))]);
    assert_eq!((watch.count("delta"), watch.count("render"), watch.count("write")), (1, 0, 0));
    watch.take();
    run(&mut s, "tyrian.set_layer_opacity", &[("layer", Value::Int(1)), ("opacity", Value::Float(0.5))]);
    assert_eq!((watch.count("delta"), watch.count("render"), watch.count("write")), (1, all, 0));
    // The file's pixels go again only when its layer comes back.
    run(&mut s, "tyrian.remove_layer", &[("layer", Value::Int(1))]);
    assert!(shown(&s).iter().all(|px| px[3] == 0));
    watch.take();
    run(&mut s, "history.undo", &[]);
    assert_eq!(watch.count("write"), all);
    check(&s, "the background is back");
    run(&mut s, "file.close", &[]);
    assert_eq!(watch.count("close"), 1);
}

fn health(s: &Shell) -> EngineHealth {
    s.engines().into_iter().find(|e| e.port == "raster").unwrap().health
}

#[test]
fn a_lost_adapter_gets_the_document_again() {
    let d = tempfile::tempdir().unwrap();
    let (mut s, watch) = shell();
    open(&mut s, &picture(d.path()));
    run(&mut s, "tyrian.add_fill_layer", &[("color", text("#3080C080"))]);
    watch.take();
    watch.hang.store(true, Ordering::SeqCst);
    run(&mut s, "tyrian.set_layer_blend", &[("layer", Value::Int(2)), ("mode", text("screen"))]);
    assert_eq!((health(&s).state, health(&s).restarts), (EngineState::Up, 1));
    assert_eq!((watch.count("document"), watch.count("write"), watch.count("render")), (1, 4, 4));
    check(&s, "after the loss");
}

#[test]
fn an_adapter_that_does_not_come_back_costs_only_the_edit() {
    let d = tempfile::tempdir().unwrap();
    let (mut s, watch) = shell();
    open(&mut s, &picture(d.path()));
    run(&mut s, "tyrian.add_fill_layer", &[("color", text("#3080C080"))]);
    let before = layers(&s).clone();
    watch.hang.store(true, Ordering::SeqCst);
    watch.broken.store(true, Ordering::SeqCst);
    let blend = cmd("tyrian.set_layer_blend", &[("layer", Value::Int(2)), ("mode", text("screen"))]);
    let e = s.run(&blend).unwrap_err().to_string();
    assert!(e.contains("restarts exhausted"), "{e}");
    assert_eq!((health(&s).state, layers(&s)), (EngineState::Down, &before));
    // Mended: the next command starts a new one, which gets the document without reading the file.
    std::fs::remove_file(d.path().join("in.png")).unwrap();
    watch.broken.store(false, Ordering::SeqCst);
    s.run(&blend).unwrap();
    assert_eq!(health(&s).state, EngineState::Up);
    check(&s, "with a new adapter");
}

#[test]
fn it_follows_the_device_setting() {
    let d = tempfile::tempdir().unwrap();
    let (mut s, _) = shell();
    assert_eq!(s.device().choice(), &DeviceChoice::CPU);
    open(&mut s, &picture(d.path()));
    let device = |s: &Shell| health(s).device.unwrap();
    assert_eq!((device(&s).device.id.as_str(), device(&s).fell_back), ("cpu:0", None));
    run(&mut s, "device.use", &[("device", text("gpu:dead:beef:0")), ("save", Value::Bool(false))]);
    let why = device(&s).fell_back.expect("this machine has no such card");
    assert!(why.contains("gpu:dead:beef:0"), "{why}");
    run(&mut s, "tyrian.add_fill_layer", &[("color", text("#3080C080"))]);
    // On a machine with a GPU, Automatic may have moved there.
    check(&s, "after the choice");
}

#[test]
fn refused_edits_say_why_and_change_nothing() {
    let d = tempfile::tempdir().unwrap();
    let (mut s, _) = shell();
    open(&mut s, &picture(d.path()));
    let before = layers(&s).clone();
    for (edit, why) in [
        (cmd("tyrian.remove_layer", &[("layer", Value::Int(7))]), "no layer 7"),
        (cmd("tyrian.set_layer_clip", &[("layer", Value::Int(1)), ("clip", Value::Bool(true))]), "needs a layer below it"),
        (cmd("tyrian.set_layer_blend", &[("layer", Value::Int(1)), ("mode", text("glow"))]), "no blend mode `glow`; there are normal, "),
        (cmd("tyrian.set_layer_opacity", &[("layer", Value::Int(1)), ("opacity", Value::Float(1.5))]), "opacity"),
        (cmd("tyrian.rename_layer", &[("layer", Value::Int(1)), ("name", text(" "))]), "needs a name"),
    ] {
        let e = s.run(&edit).unwrap_err().to_string();
        assert!(e.contains(why), "{}: {e}", edit.id);
    }
    assert_eq!(layers(&s), &before);
    assert!(s.history().0.is_empty());
}

#[test]
fn every_blend_mode_has_a_name() {
    let d = tempfile::tempdir().unwrap();
    let (mut s, _) = shell();
    open(&mut s, &picture(d.path()));
    run(&mut s, "tyrian.add_layer", &[]);
    let e = s.run(&cmd("tyrian.set_layer_blend", &[("layer", Value::Int(2)), ("mode", text("?"))])).unwrap_err().to_string();
    let names: Vec<String> = e.split("there are ").nth(1).unwrap().split(", ").map(String::from).collect();
    assert_eq!(names.len(), BlendMode::ALL.len());
    for (name, mode) in names.into_iter().zip(BlendMode::ALL) {
        run(&mut s, "tyrian.set_layer_blend", &[("layer", Value::Int(2)), ("mode", text(name))]);
        assert_eq!(layers(&s).graph().layer(LayerId(2)).unwrap().blend, mode);
    }
}

#[test]
fn a_file_that_cannot_open_does_not_stay_open() {
    let d = tempfile::tempdir().unwrap();
    let bad = d.path().join("bad.png");
    std::fs::write(&bad, b"no picture").unwrap();
    let (mut s, _) = shell();
    let e = s.run(&cmd("file.open", &[("path", text(bad.to_str().unwrap()))])).unwrap_err().to_string();
    assert!(e.contains("bad.png"), "{e}");
    assert!(s.docs().is_empty());

    let off = Tyrian::new(EngineLaunch::Off("no adapter here".into()), images());
    let (mut s, _) = Shell::new(Config::default(), vec![Box::new(off)]);
    let e = s.run(&cmd("file.open", &[("path", text(picture(d.path()).to_str().unwrap()))])).unwrap_err().to_string();
    assert!(e.contains("no raster engine: no adapter here"), "{e}");
    assert!(s.docs().is_empty());
}
