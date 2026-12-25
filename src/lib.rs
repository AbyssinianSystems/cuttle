// SPDX-FileCopyrightText: 2026 Abyssinian Systems
// SPDX-License-Identifier: GPL-3.0-or-later

//! Tyrian, the raster editor of Hadal, behind the shell's [`App`] trait (hadal ADR-003).
//!
//! An image file opens as the bottom layer of a document. The document's state is its layers and
//! groups with the strokes painted on them ([`Layers`]), which the `tyrian.*` commands and `brush.stroke` edit. Pixels come from the raster port, out of process
//! ([`RasterEngine`]); files are read and written through the image codec port.

mod commands;
mod engine;
mod layers;
mod painting;

pub use commands::blend_modes;
pub use engine::{EngineLaunch, RasterEngine};
pub use layers::{BACKGROUND, Entry, Layers, Row};
pub use painting::Strokes;

use abyss_hadal_core::{App, AppCommands, DocState, ImageOpener, Painter, PortEngine};
use abyss_hadal_port_image_host::ImageHost;
use std::path::Path;
use std::sync::Arc;

/// The app's id, and the prefix and set name of its commands.
pub const ID: &str = "tyrian";

/// The image types the image codec port reads ([`ImageOpener::file_types`] of [`ImageHost`]).
const FILE_TYPES: &[&str] = &["png", "jpg", "jpeg", "tif", "tiff", "webp"];

pub struct Tyrian {
    images: Arc<ImageHost>,
    engine: Option<RasterEngine>,
}

impl Tyrian {
    /// The raster engine starts with the first document, as `launch` says. `images` reads and
    /// writes the files, and can be the one the shell has.
    pub fn new(launch: EngineLaunch, images: Arc<ImageHost>) -> Tyrian {
        debug_assert_eq!(images.file_types(), FILE_TYPES);
        Tyrian { engine: Some(RasterEngine::new(launch, images.clone())), images }
    }
}

impl App for Tyrian {
    fn id(&self) -> &'static str {
        ID
    }

    /// `docs/commands/tyrian.md` lists them.
    fn commands_version(&self) -> u32 {
        2
    }

    fn commands(&self, r: &mut AppCommands<'_>) {
        commands::register(r, &self.images);
    }

    fn file_types(&self) -> &'static [&'static str] {
        FILE_TYPES
    }

    fn export_type(&self) -> Option<&'static str> {
        Some(engine::EXPORT_TYPE)
    }

    fn new_doc(&self, _source: &Path) -> Box<dyn DocState> {
        Box::new(Layers::of_image())
    }

    fn painter(&self) -> Option<&dyn Painter> {
        Some(self)
    }

    fn engines(&mut self) -> Vec<Box<dyn PortEngine>> {
        self.engine.take().map(|e| Box::new(e) as Box<dyn PortEngine>).into_iter().collect()
    }
}
