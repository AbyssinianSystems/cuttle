// SPDX-FileCopyrightText: 2026 Abyssinian Systems
// SPDX-License-Identifier: GPL-3.0-or-later

//! Tyrian through the shell, with the real engines in process. Pixels are compared with the raster
//! port's reference compositor.

use abyss_hadal_adapter_image::ImageEngine;
use abyss_hadal_adapter_raster::RasterEngine as Adapter;
use abyss_hadal_core::{Config, DeviceChoice, EngineHealth, EngineState, Invocation, Job, Shell, Value};
use abyss_hadal_port_image::{Channels, Colour, Depth as FileDepth, EncodeFormat, EncodeSpec, ImagePort};
use abyss_hadal_port_image_host::ImageHost;
use abyss_hadal_port_raster::{BlendMode, ColorSpace, Depth, DocSpec, LayerId, Plane, RasterPort, Reply, Request, TILE};
use abyss_hadal_port_raster_conformance::reference::{Tiles, composite, unpremultiply};
use abyss_hadal_tyrian::{BACKGROUND, EngineLaunch, Layers, Tyrian, blend_modes};
use brush_model::Point;
use port_harness::adapter::{Handler, RequestCtx};
use port_harness::supervisor::Launch;
use port_harness::{Hello, PortError};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

const W: u32 = 300;
const H: u32 = 270;

/// What the adapter was asked. It gets stuck on the next request that `hang` names, for longer than its
/// deadline (30 seconds for a tile, 10 for an edit), so that the supervisor starts another. While `broken`, every adapter that starts is refused.
#[derive(Default)]
struct Watch {
    asked: Mutex<Vec<&'static str>>,
    hang: Mutex<Option<&'static str>>,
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
            Request::StrokeBegin { .. } => "begin",
            Request::StrokeAdd { .. } => "add",
            Request::StrokeEnd { .. } => "end",
            Request::StrokeCancel { .. } => "cancel",
            _ => "other",
        };
        self.1.asked.lock().unwrap().push(name);
        let stuck = self.1.hang.lock().unwrap().take_if(|on| *on == name).is_some();
        if stuck {
            std::thread::sleep(Duration::from_secs(if name == "render" { 32 } else { 12 }));
        }
        self.0.handle(req, ctx)
    }
}

fn images() -> Arc<ImageHost> {
    let launch = || Launch::InProcess(Arc::new(|| Box::new(ImageEngine::new(false, None)) as Box<dyn Handler<ImagePort>>));
    Arc::new(ImageHost::new(move || Ok(launch())))
}

fn shell() -> (Shell, Arc<Watch>) {
    shell_with(Config::default())
}

fn shell_with(config: Config) -> (Shell, Arc<Watch>) {
    let watch = Arc::new(Watch::default());
    let seen = watch.clone();
    let launch = EngineLaunch::Custom(Arc::new(move || {
        let seen = seen.clone();
        Launch::InProcess(Arc::new(move || {
            let fake_major = seen.broken.load(Ordering::SeqCst).then_some(99);
            Box::new(Watched(Adapter::new(false, fake_major), seen.clone())) as Box<dyn Handler<RasterPort>>
        }))
    }));
    let (s, warning) = Shell::new(config, vec![Box::new(Tyrian::new(launch, images()))]);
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

/// Top to bottom: each layer's id and how many groups it is in.
fn rows(s: &Shell) -> Vec<(u64, usize)> {
    layers(s).rows().iter().map(|r| (r.entry.layer.id.0, r.depth)).collect()
}

fn shown(s: &Shell) -> Vec<[u8; 4]> {
    let image = s.active_doc().unwrap().image().expect("pixels");
    assert_eq!(image.size(), [f64::from(W), f64::from(H)]);
    (0..H).flat_map(|y| (0..W).map(move |x| (x, y))).map(|(x, y)| image.pyramid.pixel(0, x.into(), y.into())).collect()
}

/// The canvas is what the reference makes of the document's layers, within one step of 255.
fn check(s: &Shell, what: &str) {
    let got: Vec<_> = shown(s).into_iter().map(|px| px.map(f64::from)).collect();
    compare(s, what, &got, 255.0);
}

/// `got` holds the picture's pixels, with samples from 0 to `max`. Each may be one step off.
fn compare(s: &Shell, what: &str, got: &[[f64; 4]], max: f64) {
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
    for (i, got) in got.iter().enumerate() {
        let (x, y) = (i as u32 % W, i as u32 / W);
        let (c, a) = unpremultiply(want.pixel(x, y).unwrap());
        let want = [c[0], c[1], c[2], a].map(|v| v * max);
        // The colour of a pixel nobody sees is not checked.
        let near = got.iter().zip(want).enumerate().all(|(c, (g, w))| (g - w).abs() <= 1.0 || (c < 3 && a == 0.0));
        assert!(near, "{what}: pixel {x},{y} is {got:?}, not {want:?}");
    }
}

/// One of every edit. Ends with layer 3, group 6 with 7, 1 and 5 in it, and layer 2, bottom to top.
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
        cmd("tyrian.add_group", &[(above, int(0))]),
        cmd("tyrian.move_layer", &[(l, int(1)), ("group", int(6))]),
        cmd("tyrian.move_layer", &[(l, int(5)), (above, int(1))]),
        cmd("tyrian.move_layer", &[(l, int(3)), (above, int(0))]),
        cmd("tyrian.add_fill_layer", &[("color", text("#C04020")), (above, int(0)), ("group", int(6))]),
        cmd("tyrian.set_layer_blend", &[(l, int(1)), ("mode", text("multiply"))]),
        cmd("tyrian.set_layer_opacity", &[(l, int(6)), ("opacity", Value::Float(0.7))]),
        cmd("tyrian.set_layer_blend", &[(l, int(6)), ("mode", text("screen"))]),
        cmd("tyrian.set_layer_blend", &[(l, int(6)), ("mode", text("pass-through"))]),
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
    assert_eq!(rows(&s), [(2, 0), (6, 0), (5, 1), (1, 1), (7, 1), (3, 0)]);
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
fn a_deleted_group_comes_back_with_its_pixels() {
    let d = tempfile::tempdir().unwrap();
    let (mut s, _) = shell();
    open(&mut s, &picture(d.path()));
    for edit in edits() {
        s.run(&edit).unwrap();
    }
    let before = shown(&s);
    run(&mut s, "tyrian.set_layer_visible", &[("layer", Value::Int(6)), ("visible", Value::Bool(false))]);
    let hidden = shown(&s);
    run(&mut s, "tyrian.remove_layer", &[("layer", Value::Int(6))]);
    assert_eq!(rows(&s), [(2, 0), (3, 0)]);
    check(&s, "without the group");
    assert!(shown(&s) == hidden);
    run(&mut s, "history.undo", &[]);
    run(&mut s, "history.undo", &[]);
    check(&s, "with the group again");
    assert!(shown(&s) == before);
}

#[test]
fn selecting_a_layer_is_not_an_edit() {
    let d = tempfile::tempdir().unwrap();
    let (mut s, watch) = shell();
    open(&mut s, &picture(d.path()));
    let selected = |s: &Shell| layers(s).selected().map(|e| e.layer.id.0);
    assert_eq!(selected(&s), Some(1));
    run(&mut s, "tyrian.add_layer", &[]);
    watch.take();
    run(&mut s, "tyrian.select_layer", &[("layer", Value::Int(1))]);
    assert_eq!((selected(&s), s.history().0.len()), (Some(1), 1));
    assert!(watch.take().is_empty(), "the engine has nothing to do");
    let e = s.run(&cmd("tyrian.select_layer", &[("layer", Value::Int(9))])).unwrap_err().to_string();
    assert!(e.contains("no layer 9"), "{e}");
    assert_eq!(selected(&s), Some(1));
    run(&mut s, "tyrian.remove_layer", &[("layer", Value::Int(1))]);
    assert_eq!(selected(&s), Some(2));
    run(&mut s, "history.undo", &[]);
    assert_eq!(selected(&s), Some(1), "undo selects what was selected");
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
    *watch.hang.lock().unwrap() = Some("delta");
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
    *watch.hang.lock().unwrap() = Some("delta");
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
    // A group has one more, and only a group.
    let pass = |layer| cmd("tyrian.set_layer_blend", &[("layer", Value::Int(layer)), ("mode", text("pass-through"))]);
    assert!(s.run(&pass(2)).unwrap_err().to_string().contains("no blend mode `pass-through`"));
    run(&mut s, "tyrian.add_group", &[]);
    for name in blend_modes(true) {
        run(&mut s, "tyrian.set_layer_blend", &[("layer", Value::Int(3)), ("mode", text(name))]);
        assert_eq!(layers(&s).entry(3).unwrap().blend_name(), name);
    }
    s.run(&pass(3)).unwrap();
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

/// Runs the export and reads the file back.
fn export(s: &mut Shell, path: &Path) -> abyss_hadal_port_image_host::ImageData {
    let said = run(s, "file.export", &[("path", text(path.to_str().unwrap()))]);
    assert!(said.starts_with("Exported "), "{said}");
    images().read(path).unwrap()
}

/// Every sample of a 16-bit image.
fn deep(image: &abyss_hadal_port_image_host::ImageData) -> Vec<[f64; 4]> {
    let at = |x: u32, y: u32| ((y / TILE * W.div_ceil(TILE) + x / TILE) as usize, ((y % TILE * TILE + x % TILE) * 8) as usize);
    let sample = |tile: &[u8], i: usize| f64::from(u16::from_ne_bytes([tile[i], tile[i + 1]]));
    let pixel = |(tile, i): (usize, usize)| [0, 2, 4, 6].map(|c| sample(&image.tiles[tile], i + c));
    (0..H).flat_map(|y| (0..W).map(move |x| (x, y))).map(|(x, y)| pixel(at(x, y))).collect()
}

/// Writes the sample picture with colour data of its own.
fn tagged(path: &Path, colour: Colour) {
    let source = images().read(&picture(path.parent().unwrap())).unwrap();
    let spec = EncodeSpec { format: EncodeFormat::Png, width: W, height: H, depth: FileDepth::U16, channels: Channels::Rgba, colour };
    let mut tiles = source.tiles.iter();
    let copy = |_, _, out: &mut [u8]| {
        out.copy_from_slice(tiles.next().unwrap());
        Ok(())
    };
    images().write(path, spec, copy).unwrap();
}

#[test]
fn an_export_keeps_the_depth_the_colours_and_every_edit() {
    let d = tempfile::tempdir().unwrap();
    let (source, out) = (d.path().join("tagged.png"), d.path().join("new/out.png"));
    let colour = Colour { gama: Some(80_000), ..Colour::default() };
    tagged(&source, colour.clone());
    let (mut s, _) = shell();
    open(&mut s, &source);
    let same = export(&mut s, &out);
    assert_eq!((same.info.depth, &same.colour), (FileDepth::U16, &colour));
    assert!(same.tiles == images().read(&source).unwrap().tiles, "without edits the pixels stay the same");
    for edit in edits() {
        s.run(&edit).unwrap();
    }
    let edited = export(&mut s, &out);
    assert_eq!((edited.info.depth, &edited.colour), (FileDepth::U16, &colour));
    compare(&s, "exported", &deep(&edited), 65535.0);
    // The document is the same as before, and goes on.
    run(&mut s, "history.undo", &[]);
}

#[test]
fn an_export_that_would_lose_something_is_refused() {
    let d = tempfile::tempdir().unwrap();
    let out = d.path().join("out.png");
    let refused = |s: &mut Shell, to: &Path| s.run(&cmd("file.export", &[("path", text(to.to_str().unwrap()))])).unwrap_err().to_string();
    let (mut s, _) = shell();
    open(&mut s, &picture(d.path()));
    let e = refused(&mut s, &d.path().join("out.jpg"));
    assert!(e.contains("has to end in .png"), "{e}");

    let float = d.path().join("float.tif");
    let colour = Colour::default();
    let spec = EncodeSpec { format: EncodeFormat::Tiff, width: 2, height: 2, depth: FileDepth::F32, channels: Channels::Rgba, colour };
    images().write(&float, spec, |_, _, _| Ok(())).unwrap();
    open(&mut s, &float);
    let e = refused(&mut s, &out);
    assert!(e.contains("32-bit float"), "{e}");

    // A grey profile fits as long as the picture is grey.
    let grey = d.path().join("grey.png");
    let colour = Colour { icc: Some(moxcms::ColorProfile::new_gray_with_gamma(2.2).encode().unwrap()), ..Colour::default() };
    let spec = EncodeSpec { format: EncodeFormat::Png, width: 2, height: 2, depth: FileDepth::U8, channels: Channels::Gray, colour };
    images().write(&grey, spec, |_, _, _| Ok(())).unwrap();
    open(&mut s, &grey);
    run(&mut s, "tyrian.add_fill_layer", &[("color", text("#404040"))]);
    let back = export(&mut s, &out);
    assert_eq!(
        (back.info.channels, back.colour.icc.is_some(), &back.tiles[0][..4]),
        (Channels::GrayAlpha, true, &[0x40, 0x40, 0x40, 255][..])
    );
    run(&mut s, "tyrian.add_fill_layer", &[("color", text("#404080"))]);
    let before = std::fs::read(&out).unwrap();
    let e = refused(&mut s, &out);
    assert!(e.contains("for greys only"), "{e}");
    assert_eq!(std::fs::read(&out).unwrap(), before, "the file that was there stays");
}

#[test]
fn a_new_canvas_has_the_size_and_depth_asked_for() {
    let d = tempfile::tempdir().unwrap();
    let (mut s, _) = shell_with(Config { documents_dir: Some(d.path().join("state")), ..Config::default() });
    let int = Value::Int;
    for (args, why) in [
        (vec![("width", int(0)), ("height", int(10))], "width"),
        (vec![("width", int(100_000)), ("height", int(100_000))], "at most 134 megapixels"),
        (vec![("width", int(5_000_000_000)), ("height", int(1))], "the width is too large"),
        (vec![("width", int(10)), ("height", int(10)), ("depth", int(12))], "8 or 16 bits"),
    ] {
        let e = s.run(&cmd("tyrian.new", &args)).unwrap_err().to_string();
        assert!(e.contains(why), "{e}");
    }
    assert!(s.docs().is_empty());

    for (depth, want) in [(None, FileDepth::U8), (Some(16), FileDepth::U16)] {
        let mut args = vec![("width", int(W.into())), ("height", int(H.into()))];
        args.extend(depth.map(|d| ("depth", int(d))));
        assert_eq!(run(&mut s, "tyrian.new", &args), "Created Untitled");
        assert_eq!((s.active_doc().unwrap().app(), ids(&s)), ("tyrian", vec![1]));
        assert!(shown(&s).iter().all(|px| px[3] == 0));
        run(&mut s, "tyrian.add_fill_layer", &[("color", text("#3080C0"))]);
        assert!(shown(&s).iter().all(|px| *px == [0x30, 0x80, 0xC0, 255]));
        let out = export(&mut s, &d.path().join("out.png"));
        assert_eq!((out.info.width, out.info.height, out.info.depth, out.colour.srgb_intent), (W, H, want, Some(0)));
    }
}

#[test]
fn colour_data_that_cannot_be_used_is_said_once() {
    let d = tempfile::tempdir().unwrap();
    let source = d.path().join("broken.png");
    tagged(&source, Colour { gama: Some(1), ..Colour::default() });
    let (mut s, _) = shell();
    let said = run(&mut s, "file.open", &[("path", text(source.to_str().unwrap()))]);
    assert!(said.starts_with("Opened broken.png. Its gamma tag cannot be used"), "{said}");
    assert_eq!(run(&mut s, "tyrian.add_layer", &[]), "Add layer");
}

#[test]
fn the_version_names_both_engines() {
    let (s, _) = shell();
    let version = s.engine_versions().remove(0).1.unwrap();
    assert!(version.contains("raster") && version.contains("image"), "{version}");
}

/// From left to right over the seam between the upper tiles, `n` points.
fn points(n: u16, y: f32) -> Vec<Point> {
    (0..n).map(|i| Point::new(200.0 + f32::from(i) * 100.0 / f32::from(n), y, f32::from(i) * 8.0)).collect()
}

fn stroke(layer: u64, brush: &str, points: &[Point]) -> Invocation {
    let points = brush_model::text::write_points(points);
    cmd("brush.stroke", &[("layer", text(layer.to_string())), ("brush", text(brush)), ("points", text(points))])
}

const RED: &str = "size=30 hardness=1 color=1,0,0";

/// Does what the window does with the jobs of a stroke.
fn finish(s: &mut Shell, mut jobs: Vec<Job>) -> Result<(), String> {
    let mut done = Ok(());
    while let Some(job) = jobs.pop() {
        let (r, more) = s.finish(job.run());
        done = done.and(r.map(drop).map_err(|e| e.to_string()));
        jobs.extend(more);
    }
    done
}

fn pixel(s: &Shell, x: u32, y: u32) -> [u8; 4] {
    s.active_doc().unwrap().image().unwrap().pyramid.pixel(0, x.into(), y.into())
}

#[test]
fn a_stroke_on_the_canvas_is_the_same_as_its_command() {
    let d = tempfile::tempdir().unwrap();
    let file = picture(d.path());
    let (mut s, watch) = shell();
    open(&mut s, &file);
    run(&mut s, "tyrian.add_layer", &[]);
    run(&mut s, "tyrian.add_fill_layer", &[("color", text("#0000FF80"))]);
    run(&mut s, "tyrian.select_layer", &[("layer", Value::Int(2))]);
    run(&mut s, "brush.use", &[("brush", text(RED))]);
    let before = shown(&s);
    watch.take();

    let all = points(40, 50.0);
    let jobs = s.begin_stroke(all[0], 3).unwrap();
    finish(&mut s, jobs).unwrap();
    let mut growing = vec![];
    for some in all[1..].chunks(13) {
        let jobs = s.add_to_stroke(some);
        finish(&mut s, jobs).unwrap();
        growing.push(shown(&s).iter().zip(&before).filter(|(a, b)| a != b).count());
    }
    assert!(growing[0] > 0 && growing.is_sorted_by(|a, b| a < b), "it shows while it is drawn: {growing:?}");
    assert!(layers(&s).entry(2).unwrap().strokes.is_empty() && s.history().0.len() == 2);
    assert_eq!((watch.count("begin"), watch.count("add"), watch.count("end")), (1, 4, 0));
    assert!(watch.count("render") <= 2 * 4, "only the tiles it is on");
    let (r, jobs) = s.end_stroke().unwrap();
    assert_eq!(r.unwrap(), "Paint Stroke");
    finish(&mut s, jobs).unwrap();
    assert_eq!((watch.count("begin"), watch.count("add"), watch.count("end")), (1, 4, 1), "it is not painted again");
    assert_eq!((layers(&s).entry(2).unwrap().strokes.len(), s.history().0.len()), (1, 3));
    let [r, _, b, _] = pixel(&s, 250, 50);
    assert!(r > 120 && b > 120, "under the blue layer");

    let (mut other, _) = shell();
    open(&mut other, &file);
    run(&mut other, "tyrian.add_layer", &[]);
    run(&mut other, "tyrian.add_fill_layer", &[("color", text("#0000FF80"))]);
    let recorded = s.history().0.last().unwrap().invocation.clone();
    other.run(&recorded).unwrap();
    assert!(shown(&other) == shown(&s));
}

#[test]
fn undo_and_redo_put_the_tiles_back() {
    let d = tempfile::tempdir().unwrap();
    let (mut s, watch) = shell();
    open(&mut s, &picture(d.path()));
    let mut states = vec![shown(&s)];
    for (y, brush) in [(50.0, RED), (60.0, "size=30 mode=erase"), (70.0, "size=20 smudge=0.7 color=0,1,0")] {
        s.run(&stroke(1, brush, &points(9, y))).unwrap();
        assert!(states.last().unwrap() != &shown(&s));
        states.push(shown(&s));
    }
    assert!(states[2].iter().zip(&states[1]).any(|(erased, before)| erased[3] < before[3]));
    watch.take();
    for step in ["history.undo", "history.redo"] {
        for n in 1..=3 {
            run(&mut s, step, &[]);
            let want = if step == "history.undo" { 3 - n } else { n };
            assert!(shown(&s) == states[want], "{step} to {want}");
        }
    }
    assert_eq!((watch.count("begin"), watch.count("document")), (0, 0), "nothing is painted again");
    assert_eq!((watch.count("write"), watch.count("render")), (2 * 6, 2 * 6), "and only the two tiles are touched");

    // With its layer deleted and back, and after another stroke instead of the undone one.
    run(&mut s, "tyrian.remove_layer", &[("layer", Value::Int(1))]);
    run(&mut s, "history.undo", &[]);
    assert!(shown(&s) == states[3]);
    run(&mut s, "history.undo", &[]);
    s.run(&stroke(1, RED, &points(9, 90.0))).unwrap();
    assert_eq!(watch.count("begin"), 1);
    run(&mut s, "history.undo", &[]);
    run(&mut s, "history.undo", &[]);
    assert!(shown(&s) == states[1]);
}

#[test]
fn a_cancelled_stroke_leaves_the_picture_alone() {
    let d = tempfile::tempdir().unwrap();
    let (mut s, watch) = shell();
    open(&mut s, &picture(d.path()));
    run(&mut s, "brush.use", &[("brush", text(RED))]);
    let before = shown(&s);
    let all = points(20, 50.0);
    let jobs = s.begin_stroke(all[0], 0).unwrap();
    finish(&mut s, jobs).unwrap();
    let jobs = s.add_to_stroke(&all);
    finish(&mut s, jobs).unwrap();
    assert!(shown(&s) != before);
    let jobs = s.cancel_stroke();
    finish(&mut s, jobs).unwrap();
    assert!(shown(&s) == before);
    assert_eq!((watch.count("cancel"), s.history().0.len()), (1, 0));
    // An edit during a stroke does not lose it.
    let jobs = s.begin_stroke(all[0], 0).unwrap();
    finish(&mut s, jobs).unwrap();
    run(&mut s, "tyrian.add_fill_layer", &[("color", text("#0000FF80"))]);
    let jobs = s.add_to_stroke(&all[1..]);
    finish(&mut s, jobs).unwrap();
    let (r, jobs) = s.end_stroke().unwrap();
    r.unwrap();
    finish(&mut s, jobs).unwrap();
    let shows = shown(&s);
    let whole = s.history().0.last().unwrap().invocation.clone();
    run(&mut s, "history.undo", &[]);
    s.run(&whole).unwrap();
    assert!(shown(&s) == shows);
}

#[test]
fn an_adapter_lost_during_a_stroke_loses_none_of_it() {
    let d = tempfile::tempdir().unwrap();
    let file = picture(d.path());
    let all = points(20, 50.0);
    let paint = |hang: bool| {
        let (mut s, watch) = shell();
        open(&mut s, &file);
        run(&mut s, "brush.use", &[("brush", text(RED))]);
        s.run(&stroke(1, "size=9", &points(5, 20.0))).unwrap();
        let jobs = s.begin_stroke(all[0], 0).unwrap();
        finish(&mut s, jobs).unwrap();
        for (i, some) in all[1..].chunks(7).enumerate() {
            if hang && i == 1 {
                *watch.hang.lock().unwrap() = Some("render");
            }
            let jobs = s.add_to_stroke(some);
            finish(&mut s, jobs).unwrap();
        }
        let (r, jobs) = s.end_stroke().unwrap();
        r.unwrap();
        finish(&mut s, jobs).unwrap();
        assert_eq!(health(&s).restarts, u32::from(hang));
        shown(&s)
    };
    assert!(paint(true) == paint(false));
}

#[test]
fn a_stroke_an_ended_adapter_had_is_painted_by_the_next() {
    let d = tempfile::tempdir().unwrap();
    let (mut s, watch) = shell();
    open(&mut s, &picture(d.path()));
    run(&mut s, "brush.use", &[("brush", text(RED))]);
    let all = points(20, 50.0);
    let jobs = s.begin_stroke(all[0], 0).unwrap();
    finish(&mut s, jobs).unwrap();
    *watch.hang.lock().unwrap() = Some("render");
    watch.broken.store(true, Ordering::SeqCst);
    let jobs = s.add_to_stroke(&all[1..9]);
    assert!(finish(&mut s, jobs).unwrap_err().contains("restarts exhausted"));
    assert!(s.is_painting(), "the hand is still down");
    watch.broken.store(false, Ordering::SeqCst);
    let jobs = s.add_to_stroke(&all[9..]);
    finish(&mut s, jobs).unwrap();
    let (r, jobs) = s.end_stroke().unwrap();
    r.unwrap();
    finish(&mut s, jobs).unwrap();
    let got = shown(&s);
    run(&mut s, "history.undo", &[]);
    check(&s, "before the stroke");
    s.run(&stroke(1, RED, &all)).unwrap();
    assert!(shown(&s) == got);
}

#[test]
fn a_layer_that_takes_no_strokes_says_why() {
    let d = tempfile::tempdir().unwrap();
    let (mut s, _) = shell();
    open(&mut s, &picture(d.path()));
    run(&mut s, "tyrian.add_fill_layer", &[("color", text("#3080C0")), ("name", text("Sky"))]);
    run(&mut s, "tyrian.add_group", &[("name", text("Set"))]);
    run(&mut s, "tyrian.add_layer", &[("group", Value::Int(3))]);
    let before = (layers(&s).clone(), shown(&s));
    let at = points(2, 9.0);
    for (layer, why) in [(2, "layer 2 (`Sky`) is a fill layer"), (3, "layer 3 (`Set`) is a group"), (9, "no layer 9")] {
        let e = s.run(&stroke(layer, RED, &at)).unwrap_err().to_string();
        assert!(e.contains(why), "{e}");
        if layer != 9 {
            run(&mut s, "tyrian.select_layer", &[("layer", Value::Int(layer as i64))]);
            assert!(s.begin_stroke(at[0], 0).unwrap_err().contains(why));
        }
    }
    let mask = stroke(1, RED, &at).arg("mask", Value::Int(0));
    assert!(s.run(&mask).unwrap_err().to_string().contains("masks"));
    run(&mut s, "tyrian.select_layer", &[("layer", Value::Int(4))]);
    assert!((layers(&s).clone(), shown(&s)) == before);
    run(&mut s, "tyrian.set_layer_visible", &[("layer", Value::Int(3)), ("visible", Value::Bool(false))]);
    assert!(s.begin_stroke(at[0], 0).unwrap_err().contains("layer 3 (`Set`) is hidden"));
}

/// A picture that is white on the right half, for a tip.
fn tip(path: &Path, width: u32) {
    let mut e = png::Encoder::new(std::fs::File::create(path).unwrap(), width, 300);
    e.set_color(png::ColorType::Grayscale);
    let px: Vec<u8> = (0..300 * width).map(|i| if i % width < width / 2 { 0 } else { 255 }).collect();
    e.write_header().unwrap().write_image_data(&px).unwrap();
}

#[test]
fn brushes_paint_with_the_pictures_they_name() {
    let d = tempfile::tempdir().unwrap();
    let (mut s, _) = shell();
    open(&mut s, &picture(d.path()));
    run(&mut s, "tyrian.add_fill_layer", &[("color", text("#FFFFFF"))]);
    run(&mut s, "tyrian.add_layer", &[]);
    let (half, large) = (d.path().join("half.png"), d.path().join("large.png"));
    tip(&half, 300);
    tip(&large, 1025);
    let dab = [Point::new(100.0, 100.0, 0.0), Point::new(100.1, 100.0, 1.0)];
    let mut brush = brush_model::text::read_brush("size=80 color=1,0,0").unwrap();
    let mut paint = |s: &mut Shell, path: &Path| {
        brush.tip = Some(path.to_str().unwrap().into());
        s.run(&stroke(3, &brush_model::text::write_brush(&brush), &dab)).map_err(|e| e.to_string())
    };
    assert!(paint(&mut s, &large).unwrap_err().contains("1025 x 300 is too large"));
    assert!(paint(&mut s, &d.path().join("none.png")).unwrap_err().contains("none.png"));
    assert!(layers(&s).entry(3).unwrap().strokes.is_empty(), "taken back");
    paint(&mut s, &half).unwrap();
    assert_eq!((pixel(&s, 80, 100), pixel(&s, 120, 100)), ([255; 4], [255, 0, 0, 255]));
}

#[test]
fn a_brush_colour_looks_the_same_in_linear_light() {
    let d = tempfile::tempdir().unwrap();
    let path = d.path().join("in.tif");
    let (colour, bytes) = (Colour::default(), [0f32; 16].map(f32::to_ne_bytes).concat());
    let spec = EncodeSpec { format: EncodeFormat::Tiff, width: 2, height: 2, depth: FileDepth::F32, channels: Channels::Rgba, colour };
    let written = images().write(&path, spec, |_, _, out| {
        out[..bytes.len()].copy_from_slice(&bytes);
        Ok(())
    });
    written.unwrap();
    let (mut s, _) = shell();
    open(&mut s, &path);
    s.run(&stroke(1, "size=9 hardness=1 color=0.5,0.2,1", &[Point::new(1.0, 1.0, 0.0)])).unwrap();
    let got = pixel(&s, 0, 0);
    assert!(got.iter().zip([128, 51, 255, 255]).all(|(g, want)| g.abs_diff(want) <= 1), "{got:?}");
}
