//! The woodcutter: a block put in is cut into smaller pieces of it with nothing lost, every way at
//! once to pick from. Recipes of `WOODCUTTING`, one input, its first output what is shown (a block
//! cut into stairs also gives the beam left over).

use weft_sdk::*;

pub use base_api::blocks::WOODCUTTER;
pub use base_api::recipes::WOODCUTTING;

pub use base_api::menus::WOODCUTTER as MENU;

pub fn register(r: &mut Registry) {
    r.block(&WOODCUTTER)
        .sound_group("wood")
        .facing(Facings::HORIZONTAL, Toward::Player)
        .default_facing(Dir::North)
        .states(|_, s| {
            let mut m = s;
            for (x, z) in [(1.0, 1.0), (28.0, 1.0), (1.0, 12.0), (28.0, 12.0)] {
                m = m.model_box_faces(
                    [x, 0.0, z],
                    [x + 3.0, 12.0, z + 3.0],
                    [
                        ("woodcutter", [0.0, 8.75, 0.75, 11.5]),
                        ("woodcutter", [0.0, 8.75, 0.75, 11.5]),
                        ("woodcutter", [0.0, 8.0, 0.75, 8.75]),
                        ("woodcutter", [0.0, 8.0, 0.75, 8.75]),
                        ("woodcutter", [0.0, 8.75, 0.75, 11.5]),
                        ("woodcutter", [0.0, 8.75, 0.75, 11.5]),
                    ],
                );
            }
            m.model_box_faces(
                [0.0, 12.0, 0.0],
                [32.0, 16.0, 16.0],
                [
                    ("woodcutter", [0.0, 4.0, 4.0, 5.0]),
                    ("woodcutter", [12.0, 4.0, 16.0, 5.0]),
                    ("woodcutter", [4.0, 4.0, 12.0, 8.0]),
                    ("woodcutter", [4.0, 4.0, 12.0, 8.0]),
                    ("woodcutter", [4.0, 0.0, 12.0, 1.0]),
                    ("woodcutter", [4.0, 8.0, 12.0, 9.0]),
                ],
            )
            .model_box_faces(
                [8.0, 16.0, 8.0],
                [24.0, 32.0, 8.1],
                [
                    ("woodcutter", UV_NO_FACE),
                    ("woodcutter", UV_NO_FACE),
                    ("woodcutter", UV_NO_FACE),
                    ("woodcutter", UV_NO_FACE),
                    ("woodcutter", [0.0, 12.0, 4.0, 16.0]),
                    ("woodcutter", [0.0, 12.0, 4.0, 16.0]),
                ],
            )
        })
        .hitbox([0.0; 3], [32.0, 16.0, 16.0])
        .hardness(2.5)
        .mined_by("axe", tool_tier::HAND)
        .opens(&MENU)
        .tab(&crate::tabs::FUNCTIONAL);
    r.menu(&MENU)
        .group("input", Slots::single().priority(1, ""))
        .group("results", Slots::grid(6, 2).output())
        .player_inventory()
        .recipes(&WOODCUTTING)
        .on_change(offer)
        .on_take(cut)
        .screen(|ui| {
            ui.panel("panel", S::column().pad(7.0).gap(4.0), |ui| {
                ui.title();
                ui.row(S::row().gap(6.0), |ui| {
                    ui.group("input");
                    ui.recipe_arrow();
                    ui.group("results");
                });
                ui.player_inventory(true);
            });
        });
    r.recipe_kind(&WOODCUTTING).inputs(1, 1).outputs(1, 2);
    // A whole block is 8 eighths: a slab or a vertical slab 4, stairs 6, a beam 2.
    r.shapeless(&WOODCUTTING, "#stairs/{m}", 1, &["#stairs_of/{m}"], 0)
        .output("#beam/{m}", 1);
    let cuts = [
        ("#slab_of/{m}", "#slab/{m}", 2),
        ("#vertical_slab_of/{m}", "#vertical_slab/{m}", 2),
        ("#beam_of/{m}", "#beam/{m}", 4),
        ("#eighth_of/{m}", "#eighth/{m}", 8),
        ("#slab/{m}", "#beam/{m}", 2),
        ("#slab/{m}", "#eighth/{m}", 4),
        ("#vertical_slab/{m}", "#beam/{m}", 2),
        ("#vertical_slab/{m}", "#eighth/{m}", 4),
        ("#stairs/{m}", "#beam/{m}", 3),
        ("#stairs/{m}", "#eighth/{m}", 6),
        ("#beam/{m}", "#eighth/{m}", 2),
    ];
    for (from, into, count) in cuts {
        r.shapeless(&WOODCUTTING, into, count, &[from], 0);
    }
    r.shapeless(&WOODCUTTING, "#large_planks/{m}", 1, &["#planks/{m}"], 0);
    r.shapeless(&WOODCUTTING, "#carved_planks/{m}", 1, &["#planks/{m}"], 0);
    r.shapeless(&WOODCUTTING, "#tiles/{m}", 1, &["#planks/{m}"], 0);
    r.shapeless(&WOODCUTTING, "#bricks/{m}", 1, &["#{m}"], 0);
    r.shapeless(&WOODCUTTING, "#tiles/{m}", 1, &["#{m}"], 0);
    r.shapeless(&WOODCUTTING, "#rock/{m}", 1, &["#{m}"], 0);
    r.shapeless(&WOODCUTTING, "#rock_pillar/{m}", 1, &["#{m}"], 0);
    r.shapeless(&WOODCUTTING, "#smooth_rock/{m}", 1, &["#{m}"], 0);
    r.shapeless(&WOODCUTTING, "#stripped_logs/{m}", 1, &["#logs/{m}"], 0);
}

/// What the block in the input can be cut into, a slot each.
fn offer(m: &MenuCtx) {
    let input = m.group("input").get(0);
    let results = m.group("results");
    let mut found = recipes_for(&WOODCUTTING, std::slice::from_ref(&input));
    for i in 0..results.len() {
        let out = found
            .next()
            .and_then(|r| r.outputs().first().map(|o| o.0))
            .unwrap_or_default();
        results.set(i, out);
    }
}

/// A result taken: one of the input goes, and what else the cut gives goes to the player.
fn cut(m: &MenuCtx) {
    let Some(i) = m.taken_in("results") else { return };
    let input = m.group("input");
    let mut stacks = [input.get(0)];
    let Some(recipe) = recipes_for(&WOODCUTTING, &stacks).nth(i as usize) else { return };
    if !recipe.consume(&mut stacks) {
        return;
    }
    input.set(0, stacks[0]);
    let w = m.world();
    for extra in recipe.roll_extras(&w) {
        let left = w.inventory(m.player()).insert(extra);
        if !left.is_empty()
            && let Some(e) = w.entity(m.player())
        {
            w.spawn_item(e.pos, left);
        }
    }
}
