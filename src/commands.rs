// SPDX-FileCopyrightText: 2026 Abyssinian Systems
// SPDX-License-Identifier: GPL-3.0-or-later

//! The command set `tyrian` (`docs/commands/tyrian.md`). Every command names its layer by id, so a recipe
//! needs no selection.

use crate::layers::Layers;
use abyss_hadal_core::{AppCommands, Args, CommandSpec, Context, Effect, Kind, ParamKind, ParamSpec, Value};
use abyss_hadal_port_raster::{BlendMode, Content};
use design_tokens::Rgba;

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

pub fn register(r: &mut AppCommands<'_>) {
    r.register(edit("tyrian.add_layer", "Add layer", "Adds an empty layer").param(name()).param(above()), |ctx, a| {
        change(ctx, |l| l.add(Content::pixels([0, 0]), a.text("name"), a.int("above")).map(drop))
    });
    r.register(
        edit("tyrian.add_fill_layer", "Add fill layer", "Adds a layer of one colour")
            .param(ParamSpec::required("color", ParamKind::Color, "sRGB #RRGGBB or #RRGGBBAA"))
            .param(name())
            .param(above()),
        |ctx, a| {
            let c = Rgba::parse(a.text("color")).ok_or("bad colour")?;
            let fill = Content::Fill([c.r, c.g, c.b, c.a].map(|v| f32::from(v) / 255.0));
            change(ctx, |l| l.add(fill, a.text("name"), a.int("above")).map(drop))
        },
    );
    r.register(edit("tyrian.remove_layer", "Delete layer", "Deletes a layer").param(layer()), |ctx, a| {
        change(ctx, |l| l.remove(a.int("layer")))
    });
    r.register(edit("tyrian.move_layer", "Move layer", "Moves a layer up or down").param(layer()).param(above()), |ctx, a| {
        change(ctx, |l| l.reorder(a.int("layer"), a.int("above")))
    });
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
        edit("tyrian.set_layer_blend", "Set blend mode", "Sets how a layer mixes with what is below it")
            .param(layer())
            .param(ParamSpec::required("mode", ParamKind::Text, "For example normal, multiply or soft-light")),
        |ctx, a| {
            let mode = blend_mode(a)?;
            change(ctx, |l| l.set(a.int("layer"), |e| e.layer.blend = mode))
        },
    );
    r.register(
        edit("tyrian.set_layer_clip", "Clip layer", "Shows a layer only where the one it is clipped to has pixels")
            .param(layer())
            .param(ParamSpec::required("clip", ParamKind::Bool, "Whether it is clipped to the layer below")),
        |ctx, a| change(ctx, |l| l.set(a.int("layer"), |e| e.layer.clip = a.bool("clip"))),
    );
}

fn blend_mode(a: &Args) -> Result<BlendMode, String> {
    let wanted = a.text("mode");
    BlendMode::ALL.into_iter().find(|m| blend_name(*m) == wanted).ok_or_else(|| {
        let names: Vec<_> = BlendMode::ALL.into_iter().map(blend_name).collect();
        format!("no blend mode `{wanted}`; there are {}", names.join(", "))
    })
}

/// A blend mode in commands: the last part of its name in the port.
fn blend_name(mode: BlendMode) -> &'static str {
    mode.capability().map_or("normal", |c| c.rsplit('.').next().unwrap_or(c))
}
