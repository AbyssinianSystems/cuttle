// SPDX-FileCopyrightText: 2026 Abyssinian Systems
// SPDX-License-Identifier: GPL-3.0-or-later

//! What painting needs besides the engine: which layer takes a stroke, the strokes a layer has, the
//! pictures brushes name, and the tiles from before and after each stroke.

use crate::Tyrian;
use crate::layers::{Entry, Layers};
use abyss_hadal_core::{DocState, Painter};
use abyss_hadal_port_image_host::ImageHost;
use abyss_hadal_port_raster::{BrushImage, Content, LayerId, LayerTiles, TILE, TileEdit};
use brush_model::commands::Target;
use brush_model::{Brush, MAX_IMAGE_EDGE, Stroke};
use gpu_canvas::TILE_BYTES;
use std::collections::{HashMap, VecDeque};
use std::path::Path;
use std::sync::Arc;
use std::time::SystemTime;

/// The strokes on a layer, oldest first. Cheap to clone, and to compare with one it was cloned from:
/// the shell does both for every engine request. The colours of their brushes are sRGB whatever the
/// document's are.
#[derive(Clone, Default)]
pub struct Strokes(Arc<Vec<Arc<Stroke>>>);

fn same(a: &Arc<Stroke>, b: &Arc<Stroke>) -> bool {
    Arc::ptr_eq(a, b) || a == b
}

impl Strokes {
    pub fn len(&self) -> usize {
        self.0.len()
    }

    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }

    pub fn iter(&self) -> impl Iterator<Item = &Stroke> {
        self.0.iter().map(|s| &**s)
    }

    pub(crate) fn push(&mut self, stroke: Stroke) {
        Arc::make_mut(&mut self.0).push(Arc::new(stroke));
    }

    pub(crate) fn first(&self, n: usize) -> Strokes {
        if n == self.len() { self.clone() } else { Strokes(Arc::new(self.0[..n].to_vec())) }
    }

    pub(crate) fn starts_with(&self, o: &Strokes) -> bool {
        // From the end, where two that differ most likely do.
        Arc::ptr_eq(&self.0, &o.0) || (o.len() <= self.len() && self.0[..o.len()].iter().zip(&*o.0).rev().all(|(a, b)| same(a, b)))
    }
}

impl PartialEq for Strokes {
    fn eq(&self, o: &Strokes) -> bool {
        self.len() == o.len() && self.starts_with(o)
    }
}

impl std::fmt::Debug for Strokes {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "Strokes({})", self.len())
    }
}

/// Whether strokes go on this layer, or why not.
fn paintable(e: &Entry) -> Result<(), String> {
    let what = match e.layer.content {
        Content::Pixels { .. } => return Ok(()),
        Content::Group { .. } => "is a group",
        Content::Fill(_) => "is a fill layer",
        _ => "has no pixels of its own",
    };
    Err(format!("layer {} (`{}`) {what}: paint on another layer", e.layer.id.0, e.name))
}

impl Painter for Tyrian {
    /// The selected layer.
    fn target(&self, doc: &dyn DocState) -> Result<Target, String> {
        let layers = doc.as_any().downcast_ref::<Layers>().ok_or("this is not a Tyrian document")?;
        let entry = layers.selected().ok_or("there is no layer to paint on")?;
        paintable(entry)?;
        // A stroke nobody sees is a mistake. `brush.stroke` itself allows it.
        let mut shown = Some(entry);
        while let Some(e) = shown {
            if !e.layer.visible {
                return Err(format!("layer {} (`{}`) is hidden: show it to paint", e.layer.id.0, e.name));
            }
            shown = e.layer.parent.and_then(|id| layers.entry(id.0));
        }
        Ok(Target { layer: entry.layer.id.0, mask: None })
    }

    fn paint(&self, doc: &mut dyn DocState, target: Target, stroke: Stroke) -> Result<(), String> {
        let layers = doc.as_any_mut().downcast_mut::<Layers>().ok_or("this is not a Tyrian document")?;
        if target.mask.is_some() {
            return Err("Tyrian cannot paint on masks yet".into());
        }
        paintable(layers.entry(target.layer).ok_or_else(|| format!("no layer {}", target.layer))?)?;
        let id = i64::try_from(target.layer).map_err(|_| format!("no layer {}", target.layer))?;
        layers.set(id, |e| e.strokes.push(stroke))
    }
}

/// The pictures of brush tips and grains, by the path a brush names them with. Read again when the file
/// changes.
#[derive(Default)]
pub(crate) struct Pictures(HashMap<String, (Option<SystemTime>, BrushImage)>);

impl Pictures {
    pub(crate) fn of(&mut self, brush: &Brush, images: &ImageHost) -> Result<[Option<BrushImage>; 3], String> {
        let mut out = [const { None }; 3];
        for (to, name) in out.iter_mut().zip(brush.images()) {
            let Some(name) = name else { continue };
            let changed = std::fs::metadata(name).and_then(|m| m.modified()).ok();
            let kept = self.0.get(name).filter(|(then, _)| *then == changed);
            *to = Some(match kept {
                Some((_, image)) => image.clone(),
                None => {
                    let image = read_grey(images, Path::new(name)).map_err(|e| format!("brush image {name}: {e}"))?;
                    self.0.insert(name.into(), (changed, image.clone()));
                    image
                }
            });
        }
        Ok(out)
    }
}

/// White paints and black does not, and neither does what is transparent.
fn read_grey(images: &ImageHost, path: &Path) -> Result<BrushImage, String> {
    let data = images.read(path)?;
    let (width, height) = (data.info.width, data.info.height);
    if width.max(height) > MAX_IMAGE_EDGE {
        return Err(format!("{width} x {height} is too large: at most {MAX_IMAGE_EDGE} pixels each way"));
    }
    let across = width.div_ceil(TILE) as usize;
    let edge = TILE as usize;
    let mut px = vec![0; width as usize * height as usize];
    let mut tile = vec![0; TILE_BYTES];
    for (i, raw) in data.tiles.iter().enumerate() {
        data.to_srgb.convert(raw, &mut tile);
        let (left, top) = (i % across * edge, i / across * edge);
        for (y, row) in px.chunks_exact_mut(width as usize).enumerate().skip(top).take(edge) {
            let from = &tile[(y - top) * edge * 4..][..edge * 4];
            for (out, [r, g, b, a]) in row[left..].iter_mut().zip(from.as_chunks::<4>().0) {
                let grey = 0.2126 * f32::from(*r) + 0.7152 * f32::from(*g) + 0.0722 * f32::from(*b);
                *out = (grey * f32::from(*a) / 255.0).round() as u8;
            }
        }
    }
    Ok(BrushImage { width, height, px: px.into() })
}

/// A layer's tiles right after its first so many strokes. They share what did not change.
struct Moment {
    layer: LayerId,
    strokes: Strokes,
    tiles: LayerTiles,
    /// What it holds that the moment before it did not.
    bytes: usize,
}

/// The latest moments of a document's layers, so that undo and redo put tiles back instead of painting.
#[derive(Default)]
pub(crate) struct Moments {
    kept: VecDeque<Moment>,
    bytes: usize,
}

/// How much one document's moments may hold. Going back past them paints the layer's strokes again.
const MAX_MOMENTS: usize = 512 << 20;

impl Moments {
    pub(crate) fn add(&mut self, layer: LayerId, strokes: Strokes, before: &LayerTiles, tiles: LayerTiles) {
        let bytes = changes(before, &tiles).iter().filter_map(|(_, t)| t.as_ref()).map(|t| t.len()).sum();
        self.kept.push_back(Moment { layer, strokes, tiles, bytes });
        self.bytes += bytes;
        while self.bytes > MAX_MOMENTS && self.kept.len() > 1 {
            self.bytes -= self.kept.pop_front().map_or(0, |m| m.bytes);
        }
    }

    /// The latest moment on the way to `strokes`: how many of them it has, and its tiles.
    pub(crate) fn nearest(&self, layer: LayerId, strokes: &Strokes) -> Option<(usize, &LayerTiles)> {
        let on_the_way = self.kept.iter().filter(|m| m.layer == layer && strokes.starts_with(&m.strokes));
        on_the_way.max_by_key(|m| m.strokes.len()).map(|m| (m.strokes.len(), &m.tiles))
    }
}

/// The edits that turn `have` into `want`.
pub(crate) fn changes(have: &LayerTiles, want: &LayerTiles) -> Vec<TileEdit> {
    let gone = have.keys().filter(|at| !want.contains_key(at)).map(|at| (*at, None));
    let new = want.iter().filter(|(at, t)| !have.get(at).is_some_and(|h| Arc::ptr_eq(h, t))).map(|(at, t)| (*at, Some(t.clone())));
    gone.chain(new).collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use brush_model::Point;

    fn strokes(xs: &[u8]) -> Strokes {
        let mut out = Strokes::default();
        for x in xs {
            out.push(Stroke { points: vec![Point::new(f32::from(*x), 0.0, 0.0)], ..Stroke::default() });
        }
        out
    }

    #[test]
    fn strokes_are_compared_by_what_they_are() {
        let a = strokes(&[1, 2, 3]);
        assert_eq!(a, strokes(&[1, 2, 3]));
        assert_ne!(a, strokes(&[1, 2]));
        assert_ne!(a, strokes(&[1, 9, 3]));
        assert!(a.starts_with(&strokes(&[1, 2])) && a.starts_with(&strokes(&[])) && a.starts_with(&a.clone()));
        assert!(!a.starts_with(&strokes(&[2])) && !strokes(&[1, 2]).starts_with(&a));
        assert_eq!((a.first(2), a.first(3)), (strokes(&[1, 2]), a));
    }

    #[test]
    fn the_oldest_moments_go_first() {
        let tile = |n: usize| -> LayerTiles { [((0, 0), vec![0; n].into())].into() };
        let (none, layer) = (LayerTiles::new(), LayerId(1));
        let mut m = Moments::default();
        for n in 1..=3 {
            m.add(layer, strokes(&[1, 2, 3]).first(n), &none, tile(MAX_MOMENTS / 5 * 2));
        }
        let len = |m: &Moments, layer, s: &[u8]| m.nearest(layer, &strokes(s)).map(|(n, _)| n);
        assert_eq!(len(&m, layer, &[1]), None, "the first one is gone");
        assert_eq!(len(&m, layer, &[1, 2]), Some(2));
        assert_eq!(len(&m, layer, &[1, 2, 3, 4]), Some(3));
        assert_eq!(len(&m, layer, &[1, 2, 5]), Some(2), "another stroke after an undo");
        assert_eq!(len(&m, LayerId(2), &[1, 2]), None);
        m.add(layer, strokes(&[7]), &none, tile(MAX_MOMENTS * 2));
        assert_eq!((m.kept.len(), len(&m, layer, &[7])), (1, Some(1)), "the last one stays, however large");
    }

    #[test]
    fn only_tiles_that_differ_are_written() {
        let t = |v: u8| -> Arc<[u8]> { vec![v].into() };
        let (a, b) = (t(1), t(2));
        let have = LayerTiles::from([((0, 0), a.clone()), ((1, 0), b.clone())]);
        let want = LayerTiles::from([((0, 0), a), ((2, 0), b.clone())]);
        assert_eq!(changes(&have, &want), [((1, 0), None), ((2, 0), Some(b))]);
        assert!(changes(&want, &want).is_empty());
    }
}
