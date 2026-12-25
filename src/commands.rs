// SPDX-FileCopyrightText: 2026 Abyssinian Systems
// SPDX-License-Identifier: GPL-3.0-or-later

//! The command set `tyrian` (`docs/commands/tyrian.md`). Every edit names its layer by id, so a recipe
//! needs no selection. `tyrian.select_layer` picks the one a person works on, for the window.

use crate::layers::{Entry, Layers};
use abyss_hadal_core::{AppCommands, Args, CommandSpec, Context, Effect, Kind, ParamKind, ParamSpec, Value};
use abyss_hadal_port_image::{Channels, Colour, Depth, EncodeFormat, EncodeSpec, MAX_PIXELS};
use abyss_hadal_port_image_host::ImageHost;
use abyss_hadal_port_raster::{BlendMode, Content};
use design_tokens::Rgba;
use std::sync::Arc;

fn edit(id: &'static str, title: &'static str, help: &'static str) -> CommandSpec {
    CommandSpec::new(id, title, Kind::Edit).needs_document().menu("Image").help(help)
}

fn layer() -> ParamSpec {
    ParamSpec::required("layer", ParamKind::Int { min: Some(1), max: None }, "The layer's id: 1 is the opened image")
}

fn name() -> ParamSpec {
    ParamSpec::optional("name", ParamKind::Text, Value::Text(String::new()), "Its name; empty for one made from its id")
}

fn above() -> ParamSpec {
    let kind = ParamKind::Int { min: Some(-1), max: None };
    ParamSpec::optional("above", kind, Value::Int(-1), "The layer it goes on top of; 0 for the bottom, -1 for the top")
}

fn group() -> ParamSpec {
    let kind = ParamKind::Int { min: Some(0), max: None };
    let help = "The group whose bottom or top `above` means; 0 for outside every group. Above a layer, it goes in that layer's group";
    ParamSpec::optional("group", kind, Value::Int(0), help)
}

/// Edits the active document, which is one of ours. A refused edit leaves it alone.
fn change(ctx: &mut Context, f: impl FnOnce(&mut Layers) -> Result<(), String>) -> Result<Effect<Context>, String> {
    let mut refused = None;
    let effect = ctx.edit_active(|layers: &mut Layers| {
        let before = layers.clone();
        refused = f(layers).err();
        Box::new(move |layers: &mut Layers| *layers = before)
    })?;
    refused.map_or(Ok(effect), Err)
}

/// A new document starts from a transparent sRGB image, so it opens, saves and recovers like a picture.
fn new_canvas(ctx: &mut Context, a: &Args, images: Arc<ImageHost>) -> Result<Effect<Context>, String> {
    let side = |name| u32::try_from(a.int(name)).map_err(|_| format!("the {name} is too large"));
    let (width, height) = (side("width")?, side("height")?);
    if u64::from(width) * u64::from(height) > MAX_PIXELS {
        return Err(format!("{width} x {height} is too large: a canvas has at most {} megapixels", MAX_PIXELS / 1_000_000));
    }
    let depth = match a.int("depth") {
        8 => Depth::U8,
        16 => Depth::U16,
        other => return Err(format!("a canvas has 8 or 16 bits per channel, not {other}")),
    };
    let colour = Colour { srgb_intent: Some(0), ..Colour::default() };
    let spec = EncodeSpec { format: EncodeFormat::Png, width, height, depth, channels: Channels::Rgba, colour };
    // The tiles come zeroed, which is transparent.
    ctx.create(crate::ID, "Untitled", "png", move |path| images.write(path, spec, |_, _, _| Ok(())).map(drop))
}

pub fn register(r: &mut AppCommands<'_>, images: &Arc<ImageHost>) {
    let images = images.clone();
    let side = |name, help| ParamSpec::required(name, ParamKind::Int { min: Some(1), max: None }, help);
    r.register(
        CommandSpec::new("tyrian.new", "New canvas", Kind::App)
            .menu("File")
            .param(side("width", "Pixels across"))
            .param(side("height", "Pixels down"))
            .param(ParamSpec::optional("depth", ParamKind::Int { min: Some(8), max: Some(16) }, Value::Int(8), "Bits per channel: 8 or 16"))
            .help("Starts a transparent sRGB document with one empty layer"),
        move |ctx, a| new_canvas(ctx, a, images.clone()),
    );
    r.register(edit("tyrian.add_layer", "Add layer", "Adds an empty layer").param(name()).param(above()).param(group()), |ctx, a| {
        change(ctx, |l| l.add(Content::pixels([0, 0]), a.text("name"), a.int("above"), a.int("group")).map(drop))
    });
    r.register(
        edit("tyrian.add_group", "Add group", "Adds an empty group for layers").param(name()).param(above()).param(group()),
        |ctx, a| change(ctx, |l| l.add(Content::Group { isolated: false }, a.text("name"), a.int("above"), a.int("group")).map(drop)),
    );
    r.register(
        edit("tyrian.add_fill_layer", "Add fill layer", "Adds a layer of one colour")
            .param(ParamSpec::required("color", ParamKind::Color, "sRGB #RRGGBB or #RRGGBBAA"))
            .param(name())
            .param(above())
            .param(group()),
        |ctx, a| {
            let c = Rgba::parse(a.text("color")).ok_or("bad colour")?;
            let fill = Content::Fill([c.r, c.g, c.b, c.a].map(|v| f32::from(v) / 255.0));
            change(ctx, |l| l.add(fill, a.text("name"), a.int("above"), a.int("group")).map(drop))
        },
    );
    r.register(
        edit("tyrian.remove_layer", "Delete layer", "Deletes a layer, or a group with everything in it").param(layer()),
        |ctx, a| change(ctx, |l| l.remove(a.int("layer"))),
    );
    r.register(
        edit("tyrian.move_layer", "Move layer", "Moves a layer up or down, or into or out of a group")
            .param(layer())
            .param(above())
            .param(group()),
        |ctx, a| change(ctx, |l| l.reorder(a.int("layer"), a.int("above"), a.int("group"))),
    );
    r.register(
        CommandSpec::new("tyrian.select_layer", "Select layer", Kind::View)
            .needs_document()
            .param(layer())
            .help("Picks the layer to work on in the window. Edits name their layer, so this is not part of the history"),
        |ctx, a| {
            let mut done = Ok(());
            // Not recorded, so there is nothing to take back.
            ctx.edit_active(|l: &mut Layers| {
                done = l.select(a.int("layer"));
                Box::new(|_| {})
            })?;
            done.map(|()| Effect::Done)
        },
    );
    r.register(
        edit("tyrian.rename_layer", "Rename layer", "Renames a layer").param(layer()).param(ParamSpec::required(
            "name",
            ParamKind::Text,
            "Its new name",
        )),
        |ctx, a| {
            let name = a.text("name").trim();
            if name.is_empty() {
                return Err("a layer needs a name".into());
            }
            change(ctx, |l| l.set(a.int("layer"), |e| e.name = name.into()))
        },
    );
    r.register(
        edit("tyrian.set_layer_visible", "Show or hide layer", "Shows or hides a layer").param(layer()).param(ParamSpec::required(
            "visible",
            ParamKind::Bool,
            "Whether it shows",
        )),
        |ctx, a| change(ctx, |l| l.set(a.int("layer"), |e| e.layer.visible = a.bool("visible"))),
    );
    r.register(
        edit("tyrian.set_layer_opacity", "Set layer opacity", "Sets how much of a layer shows").param(layer()).param(ParamSpec::required(
            "opacity",
            ParamKind::Float { min: Some(0.0), max: Some(1.0) },
            "0 to 1",
        )),
        |ctx, a| change(ctx, |l| l.set(a.int("layer"), |e| e.layer.opacity = a.float("opacity") as f32)),
    );
    r.register(
        edit("tyrian.set_layer_blend", "Set blend mode", "Sets how a layer mixes with what is below it").param(layer()).param(
            ParamSpec::required("mode", ParamKind::Text, "For example normal, multiply or soft-light; for a group also pass-through"),
        ),
        |ctx, a| {
            let mut known = Ok(());
            change(ctx, |l| {
                l.set(a.int("layer"), |e| known = set_blend(e, a.text("mode")))?;
                known
            })
        },
    );
    r.register(
        edit("tyrian.set_layer_clip", "Clip layer", "Shows a layer only where the one it is clipped to has pixels")
            .param(layer())
            .param(ParamSpec::required("clip", ParamKind::Bool, "Whether it is clipped to the layer below")),
        |ctx, a| change(ctx, |l| l.set(a.int("layer"), |e| e.layer.clip = a.bool("clip"))),
    );
}

fn set_blend(e: &mut Entry, wanted: &str) -> Result<(), String> {
    if e.is_group() && wanted == PASS_THROUGH {
        (e.layer.content, e.layer.blend) = (Content::Group { isolated: false }, BlendMode::Normal);
        return Ok(());
    }
    let mode = BlendMode::ALL.into_iter().find(|m| blend_name(*m) == wanted);
    e.layer.blend = mode.ok_or_else(|| {
        let names: Vec<_> = blend_modes(e.is_group()).collect();
        format!("no blend mode `{wanted}`; there are {}", names.join(", "))
    })?;
    if e.is_group() {
        e.layer.content = Content::Group { isolated: true };
    }
    Ok(())
}

/// The layers of a group with this mode mix with what is below the group, as if they were not in one.
/// With any other mode they mix on their own first.
pub(crate) const PASS_THROUGH: &str = "pass-through";

/// The modes `tyrian.set_layer_blend` takes, for a group or for any other layer.
pub fn blend_modes(group: bool) -> impl Iterator<Item = &'static str> {
    group.then_some(PASS_THROUGH).into_iter().chain(BlendMode::ALL.into_iter().map(blend_name))
}

/// A blend mode in commands: the last part of its name in the port.
pub(crate) fn blend_name(mode: BlendMode) -> &'static str {
    mode.capability().map_or("normal", |c| c.rsplit('.').next().unwrap_or(c))
}
