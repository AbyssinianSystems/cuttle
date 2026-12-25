// SPDX-FileCopyrightText: 2026 Abyssinian Systems
// SPDX-License-Identifier: GPL-3.0-or-later

//! A document's layers: what its commands edit and its engine follows. It holds no pixels.

use abyss_hadal_port_raster::{Content, Graph, Layer, LayerId};
use std::sync::Arc;

/// The layer that shows the file the document was opened from.
pub const BACKGROUND: LayerId = LayerId(1);

/// One layer, and what the engine need not know about it.
#[derive(Clone, Debug, PartialEq)]
pub struct Entry {
    pub name: String,
    /// As the raster port has it, except that the colour of a fill is sRGB whatever the document's
    /// colours are.
    pub layer: Layer,
}

/// The layers of a document, bottom to top. Cheap to clone: the shell does it for every engine
/// request.
#[derive(Clone, Debug, PartialEq)]
pub struct Layers {
    entries: Arc<Vec<Entry>>,
    /// The next new layer's id. Undoing an addition gives its id back, so commands that replay the
    /// edits still name the right layers.
    next: u64,
}

impl Layers {
    /// The document an image file opens as.
    pub fn of_image() -> Layers {
        let background = Entry { name: "Background".into(), layer: Layer::new(BACKGROUND, Content::pixels([0, 0])) };
        Layers { entries: Arc::new(vec![background]), next: BACKGROUND.0 + 1 }
    }

    pub fn entries(&self) -> &[Entry] {
        &self.entries
    }

    pub fn entry(&self, id: u64) -> Option<&Entry> {
        self.entries.iter().find(|e| e.layer.id.0 == id)
    }

    pub fn graph(&self) -> Graph {
        Graph { layers: self.entries.iter().map(|e| e.layer.clone()).collect() }
    }

    /// Adds a layer on top of layer `above` (see [`Layers::slot`]) and returns its id. Without a name
    /// it is called after its id.
    pub(crate) fn add(&mut self, content: Content, name: &str, above: i64) -> Result<u64, String> {
        let at = self.slot(above)?;
        let id = self.next;
        let name = if name.is_empty() { format!("Layer {id}") } else { name.into() };
        self.change(|entries| {
            entries.insert(at, Entry { name, layer: Layer::new(LayerId(id), content) });
        })?;
        self.next += 1;
        Ok(id)
    }

    pub(crate) fn remove(&mut self, id: i64) -> Result<(), String> {
        let at = self.position(id)?;
        self.change(|entries| drop(entries.remove(at)))
    }

    /// Moves a layer to right above another.
    pub(crate) fn reorder(&mut self, id: i64, above: i64) -> Result<(), String> {
        let from = self.position(id)?;
        if id == above {
            return Err(format!("layer {id} cannot go above itself"));
        }
        let to = self.slot(above)?;
        self.change(|entries| {
            let entry = entries.remove(from);
            entries.insert(if to > from { to - 1 } else { to }, entry);
        })
    }

    /// Changes one layer in place.
    pub(crate) fn set(&mut self, id: i64, f: impl FnOnce(&mut Entry)) -> Result<(), String> {
        let at = self.position(id)?;
        self.change(|entries| f(&mut entries[at]))
    }

    /// Runs `f` on a copy and keeps it only if the port would take the result, so a refused command
    /// changes nothing.
    fn change(&mut self, f: impl FnOnce(&mut Vec<Entry>)) -> Result<(), String> {
        let mut next = Layers { entries: Arc::new(self.entries.to_vec()), next: self.next };
        f(Arc::make_mut(&mut next.entries));
        // The port names layers by id only. This is the one rule a list without groups can break by
        // its order.
        if let Some(e) = next.entries.first()
            && e.layer.clip
        {
            return Err(format!("layer {} (`{}`) is clipped, so it needs a layer below it", e.layer.id.0, e.name));
        }
        next.graph().validate().map_err(|e| e.to_string())?;
        *self = next;
        Ok(())
    }

    fn position(&self, id: i64) -> Result<usize, String> {
        let found = self.entries.iter().position(|e| i64::try_from(e.layer.id.0) == Ok(id));
        found.ok_or_else(|| format!("no layer {id}"))
    }

    /// Where a layer right above layer `above` goes: 0 is the bottom, -1 the top.
    fn slot(&self, above: i64) -> Result<usize, String> {
        match above {
            0 => Ok(0),
            -1 => Ok(self.entries.len()),
            id => Ok(self.position(id)? + 1),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ids(l: &Layers) -> Vec<u64> {
        l.entries().iter().map(|e| e.layer.id.0).collect()
    }

    fn three() -> Layers {
        let mut l = Layers::of_image();
        l.add(Content::pixels([0, 0]), "", -1).unwrap();
        l.add(Content::pixels([0, 0]), "Top", -1).unwrap();
        l
    }

    #[test]
    fn layers_go_where_they_are_put() {
        let l = three();
        assert_eq!(ids(&l), [1, 2, 3]);
        assert_eq!((l.entry(2).unwrap().name.as_str(), l.entry(3).unwrap().name.as_str()), ("Layer 2", "Top"));
        for (id, above, want) in [(1, -1, [2, 3, 1]), (3, 0, [3, 1, 2]), (3, 1, [1, 3, 2]), (1, 2, [2, 1, 3]), (2, 1, [1, 2, 3])] {
            let mut l = l.clone();
            l.reorder(id, above).unwrap();
            assert_eq!(ids(&l), want, "{id} above {above}");
        }
        let mut l = l;
        assert_eq!(l.add(Content::pixels([0, 0]), "", 1).unwrap(), 4);
        assert_eq!(ids(&l), [1, 4, 2, 3]);
    }

    #[test]
    fn what_the_port_would_refuse_changes_nothing() {
        let mut l = three();
        l.set(2, |e| e.layer.clip = true).unwrap();
        let before = l.clone();
        for refused in [l.clone().remove(1), l.clone().reorder(2, 0), l.clone().reorder(1, -1), l.clone().set(1, |e| e.layer.clip = true)] {
            assert!(refused.unwrap_err().contains("is clipped, so it needs a layer below it"));
        }
        assert!(l.set(3, |e| e.layer.opacity = 2.0).unwrap_err().contains("opacity"));
        assert_eq!(l.remove(9).unwrap_err(), "no layer 9");
        assert_eq!(l.reorder(3, 3).unwrap_err(), "layer 3 cannot go above itself");
        assert!(l.add(Content::pixels([0, 0]), "", 9).is_err());
        assert_eq!(l, before);
    }
}
