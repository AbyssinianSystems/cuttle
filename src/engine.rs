// SPDX-FileCopyrightText: 2026 Abyssinian Systems
// SPDX-License-Identifier: GPL-3.0-or-later

//! The engine behind the raster port: keeps it in step with the documents' layers.
//!
//! The documents own the truth. After every command the shell calls [`RasterEngine::sync`], which
//! sends the difference between the layers a document has and those the engine was last given, and
//! renders the tiles the engine says can have changed. So undo, redo and recipes need no engine code
//! of their own. [`RasterClient`] repairs what a restart of the adapter loses.
//!
//! Calls block, but the shell runs this on its own worker thread (hadal ADR-012).

use crate::layers::{BACKGROUND, Layers};
use crate::painting::{Moments, Pictures, Strokes, changes};
use abyss_hadal_core::{Device, DeviceChoice, DocId, EngineDocs, EngineHealth, EngineState, LiveStroke, PortEngine, Pyramid};
use abyss_hadal_port_image::{Channels, Colour, Depth as FileDepth, EncodeFormat, EncodeSpec};
use abyss_hadal_port_image_host::{ImageData, ImageHost};
use abyss_hadal_port_raster::{
    ColorSpace, Content, Depth, DocSpec, Graph, GraphDelta, LayerId, LayerTiles, Plane, RasterClient, RasterDoc, RasterPort, Rect, TILE,
    tile_grid, tiles_under,
};
use brush_model::{Setup, Stroke};
use colour_convert::ToSrgb;
use cpu_pool::{Pool, Priority};
use gpu_canvas::TILE_BYTES;
use port_harness::manifest::LoadedManifest;
use port_harness::runtime::SharedRuntime;
use port_harness::supervisor::{AdapterState, Launch};
use port_harness::{PortDescriptor, PortError};
use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::sync::{Arc, OnceLock};
use std::time::Duration;

// Tiles pass from the file to the engine to the canvas whole.
const _: () = assert!(TILE == gpu_canvas::TILE && TILE == abyss_hadal_port_image::TILE);

/// Tiles rendered before they are converted for the canvas, so that a large document is not held
/// twice at its full depth.
const WAVE: usize = 64;

/// What an export writes.
pub const EXPORT_TYPE: &str = "png";

/// How to start the raster adapter.
#[derive(Clone)]
pub enum EngineLaunch {
    /// No engine, and why: opening a file fails with that reason.
    Off(String),
    /// Out of process, from this manifest (the binary sits next to it).
    Manifest(PathBuf),
    /// Any launch, built fresh on each start. Tests use the in-process adapter here.
    Custom(Arc<dyn Fn() -> Launch<RasterPort> + Send + Sync>),
}

impl std::fmt::Debug for EngineLaunch {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            EngineLaunch::Off(why) => write!(f, "Off({why})"),
            EngineLaunch::Manifest(p) => write!(f, "Manifest({})", p.display()),
            EngineLaunch::Custom(_) => write!(f, "Custom"),
        }
    }
}

struct Running {
    rt: SharedRuntime,
    client: RasterClient,
}

struct Held {
    /// The file's pixels, shared with the engine's copy. Kept for when the background comes back
    /// after it was deleted, and for a new adapter.
    background: LayerTiles,
    spec: DocSpec,
    /// The file's colour data behind `spec`, for exports.
    colour: Colour,
    to_srgb: ToSrgb,
    /// What the user should know about the file's colours, until they have been told.
    notice: Option<String>,
    /// `None` until the running adapter has the document.
    doc: Option<RasterDoc>,
    /// The strokes in the tiles that `doc` has of each layer. A layer that is not in here has to be
    /// looked at.
    painted: BTreeMap<LayerId, Strokes>,
    /// The stroke that is open in `doc`.
    open: Option<Open>,
    moments: Moments,
    /// Canvas tiles to render again.
    stale: BTreeSet<(u32, u32)>,
    /// What the canvas shows. The shell gets snapshots, which share the tiles.
    pixels: Option<Pyramid>,
}

/// A stroke under way, as the adapter has it.
struct Open {
    id: u64,
    layer: LayerId,
    setup: Arc<Setup>,
    /// How many of its points the adapter has.
    sent: usize,
}

/// The raster port's [`PortEngine`]. It stays here while Tyrian is the only app on that port (hadal
/// ADR-005).
pub struct RasterEngine {
    launch: EngineLaunch,
    images: Arc<ImageHost>,
    running: Option<Running>,
    docs: BTreeMap<DocId, Held>,
    pictures: Pictures,
    /// Restarts by adapters this engine has already replaced.
    restarts_before: u32,
    /// Why the adapter last went down for good or could not start.
    last_loss: Option<String>,
    /// The user's device setting, and whether the running adapter has been told.
    device: DeviceChoice,
    device_set: bool,
}

impl RasterEngine {
    pub fn new(launch: EngineLaunch, images: Arc<ImageHost>) -> RasterEngine {
        RasterEngine {
            launch,
            images,
            running: None,
            docs: BTreeMap::new(),
            pictures: Pictures::default(),
            restarts_before: 0,
            last_loss: None,
            device: DeviceChoice::CPU,
            device_set: false,
        }
    }

    fn running(&mut self) -> Result<&Running, String> {
        if self.running.is_none() {
            let started = self.start().inspect_err(|why| self.last_loss = Some(why.clone()))?;
            self.running = Some(started);
            self.device_set = false;
        }
        let r = self.running.as_ref().expect("just set");
        if !self.device_set {
            block(&r.rt, r.client.follow_device(&self.device)).map_err(failed)?;
            self.device_set = true;
        }
        Ok(r)
    }

    fn start(&self) -> Result<Running, String> {
        let launch = match &self.launch {
            EngineLaunch::Off(why) => return Err(format!("no raster engine: {why}")),
            EngineLaunch::Manifest(p) => {
                Launch::Process(Box::new(LoadedManifest::load(p).map_err(|e| format!("raster engine manifest: {e}"))?))
            }
            EngineLaunch::Custom(f) => f(),
        };
        let rt = SharedRuntime::get().map_err(|e| format!("engine runtime: {e}"))?;
        let client = block(&rt, RasterClient::start(launch)).map_err(failed)?;
        Ok(Running { rt, client })
    }

    /// Lets go of an adapter whose supervisor has given up, so the next use starts a new one with a
    /// fresh restart budget. The new one gets every document again.
    fn drop_if_ended(&mut self) {
        let Some(why) = self.running.as_ref().and_then(ended) else { return };
        let r = self.running.take().expect("checked above");
        tracing::warn!(port = RasterPort::NAME, documents = self.docs.len(), "replacing the raster adapter: {why}");
        self.restarts_before += r.client.client.restarts();
        self.last_loss = Some(why);
        for held in self.docs.values_mut() {
            held.forget();
        }
    }

    /// Reads a document's file. The engine gets it with the first [`RasterEngine::update`].
    fn read(&self, source: &Path) -> Result<Held, String> {
        let ImageData { info, tiles, colour, to_srgb, notice } = self.images.read(source)?;
        let depth = match info.depth {
            FileDepth::U8 => Depth::U8,
            FileDepth::U16 => Depth::U16,
            FileDepth::F32 => Depth::F32,
        };
        let spec = DocSpec { width: info.width, height: info.height, depth, color_space: color_space(&colour, depth) };
        let (cols, _) = tile_grid((spec.width, spec.height), 0);
        let at = |i: usize| ((i as u32 % cols) as i32, (i as u32 / cols) as i32);
        Ok(Held {
            background: tiles.into_iter().enumerate().map(|(i, t)| (at(i), t)).collect(),
            spec,
            colour,
            to_srgb,
            notice,
            doc: None,
            painted: BTreeMap::new(),
            open: None,
            moments: Moments::default(),
            stale: BTreeSet::new(),
            pixels: None,
        })
    }

    /// Brings the engine's copy of a document to `want` with `live` on it, and hands the canvas what
    /// changed.
    fn update(&mut self, docs: &mut EngineDocs, id: DocId, want: &Layers, live: Option<&LiveStroke>) -> Result<(), String> {
        self.running()?;
        let Running { rt, client } = self.running.as_ref().expect("running");
        let held = self.docs.get_mut(&id).expect("read before");
        let graph = in_document_colours(want.graph(), &held.spec.color_space);
        let size = (held.spec.width, held.spec.height);
        if held.doc.is_none() {
            held.forget();
            held.doc = Some(block(rt, client.create(held.spec.clone(), Graph::default())).map_err(failed)?);
            held.stale.extend(tiles_under(size, 0, &[[0, 0, size.0, size.1]]));
        }
        let mut hand = Hand { rt, client, images: &self.images, pictures: &mut self.pictures };
        let deltas = deltas(held.doc.as_ref().expect("just set").graph(), &graph);
        // The document takes no other edit while a stroke is open.
        let goes_on = |o: &Open| live.is_some_and(|l| l.id == o.id) && deltas.is_empty() && held.has_painted(want);
        if !held.open.as_ref().is_some_and(goes_on) {
            hand.close_stroke(held, want)?;
        }
        if !deltas.is_empty() {
            let doc = held.doc.as_mut().expect("just set");
            let changed = block(rt, client.apply(doc, deltas));
            held.painted.retain(|layer, _| graph.has_plane(*layer, Plane::Pixels));
            held.settle(changed).map_err(failed)?;
        }
        for e in want.entries().iter().filter(|e| graph.has_plane(e.layer.id, Plane::Pixels)) {
            hand.bring_strokes(held, e.layer.id, &e.strokes)?;
        }
        if let Some(live) = live
            && let Err(e) = hand.follow(held, live)
        {
            // Otherwise it starts again with the next request.
            if !e.lost {
                docs.refuse_stroke(live.id);
            }
            return Err(e.why);
        }
        if held.stale.is_empty() {
            return Ok(());
        }
        let doc = held.doc.as_mut().expect("just set");
        let stale: Vec<_> = held.stale.iter().map(|&(x, y)| (y, x)).collect::<BTreeSet<_>>().into_iter().map(|(y, x)| (x, y)).collect();
        let mut tiles = Vec::with_capacity(stale.len());
        for wave in stale.chunks(WAVE) {
            let rendered = block(rt, client.render(doc, 0, wave)).map_err(failed)?;
            tiles.extend(for_canvas(&held.to_srgb, rendered));
        }
        held.stale.clear();
        match &mut held.pixels {
            Some(pixels) => {
                pixels.replace_tiles(tiles);
                docs.edit_pixels(id, pixels.snapshot());
            }
            // The first time every tile is stale, and they are in the pyramid's order.
            None => {
                let pixels = Pyramid::from_shared_tiles(size.0, size.1, tiles.into_iter().map(|(_, px)| px));
                docs.set_pixels(id, pixels.snapshot());
                held.pixels = Some(pixels);
            }
        }
        Ok(())
    }
}

/// Why the engine did not take a stroke.
struct Refused {
    why: String,
    /// The adapter went down: the stroke itself may be fine.
    lost: bool,
}

impl From<PortError> for Refused {
    fn from(e: PortError) -> Refused {
        Refused { lost: matches!(e, PortError::AdapterLost(_)), why: failed(e) }
    }
}

impl From<String> for Refused {
    fn from(why: String) -> Refused {
        Refused { why, lost: false }
    }
}

impl From<Refused> for String {
    fn from(e: Refused) -> String {
        e.why
    }
}

impl Held {
    /// The adapter's copy is gone.
    fn forget(&mut self) {
        (self.doc, self.open) = (None, None);
        self.painted.clear();
    }

    fn doc(&mut self) -> &mut RasterDoc {
        self.doc.as_mut().expect("created before it is painted on")
    }

    /// Whether `doc` has the strokes of every layer, besides one that is open.
    fn has_painted(&self, want: &Layers) -> bool {
        want.entries().iter().all(|e| self.painted.get(&e.layer.id).map_or(e.strokes.is_empty(), |s| *s == e.strokes))
    }

    /// Notes what an edit changed. Until the engine has answered, anything can have.
    fn settle(&mut self, changed: Result<Vec<Rect>, PortError>) -> Result<(), PortError> {
        let size = (self.spec.width, self.spec.height);
        let (rects, done) = match changed {
            Ok(rects) => (rects, Ok(())),
            Err(e) => (vec![[0, 0, size.0, size.1]], Err(e)),
        };
        self.stale.extend(tiles_under(size, 0, &rects));
        // The client lets go of a stroke that the engine refused.
        if self.doc.as_ref().is_none_or(|d| !d.is_painting()) {
            self.open = None;
        }
        done
    }

    /// A layer's tiles as `doc` has them.
    fn tiles(&self, layer: LayerId) -> LayerTiles {
        self.doc.as_ref().and_then(|d| d.tiles(layer, Plane::Pixels)).cloned().unwrap_or_default()
    }
}

/// Paints on the adapter's documents.
struct Hand<'a> {
    rt: &'a SharedRuntime,
    client: &'a RasterClient,
    images: &'a ImageHost,
    pictures: &'a mut Pictures,
}

impl Hand<'_> {
    /// Ends the open stroke, if there is one: for good if `want` has it as the next one on its layer, else
    /// it is taken back.
    fn close_stroke(&mut self, held: &mut Held, want: &Layers) -> Result<(), String> {
        let Some(open) = held.open.take() else {
            // One the adapter was lost with is still in the client's copy.
            if held.doc().is_painting() {
                let changed = block(self.rt, self.client.cancel_stroke(held.doc()));
                held.settle(changed).map_err(failed)?;
            }
            return Ok(());
        };
        let layer = open.layer;
        let before = held.painted.remove(&layer).unwrap_or_default();
        let next = want.entry(layer.0).filter(|e| e.strokes.len() > before.len() && e.strokes.starts_with(&before));
        let next = next.and_then(|e| Some((e.strokes.first(before.len() + 1), e.strokes.iter().nth(before.len())?)));
        // As many points as were sent, because they only ever get more.
        let next = next.filter(|(_, s)| s.setup == *open.setup && s.points.len() >= open.sent);
        let Some((strokes, stroke)) = next else {
            let changed = block(self.rt, self.client.cancel_stroke(held.doc()));
            held.settle(changed).map_err(failed)?;
            held.painted.insert(layer, before);
            return Ok(());
        };
        let tiles = held.tiles(layer);
        let rest = &stroke.points[open.sent..];
        self.finish(held, rest).map_err(failed)?;
        held.moments.add(layer, strokes.clone(), &tiles, held.tiles(layer));
        held.painted.insert(layer, strokes);
        Ok(())
    }

    /// Paints the last points of the open stroke, and ends it.
    fn finish(&self, held: &mut Held, rest: &[brush_model::Point]) -> Result<(), PortError> {
        if !rest.is_empty() {
            let changed = block(self.rt, self.client.add_points(held.doc(), rest));
            held.settle(changed)?;
        }
        let changed = block(self.rt, self.client.end_stroke(held.doc()));
        held.settle(changed)
    }

    fn begin(&mut self, held: &mut Held, layer: LayerId, setup: &Setup) -> Result<(), Refused> {
        let images = self.pictures.of(&setup.brush, self.images)?;
        let mut setup = setup.clone();
        if held.spec.color_space == ColorSpace::LinearSrgb {
            setup.brush.color = setup.brush.color.map(to_linear);
            setup.brush.second_color = setup.brush.second_color.map(to_linear);
        }
        let begun = block(self.rt, self.client.begin_stroke(held.doc(), layer, Plane::Pixels, setup, images));
        Ok(held.settle(begun.map(|()| vec![]))?)
    }

    /// Gives a layer the pixels it has after `want`: from the nearest moment that is kept, or from the
    /// opened image, and then by painting what is left.
    fn bring_strokes(&mut self, held: &mut Held, layer: LayerId, want: &Strokes) -> Result<(), String> {
        if held.painted.get(&layer) == Some(want) {
            return Ok(());
        }
        // Not known until all of this has worked.
        let there = held.painted.remove(&layer).filter(|s| want.starts_with(s)).map(|s| s.len());
        let kept = held.moments.nearest(layer, want);
        let from = match (there, kept) {
            (Some(there), kept) if kept.is_none_or(|(n, _)| n <= there) => there,
            (_, kept) => {
                let nothing = LayerTiles::new();
                let first = if layer == BACKGROUND { &held.background } else { &nothing };
                let (from, tiles) = kept.unwrap_or((0, first));
                let edits = changes(&held.tiles(layer), tiles);
                if !edits.is_empty() {
                    let changed = block(self.rt, self.client.write_tiles(held.doc(), layer, Plane::Pixels, edits));
                    held.settle(changed).map_err(failed)?;
                }
                from
            }
        };
        for (i, Stroke { setup, points }) in want.iter().enumerate().skip(from) {
            let tiles = held.tiles(layer);
            self.begin(held, layer, setup)?;
            self.finish(held, points).map_err(failed)?;
            held.moments.add(layer, want.first(i + 1), &tiles, held.tiles(layer));
        }
        held.painted.insert(layer, want.clone());
        Ok(())
    }

    /// Goes on with the stroke under the pointer.
    fn follow(&mut self, held: &mut Held, live: &LiveStroke) -> Result<(), Refused> {
        if held.open.is_none() {
            let layer = LayerId(live.target.layer);
            self.begin(held, layer, &live.setup)?;
            held.open = Some(Open { id: live.id, layer, setup: live.setup.clone(), sent: 0 });
        }
        let Some(open) = &mut held.open else { return Ok(()) };
        let new = &live.points[open.sent..];
        if new.is_empty() {
            return Ok(());
        }
        // The client keeps them, also if the adapter goes down now.
        open.sent = live.points.len();
        let changed = block(self.rt, self.client.add_points(held.doc(), new));
        Ok(held.settle(changed)?)
    }
}

impl PortEngine for RasterEngine {
    fn port(&self) -> &'static str {
        RasterPort::NAME
    }

    fn sync(&mut self, docs: &mut EngineDocs) -> Result<(), String> {
        self.drop_if_ended();
        if self.running.is_some() {
            // Moves to a device chosen since.
            self.running()?;
        }
        let gone: Vec<DocId> = self.docs.keys().copied().filter(|id| docs.get(*id).is_none()).collect();
        for id in gone {
            let held = self.docs.remove(&id).expect("listed");
            if let (Some(r), Some(doc)) = (&self.running, held.doc)
                && let Err(e) = block(&r.rt, r.client.close(doc))
            {
                // The adapter may keep the document; nothing else will retry.
                tracing::warn!(doc = id.0, "the raster engine could not close a document: {e}");
            }
        }
        let wanted: Vec<_> = docs
            .iter()
            .filter_map(|d| {
                Some((d.id(), PathBuf::from(d.source()), d.name().to_string(), d.state_as::<Layers>()?.clone(), d.stroke().cloned()))
            })
            .collect();
        // One document's trouble does not hold up the others.
        let mut first = Ok(());
        for (id, source, name, layers, live) in wanted {
            let new = !self.docs.contains_key(&id);
            let done = if new { self.read(&source).map(|held| drop(self.docs.insert(id, held))) } else { Ok(()) };
            let done = done.and_then(|()| self.update(docs, id, &layers, live.as_ref()));
            if let Err(e) = done {
                // Never shown: a file that cannot be opened does not stay open.
                if self.docs.get(&id).is_none_or(|held| held.pixels.is_none()) {
                    self.docs.remove(&id);
                    docs.refuse(id);
                }
                first = first.and(Err(format!("{}: {e}", source.display())));
            } else if let Some(notice) = self.docs.get_mut(&id).and_then(|held| held.notice.take()) {
                docs.say(format!("Opened {name}. {notice}"));
            }
        }
        first
    }

    /// Writes a PNG with the document's own depth and colour data. Nothing is converted.
    fn export(&mut self, id: DocId, path: &Path) -> Result<u64, String> {
        if !path.extension().is_some_and(|e| e.eq_ignore_ascii_case(EXPORT_TYPE)) {
            return Err(format!("{}: Tyrian exports PNG files, so the name has to end in .{EXPORT_TYPE}", path.display()));
        }
        let (Some(Running { rt, client }), Some(held)) = (&self.running, self.docs.get_mut(&id)) else {
            return Err("the raster engine does not have this document".into());
        };
        let doc = held.doc.as_mut().ok_or("the raster engine does not have this document")?;
        let depth = match held.spec.depth {
            Depth::U8 => FileDepth::U8,
            Depth::U16 => FileDepth::U16,
            Depth::F32 => return Err("PNG holds 8 or 16 bits per channel, and this document has 32-bit float".into()),
        };
        let (width, height) = (held.spec.width, held.spec.height);
        // A profile for greys does not fit a file with colours.
        let grey = held.colour.icc.as_deref().is_some_and(is_grey_profile);
        let channels = if grey { Channels::GrayAlpha } else { Channels::Rgba };
        let spec = EncodeSpec { format: EncodeFormat::Png, width, height, depth, channels, colour: held.colour.clone() };
        let all: Vec<_> = abyss_hadal_port_image::tiles(width, height).collect();
        let mut waves = all.chunks(WAVE);
        let mut ready = Vec::new().into_iter();
        let written = self.images.write(path, spec, |tx, ty, out| {
            if ready.len() == 0 {
                let wave = waves.next().ok_or("more tiles were asked for than there are")?;
                ready = block(rt, client.render(doc, 0, wave)).map_err(failed)?.into_iter();
            }
            let (at, tile) = ready.next().ok_or("the raster engine left out a tile")?;
            debug_assert_eq!(at, (tx, ty));
            if grey && !is_grey(&tile, depth) {
                return Err("its colour profile is for greys only, and its layers have colours".into());
            }
            out.copy_from_slice(&tile);
            Ok(())
        });
        written.map_err(|e| format!("{}: {e}", path.display()))
    }

    /// The image adapter's too: it decodes and encodes what this engine exports (hadal ADR-028).
    fn version(&mut self) -> Result<String, String> {
        self.drop_if_ended();
        self.running()?;
        let raster = self.health().version.ok_or("the raster adapter gave no version")?;
        Ok(format!("{raster}; {}", self.images.version()?))
    }

    fn has_devices(&self) -> bool {
        true
    }

    fn set_device(&mut self, choice: &DeviceChoice) {
        (self.device, self.device_set) = (choice.clone(), false);
    }

    fn devices(&mut self) -> Result<Vec<Device>, String> {
        self.drop_if_ended();
        let r = self.running()?;
        block(&r.rt, r.client.devices()).map_err(failed)
    }

    fn health(&self) -> EngineHealth {
        let Some(r) = &self.running else {
            let state = if self.last_loss.is_some() { EngineState::Down } else { EngineState::NotStarted };
            return EngineHealth { state, restarts: self.restarts_before, last_loss: self.last_loss.clone(), ..EngineHealth::default() };
        };
        let c = &r.client.client;
        let ended = ended(r);
        EngineHealth {
            state: if ended.is_some() { EngineState::Down } else { EngineState::Up },
            pid: c.pid(),
            restarts: self.restarts_before + c.restarts(),
            last_loss: ended.or_else(|| self.last_loss.clone()),
            version: c.hello().map(|h| format!("{} {} (engine {} {})", h.adapter, h.adapter_version, h.engine, h.engine_version)),
            device: r.client.device(),
        }
    }
}

impl Drop for RasterEngine {
    fn drop(&mut self) {
        if let Some(r) = self.running.take() {
            block(&r.rt, r.client.client.shutdown(Duration::from_secs(1)));
        }
    }
}

fn failed(e: impl std::fmt::Display) -> String {
    format!("raster engine: {e}")
}

/// Why the adapter is gone for good, if it is.
fn ended(r: &Running) -> Option<String> {
    let c = &r.client.client;
    let stopped = matches!(*c.state().borrow(), AdapterState::Unavailable | AdapterState::Stopped);
    c.ended().or_else(|| stopped.then(|| "raster adapter stopped".to_string()))
}

/// `colour` is the one description the image host found usable, or none.
fn color_space(colour: &Colour, depth: Depth) -> ColorSpace {
    match colour {
        Colour { cicp: Some(cicp), .. } => ColorSpace::Cicp(*cicp),
        Colour { icc: Some(icc), .. } => ColorSpace::Icc(icc.clone()),
        Colour { srgb_intent: Some(_), .. } => ColorSpace::Srgb,
        Colour { gama: Some(gama), chrm, .. } => ColorSpace::Gamma { gama: *gama, chrm: *chrm },
        _ if depth == Depth::F32 => ColorSpace::LinearSrgb,
        _ => ColorSpace::Srgb,
    }
}

/// An ICC profile names the colours it describes at byte 16 of its header.
fn is_grey_profile(icc: &[u8]) -> bool {
    icc.get(16..20) == Some(b"GRAY")
}

/// Whether red, green and blue are the same in every pixel of a tile.
fn is_grey(tile: &[u8], depth: FileDepth) -> bool {
    let n = depth.sample_bytes();
    tile.chunks_exact(4 * n).all(|px| px[..n] == px[n..2 * n] && px[..n] == px[2 * n..3 * n])
}

fn to_linear(v: f32) -> f32 {
    if v <= 0.04045 { v / 12.92 } else { ((v + 0.055) / 1.055).powf(2.4) }
}

/// Fill colours as the document's own numbers. Only linear light is converted: in a document with
/// another profile the sRGB numbers are used as they are, which is a little off.
fn in_document_colours(mut graph: Graph, space: &ColorSpace) -> Graph {
    if *space == ColorSpace::LinearSrgb {
        for layer in &mut graph.layers {
            if let Content::Fill([r, g, b, _]) = &mut layer.content {
                [*r, *g, *b] = [*r, *g, *b].map(to_linear);
            }
        }
    }
    graph
}

/// Edits that turn `have` into `want`. From the top down, so that a layer's place can be given by the
/// one above it, which is already right.
fn deltas(have: &Graph, want: &Graph) -> Vec<GraphDelta> {
    let mut out = vec![];
    let mut order: Vec<LayerId> = have.layers.iter().map(|l| l.id).filter(|id| want.layer(*id).is_some()).collect();
    let mut before = None;
    for layer in want.layers.iter().rev() {
        let at = order.iter().position(|id| *id == layer.id);
        if at.is_some_and(|at| order.get(at + 1).copied() == before) {
            if have.layer(layer.id) != Some(layer) {
                out.push(GraphDelta::Set(layer.clone()));
            }
        } else {
            at.map(|at| order.remove(at));
            let to = before.map_or(order.len(), |b| order.iter().position(|id| *id == b).expect("placed before"));
            order.insert(to, layer.id);
            out.push(GraphDelta::Place { layer: layer.clone(), before });
        }
        before = Some(layer.id);
    }
    // Last, because a group takes along what is still in it.
    out.extend(have.layers.iter().filter(|l| want.layer(l.id).is_none()).map(|l| GraphDelta::Remove(l.id)));
    out
}

type CanvasTile = ((u32, u32), Arc<[u8]>);

fn for_canvas(to_srgb: &ToSrgb, tiles: Vec<CanvasTile>) -> Vec<CanvasTile> {
    let out: Vec<OnceLock<CanvasTile>> = tiles.iter().map(|_| OnceLock::new()).collect();
    Pool::shared().for_each(Priority::Normal, tiles.into_iter().zip(&out), |((at, tile), out)| {
        let mut px = vec![0; TILE_BYTES];
        to_srgb.convert(&tile, &mut px);
        let _ = out.set((at, px.into()));
    });
    out.into_iter().map(|t| t.into_inner().expect("every tile was converted")).collect()
}

/// Runs `fut` to completion on `rt`, also when the caller is itself inside a tokio runtime (where
/// `block_on` would panic): then it runs on a scoped helper thread.
fn block<F: Future + Send>(rt: &SharedRuntime, fut: F) -> F::Output
where
    F::Output: Send,
{
    if tokio::runtime::Handle::try_current().is_ok() {
        std::thread::scope(|s| s.spawn(|| rt.block_on(fut)).join().expect("engine call panicked"))
    } else {
        rt.block_on(fut)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use abyss_hadal_port_raster::Layer;

    fn graph(layers: &[(u64, f32)]) -> Graph {
        let layer = |&(id, opacity): &(u64, f32)| Layer { opacity, ..Layer::new(LayerId(id), Content::pixels([0, 0])) };
        Graph { layers: layers.iter().map(layer).collect() }
    }

    #[test]
    fn deltas_reach_every_order_and_send_no_more_than_needed() {
        let have = graph(&[(1, 1.0), (2, 1.0), (3, 1.0)]);
        let cases: [(&[(u64, f32)], usize); 8] = [
            (&[(1, 1.0), (2, 1.0), (3, 1.0)], 0),
            (&[(1, 1.0), (2, 0.5), (3, 1.0)], 1),
            (&[(1, 1.0), (3, 1.0)], 1),
            (&[(2, 1.0), (3, 1.0), (1, 1.0)], 1),
            (&[(1, 1.0), (4, 1.0), (2, 1.0), (3, 1.0)], 1),
            (&[(3, 1.0), (2, 1.0), (1, 1.0)], 2),
            (&[(5, 1.0), (3, 0.2), (4, 1.0), (1, 1.0)], 5),
            (&[], 3),
        ];
        for (want, most) in cases {
            let want = graph(want);
            let deltas = deltas(&have, &want);
            assert_eq!(have.applied(&deltas).unwrap(), want);
            assert!(deltas.len() <= most, "{deltas:?}");
        }
    }

    #[test]
    fn deltas_move_layers_in_and_out_of_groups() {
        let within = |parent: Option<u64>, layer: Layer| Layer { parent: parent.map(LayerId), ..layer };
        let pixels = |id| Layer::new(LayerId(id), Content::pixels([0, 0]));
        let group = |id| Layer::new(LayerId(id), Content::Group { isolated: false });
        let graphs = [
            vec![],
            vec![pixels(1), pixels(2), pixels(3)],
            vec![pixels(1), within(Some(4), pixels(2)), group(4), pixels(3)],
            // Its child stands before the group, and the group is new.
            vec![within(Some(5), pixels(1)), within(Some(4), group(5)), group(4), pixels(2)],
            vec![group(5), within(Some(5), group(4)), within(Some(4), pixels(1))],
        ];
        for have in &graphs {
            for want in &graphs {
                let (have, want) = (Graph { layers: have.clone() }, Graph { layers: want.clone() });
                assert_eq!(have.applied(&deltas(&have, &want)).unwrap(), want);
            }
        }
    }

    #[test]
    fn fills_are_converted_for_linear_light_only() {
        let fill = |v| Graph { layers: vec![Layer::new(LayerId(1), Content::Fill([v, 0.0, 1.0, 0.5]))] };
        let red = |g: Graph| match g.layers[0].content {
            Content::Fill([r, 0.0, b, 0.5]) if (b - 1.0).abs() < 1e-6 => r,
            ref other => panic!("{other:?}"),
        };
        assert!((red(in_document_colours(fill(0.5), &ColorSpace::LinearSrgb)) - 0.21404).abs() < 1e-4);
        assert_eq!(red(in_document_colours(fill(0.5), &ColorSpace::Srgb)), 0.5);
    }
}
