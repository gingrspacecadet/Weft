use weft_sdk::*;

use crate::items::{FLAMMABLE, FUEL};

pub use base_api::blocks::*;
use base_api::tree_kind::*;

/// What a cactus does to who touches it.
pub static PRICKED: DamageCause = DamageCause::named("cactus");

static TILLABLE: Tag = Tag::named("tillable");
pub(crate) static AIR_LIKE: Tag = Tag::named("air_like");
static NON_FULL_BLOCK: Tag = Tag::named("non_full_block");
static FENCES: Tag = Tag::named("fence");
static WALLS: Tag = Tag::named("wall");
static BOARDS: Tag = Tag::named("board");
static GLASS_PANES: Tag = Tag::named("glass_pane");
static SEAT_ENTITY: EntityKind = EntityKind::named("seat");
static GRASS_COVER: Condition = Condition::named("grass_cover");

#[derive(PartialEq)]
enum LogType {
    Regular,
    Stripped,
    Wood,
}

/// A log that grows into a tree of `leaves` (a cone, like a spruce, when `cone`).
fn log(r: &mut Registry, handle: &'static Block, wood: &str, wood_block: LogType) {
    let side = if wood_block == LogType::Stripped { format!("log_{wood}_stripped") } else { format!("log_{wood}") };
    let top = if wood_block == LogType::Stripped { format!("log_{wood}_top_stripped") } else { format!("log_{wood}_top") };
    let b = crate::leaf_decay::support(r.block(handle))
        .sound_group("wood")
        .hardness(2.0)
        .mined_by("axe", tool_tier::HAND)
        .set(&FLAMMABLE, 5)
        .set(&FUEL, 300);
    match wood_block {
        LogType::Wood => {
            b.tag(&format!("wood/{wood}"))
                .tag("wood")
                .facing(Facings::HORIZONTAL, Toward::Player)
                .texture(side.as_str())
                .tab(&crate::tabs::NATURAL);
        }
        LogType::Stripped => {
            b.tag(&format!("stripped_logs/{wood}"))
                .tag("stripped_logs")
                .axis()
                .texture(&side)
                .ends(&top)
                .tab(&crate::tabs::BUILDING);
        }
        LogType::Regular => {
            b.tag(&format!("logs/{wood}"))
                .tag("logs")
                .axis()
                .prop("placed", ["false", "true"])
                .placement(|_, props| props.set("placed", "true"))
                .texture(&side)
                .ends(&top)
                .tab(&crate::tabs::NATURAL);
        }
    }
}
fn storage_block(r: &mut Registry, block: &'static Block, material: &str, hardness: f32, tier: u32) {
    r.block(block)
        .sound_group("stone")
        .hardness(hardness)
        .mined_by("pickaxe", tier)
        .tag(&format!("ore_blocks/{}", material))
        .tab(&crate::tabs::BUILDING);
}

/// Dyed blocks' colors: name, glass tint, wool tint, the light the glass takes away per channel,
/// and the light a lamp of it gives (only the colors that have one).
#[rustfmt::skip]
pub(crate) const COLORS: &[(&str, u32, u32, [u8; 3])] = &[
//   name          glass     wool      filter
    ("white",      0xF9FFFE, 0xE9ECEC, [1, 1, 1]),
    ("yellow",     0xFCF305, 0xF8C627, [0, 1, 15]),
    ("orange",     0xFF8000, 0xF07613, [0, 7, 15]),
    ("red",        0xED3737, 0xB02E26, [0, 12, 12]),
    ("pink",       0xF228A4, 0xF38BAA, [1, 13, 5]),
    ("purple",     0x8A2BE2, 0x8932B8, [7, 12, 2]),
    ("blue",       0x375BFF, 0x3C44AA, [12, 12, 0]),
    ("light_blue", 0x02ABEA, 0x3AB3DA, [15, 5, 1]),
    ("green",      0x37C837, 0x5E7C16, [12, 0, 12]),
    ("dark_green", 0x17A817, 0x3E4C06, [14, 5, 14]),
    ("brown",      0x8B5A2B, 0x835432, [7, 10, 12]),
    ("ochre",      0xC49A3A, 0xB08A2E, [3, 6, 12]),
    ("light_gray", 0xC6C6C6, 0x9D9D97, [3, 3, 3]),
    ("gray",       0x8A8A8A, 0x6B6B6B, [7, 7, 7]),
    ("dark_gray",  0x4A4A4A, 0x3A3A3A, [11, 11, 11]),
    ("black",      0x1D1D21, 0x1D1D21, [13, 13, 13]),
];

fn leaves(r: &mut Registry, handle: &'static Block, tex: &str, tint: bool, sapling: &Block, sapling_chance: f32) {
    let mut b = crate::leaf_decay::leaves(r.block(handle))
        .sound_group("grass")
        .texture(tex)
        .hardness(0.2)
        .cutout()
        .light_opacity(1)
        .tag("leaves")
        .signal_blocker()
        .mined_by("shears", tool_tier::HAND)
        .tab(&crate::tabs::NATURAL);
    if tint {
        b = b.tint_kind(&tints::FOLIAGE);
    }
    std::mem::drop(b);
    // Vanilla: a sapling one time in 20, oak leaves an apple one time in 200.
    let mut table = r.loot(handle).pool(
        Pool::new()
            .when(Cond::tool("#tools/shears"))
            .item(handle.name()),
    );
    let no_shears = !Cond::tool("#tools/shears");
    table = table.pool(
        Pool::new()
            .when(no_shears.clone())
            .when(Cond::chance(sapling_chance))
            .item(sapling.name()),
    );
    if std::ptr::eq(handle, &OAK_LEAVES) {
        table.pool(
            Pool::new()
                .when(no_shears)
                .when(Cond::chance(0.005))
                .item("apple"),
        );
    }
}
fn berry_leaves(
    r: &mut Registry,
    handle: &'static Block,
    texture: &'static str,
    texture_berried: &'static str,
    item: &'static Item,
    sapling: &Block,
    sapling_chance: f32,
) {
    crate::leaf_decay::leaves(r.block(handle))
        .sound_group("grass")
        .prop("berried", ["false", "true"])
        .hardness(0.2)
        .cutout()
        .light_opacity(1)
        .tag("leaves")
        .signal_blocker()
        .mined_by("shears", tool_tier::HAND)
        .tab(&crate::tabs::NATURAL)
        .texture(texture_berried)
        .states(|p, s| s.texture(if p.is("berried", "true") { texture_berried } else { texture }))
        .on_use(move |u| pick_berries(u, item));
    r.loot(handle)
        .pool(
            Pool::new()
                .when(Cond::tool("#tools/shears"))
                .item(handle.name()),
        )
        .pool(
            Pool::new()
                .when(Cond::state("berried=true"))
                .items(item.name(), 1, 1),
        )
        .pool(
            Pool::new()
                .when(!Cond::tool("#tools/shears"))
                .when(Cond::chance(sapling_chance))
                .item(sapling.name()),
        );
}

/// One plane of the chain that hangs a lantern from the cell above.
fn chain_segment_faces(tex: &'static str, uv: [f32; 4]) -> [(&'static str, [f32; 4]); 6] {
    [("", UV_NO_FACE), ("", UV_NO_FACE), ("", UV_NO_FACE), ("", UV_NO_FACE), (tex, uv), (tex, uv)]
}

fn plant<'a>(r: &'a mut Registry, handle: &'static Block, tex: &str) -> BlockBuilder<'a> {
    r.loot(handle).pool(
        Pool::new()
            .when(Cond::tool("#tools/shears"))
            .item(handle.name()),
    );
    let b = r
        .block(handle)
        .sound_group("grass")
        .texture(tex)
        .plant()
        .replaceable()
        .hitbox([5.0, 0.0, 5.0], [11.0, 10.0, 11.0])
        .random_offset(0.125)
        .random_height_scale(0.9, 1.1)
        .random_yaw(0.0, 90.0)
        .needs_below("#plant_soil")
        .tab(&crate::tabs::NATURAL);
    b
}
fn stone<'a>(r: &'a mut Registry, block: &'static Block) -> BlockBuilder<'a> {
    r.block(block)
        .sound_group("stone")
        .hardness(1.5)
        .mined_by("pickaxe", 0)
        .tab(&crate::tabs::BUILDING)
}
fn glass<'a>(r: &'a mut Registry, block: &'static Block) -> BlockBuilder<'a> {
    r.block(block)
        .signal_blocker()
        .sound_group("glass")
        .cutout()
        .cull_same()
        .hardness(0.3)
        .drops_nothing()
}
fn full_block_face(state: u32) -> bool {
    block_info(state).is_some_and(|i| i.solid()) && !NON_FULL_BLOCK.on_block(state) && !BOARDS.on_block(state)
}

fn pane_connects(state: u32) -> bool {
    GLASS_PANES.on_block(state) || full_block_face(state)
}

fn glass_pane<'a>(r: &'a mut Registry, block: &'static Block) -> BlockBuilder<'a> {
    let mut b = glass(r, block).tag("glass_pane").tag(NON_FULL_BLOCK.name());
    for d in Facings::HORIZONTAL.dirs() {
        b = b.prop(d.name(), ["false", "true"]);
    }
    b = b.states(|p, s| {
        let connected = |d: Dir| p.is(d.name(), "true");
        let mut post = [("", UV_FROM_BOX); 6];
        for d in Facings::HORIZONTAL.dirs().filter(|&d| connected(d)) {
            post[d.face() as usize] = ("", UV_NO_FACE);
        }
        let mut s = s
            .model_box_faces([7.0, 0.0, 7.0], [9.0, 16.0, 9.0], post)
            .hitbox([7.0, 0.0, 7.0], [9.0, 16.0, 9.0]);

        for d in Facings::HORIZONTAL.dirs().filter(|&d| connected(d)) {
            let (min, max) = match d {
                Dir::North => ([7.0, 0.0, 0.0], [9.0, 16.0, 7.0]),
                Dir::South => ([7.0, 0.0, 9.0], [9.0, 16.0, 16.0]),
                Dir::West => ([0.0, 0.0, 7.0], [7.0, 16.0, 9.0]),
                Dir::East => ([9.0, 0.0, 7.0], [16.0, 16.0, 9.0]),
                _ => unreachable!(),
            };
            // The face toward the post is inside the union: don't draw it.
            let mut faces = [("", UV_FROM_BOX); 6];
            faces[d.opposite().face() as usize] = ("", UV_NO_FACE);
            s = s.model_box_faces(min, max, faces).hitbox(min, max);
        }
        s
    });
    for d in Facings::HORIZONTAL.dirs() {
        b = b.derived(d.name(), move |n| if pane_connects(n.at(d)) { "true" } else { "false" });
    }
    b
}

fn pick_berries(u: &mut Use, berry: &'static Item) -> bool {
    let w = u.world();
    let p = u.pos();
    if w.prop(p, "berried") != Some("true") {
        return false;
    }
    if !w.prop_set(p, "berried", "false") {
        return false;
    }
    w.spawn_item(block_center(p), berry.stack(1));
    true
}

fn generate_shapes(r: &mut Registry, block: &'static Block, generate_wall: bool) {
    r.stairs(block.name())
        .tag(NON_FULL_BLOCK.name())
        .tag(&format!("stairs/{}", block.path()))
        .tab(&crate::tabs::BUILDING);
    r.slabs(block.name())
        .tag(NON_FULL_BLOCK.name())
        .tag(&format!("slab/{}", block.path()))
        .tab(&crate::tabs::BUILDING);
    r.vertical_slabs(block.name())
        .tag(NON_FULL_BLOCK.name())
        .tag(&format!("vertical_slab/{}", block.path()))
        .tab(&crate::tabs::BUILDING);
    r.beams(block.name())
        .tag(NON_FULL_BLOCK.name())
        .tag(&format!("beam/{}", block.path()))
        .tab(&crate::tabs::BUILDING);
    r.eighths(block.name())
        .tag(NON_FULL_BLOCK.name())
        .tag(&format!("eighth/{}", block.path()))
        .tab(&crate::tabs::BUILDING);
    if generate_wall {
        wall(r, block.name());
    }
}

fn stone_blockset(
    r: &mut Registry,
    set_name: &str,
    stone_block: Option<&'static Block>,
    cobblestone: Option<&'static Block>,
    mossy_cobblestone: Option<&'static Block>,
    smooth: Option<&'static Block>,
    bricks: Option<&'static Block>,
    cracked_bricks: Option<&'static Block>,
    mossy_bricks: Option<&'static Block>,
    tiles: Option<&'static Block>,
    cracked_tiles: Option<&'static Block>,
    mossy_tiles: Option<&'static Block>,
    pillar: Option<&'static Block>,
) {
    if let Some(stone_block) = stone_block {
        let mut stone = stone(r, stone_block)
            .tag("stone_ore_replaceables")
            .tag("rock")
            .tag(&format!("rock/{}", set_name))
            .tag(set_name);
        if let Some(cobblestone) = cobblestone {
            stone = stone.drops(cobblestone.name(), 1);
        }
        std::mem::drop(stone);
        generate_shapes(r, stone_block, true);
    }
    if let Some(cobblestone) = cobblestone {
        stone(r, cobblestone)
            .tag("cobblestone")
            .tag("materials/stone")
            .tag(&format!("cobblestone/{}", set_name));
        generate_shapes(r, cobblestone, true);
    }
    if let Some(mossy_cobblestone) = mossy_cobblestone {
        stone(r, mossy_cobblestone)
            .tag("mossy_cobblestone")
            .tag(&format!("mossy_cobblestone/{}", set_name));
        generate_shapes(r, mossy_cobblestone, true);
    }
    if let Some(smooth) = smooth {
        stone(r, smooth)
            .tag("smooth_rock")
            .tag(&format!("smooth_rock/{}", set_name))
            .tag(set_name);
        generate_shapes(r, smooth, true);
    }
    if let Some(bricks) = bricks {
        stone(r, bricks)
            .tag("bricks")
            .tag(&format!("bricks/{}", set_name))
            .tag(set_name);
        generate_shapes(r, bricks, true);
    }
    if let Some(cracked_bricks) = cracked_bricks {
        stone(r, cracked_bricks)
            .tag("cracked_bricks")
            .tag(&format!("cracked_bricks/{}", set_name));
        generate_shapes(r, cracked_bricks, true);
    }
    if let Some(mossy_bricks) = mossy_bricks {
        stone(r, mossy_bricks)
            .tag("mossy_bricks")
            .tag(&format!("mossy_bricks/{}", set_name));
        generate_shapes(r, mossy_bricks, true);
    }
    if let Some(tiles) = tiles {
        stone(r, tiles)
            .tag("tiles")
            .tag(&format!("tiles/{}", set_name))
            .tag(set_name);
        generate_shapes(r, tiles, true);
    }
    if let Some(cracked_tiles) = cracked_tiles {
        stone(r, cracked_tiles)
            .tag("cracked_tiles")
            .tag(&format!("cracked_tiles/{}", set_name));
        generate_shapes(r, cracked_tiles, true);
    }
    if let Some(mossy_tiles) = mossy_tiles {
        stone(r, mossy_tiles)
            .tag("mossy_tiles")
            .tag(&format!("mossy_tiles/{}", set_name));
        generate_shapes(r, mossy_tiles, true);
    }
    if let Some(pillar) = pillar {
        stone(r, pillar)
            .tag("rock_pillar")
            .tag(&format!("rock_pillar/{}", set_name))
            .top(&format!("{}_pillar_top", set_name))
            .bottom(&format!("{}_pillar_top", set_name))
            .tag(set_name);
    }
}
fn side_plate(d: Dir, thickness: f32) -> ([f32; 3], [f32; 3]) {
    let (mut min, mut max) = ([0.0; 3], [16.0; 3]);
    let axis = d.face() as usize / 2;
    if d.face() % 2 == 0 {
        max[axis] = thickness;
    } else {
        min[axis] = 16.0 - thickness;
    }
    (min, max)
}
fn board<'a>(r: &'a mut Registry, block: &'static Block, thickness: f32) -> BlockBuilder<'a> {
    let sides: Vec<Dir> = Facings::ALL.dirs().collect();
    let mut b = r.block(block).grid_placement();
    for (i, d) in sides.iter().enumerate() {
        b = b.prop(d.name(), if i == 0 { ["true", "false"] } else { ["false", "true"] });
    }
    b = b
        .placement(|place, props| {
            let look = place.look_dir();
            let on = Dir::nearest([look.x as f32, look.y as f32, look.z as f32], Facings::ALL);
            for d in Facings::ALL.dirs() {
                props.set(d.name(), if d == on { "true" } else { "false" });
            }
        })
        .merge(|place, props| {
            for d in Facings::ALL.dirs() {
                if place.placed(d.name()) == Some("true") {
                    props.set(d.name(), "true");
                }
            }
        });
    for &d in &sides {
        let (min, max) = side_plate(d, thickness);
        let left = format!("{}=false", d.name());
        let alone = sides
            .iter()
            .filter(|&&o| o != d)
            .map(|o| format!("{}=false", o.name()))
            .collect::<Vec<_>>()
            .join(",");
        // let off = Rule::neighbor()
        //     .when(Cond::new(&format!("!side({})", d.name())))
        //     .sheds(&left);
        b = b.state_where(&format!("{}=true", d.name()), move |s| s.piece(min, max, &left, &alone).model_box(min, max));
    }
    let all_off = sides
        .iter()
        .map(|d| format!("{}=false", d.name()))
        .collect::<Vec<_>>()
        .join(",");
    b.state_where(&all_off, |s| s.air())
        .tag(abi::comp::block::ON_SIDES)
}
fn fence_connectable(state: u32) -> bool {
    FENCES.on_block(state) || (block_info(state).is_some_and(|i| i.solid()) && !NON_FULL_BLOCK.on_block(state))
}

fn connects_on(w: &World, at: BlockPos, side: Dir, connectable: fn(u32) -> bool) -> bool {
    w.parts(at)
        .into_iter()
        .any(|s| if BOARDS.on_block(s) { state_prop(s, side.name()) == Some("true") } else { connectable(s) })
}

fn refresh_sides(w: &World, p: BlockPos) {
    if !FENCES.on_block(w.block(p)) {
        return;
    }
    for d in Facings::HORIZONTAL.dirs() {
        let o = d.offset();
        let want = if connects_on(w, p.offset(o.x, o.y, o.z), d.opposite(), fence_connectable) { "true" } else { "false" };
        if w.prop(p, d.name()) != Some(want) {
            w.prop_set(p, d.name(), want);
        }
    }
}

fn refresh_fence_low(w: &World, p: BlockPos) {
    let parts = w.parts(p);
    if !parts.iter().any(|&s| FENCES.on_block(s)) {
        return;
    }
    let low = parts
        .iter()
        .any(|&s| BOARDS.on_block(s) && state_prop(s, "up") == Some("true"));
    let want = if low { "true" } else { "false" };
    if w.prop(p, "low") != Some(want) {
        w.prop_set(p, "low", want);
    }
}

fn refresh_diagonals(w: &World, p: BlockPos) {
    if !FENCES.on_block(w.block(p)) {
        return;
    }
    for (prop, dx, dz) in [("north_east", 1, -1), ("north_west", -1, -1), ("south_east", 1, 1), ("south_west", -1, 1)] {
        let diagonal = w
            .parts(p.offset(dx, 0, dz))
            .into_iter()
            .any(|s| FENCES.on_block(s));
        let side_x = if dx > 0 { Dir::West } else { Dir::East };
        let side_z = if dz > 0 { Dir::North } else { Dir::South };
        let beside_x = connects_on(w, p.offset(dx, 0, 0), side_x, fence_connectable);
        let beside_z = connects_on(w, p.offset(0, 0, dz), side_z, fence_connectable);
        let want = if diagonal && !beside_x && !beside_z { "true" } else { "false" };
        if w.prop(p, prop) != Some(want) {
            w.prop_set(p, prop, want);
        }
    }
}
fn refresh_diagonals_around(w: &World, p: BlockPos) {
    refresh_diagonals(w, p);
    for (dx, dz) in [(1, -1), (-1, -1), (1, 1), (-1, 1)] {
        refresh_diagonals(w, p.offset(dx, 0, dz));
    }
}
fn diagonal_rail<'a>(s: State<'a>, angle: f32, hit: ([f32; 3], [f32; 3])) -> State<'a> {
    const LEN: f32 = 8.0 * std::f32::consts::SQRT_2;
    let mut s = s.hitbox(hit.0, hit.1);
    for y in [6.0_f32, 12.0] {
        s = s
            .model_box([8.0, y, 6.5], [8.0 + LEN, y + 3.0, 9.5])
            .tilted([8.0, 0.0, 8.0], Dir::Up, angle);
    }
    s
}
fn fence(r: &mut Registry, block: &'static Block, name: &'static str) {
    let b = r
        .block(block)
        .texture(&format!("planks_{}", name))
        .sound_group("wood")
        .hardness(2.0)
        .mined_by("axe", tool_tier::HAND)
        .tag("fence")
        .tag(&format!("fence/{}", name))
        .tag(NON_FULL_BLOCK.name());
    b.prop("north", ["false", "true"])
        .prop("east", ["false", "true"])
        .prop("south", ["false", "true"])
        .prop("west", ["false", "true"])
        .prop("north_east", ["false", "true"])
        .prop("north_west", ["false", "true"])
        .prop("south_east", ["false", "true"])
        .prop("south_west", ["false", "true"])
        .prop("low", ["false", "true"])
        .shares_cell_with("#water")
        .shares_cell_with("#board")
        .on_neighbor(|e| {
            let w = e.world();
            refresh_sides(&w, e.pos());
            refresh_diagonals_around(&w, e.pos());
            refresh_fence_low(&w, e.pos());
        })
        .on_place(|w, b| {
            refresh_diagonals_around(w, b.pos);
            refresh_fence_low(w, b.pos);
        })
        .on_break(|w, b| refresh_diagonals_around(w, b.pos))
        .states(move |p, s| {
            let top = if p.is("low", "true") { 15.0 } else { 16.0 };
            let post = ([6.0, 0.0, 6.0], [10.0, top, 10.0]);
            let side = format!("log_{name}_stripped");
            let top = format!("log_{name}_top_stripped");
            let mut s = s
                .model_box_faces(
                    post.0,
                    post.1,
                    [
                        (&side, UV_FROM_BOX),
                        (&side, UV_FROM_BOX),
                        (&top, UV_FROM_BOX),
                        (&top, UV_FROM_BOX),
                        (&side, UV_FROM_BOX),
                        (&side, UV_FROM_BOX),
                    ],
                )
                .hitbox(post.0, post.1);
            for d in Facings::HORIZONTAL
                .dirs()
                .filter(|d| p.is(d.name(), "true"))
            {
                let o = d.offset().to_array().map(|v| v as f32);
                let lo = [0usize, 2].map(|a| {
                    if o[a] < 0.0 {
                        0.0
                    } else if o[a] > 0.0 {
                        10.0
                    } else {
                        6.5
                    }
                });
                let hi = [0usize, 2].map(|a| {
                    if o[a] < 0.0 {
                        6.0
                    } else if o[a] > 0.0 {
                        16.0
                    } else {
                        9.5
                    }
                });
                for y in [6.0_f32, 12.0] {
                    let min = [lo[0], y, lo[1]];
                    let max = [hi[0], y + 3.0, hi[1]];
                    s = s.model_box(min, max).hitbox(min, max);
                }
            }
            for (prop, angle, min, max) in [
                ("north_east", 45.0, [8.0, 0.0, 0.0], [16.0, 16.0, 8.0]),
                ("north_west", 135.0, [0.0, 0.0, 0.0], [8.0, 16.0, 8.0]),
                ("south_east", -45.0, [8.0, 0.0, 8.0], [16.0, 16.0, 16.0]),
                ("south_west", -135.0, [0.0, 0.0, 8.0], [8.0, 16.0, 16.0]),
            ] {
                if p.is(prop, "true") {
                    s = diagonal_rail(s, angle, (min, max));
                }
            }
            s
        })
        .tab(&crate::tabs::BUILDING);
}
fn wall_connectable(state: u32) -> bool {
    WALLS.on_block(state) || (block_info(state).is_some_and(|i| i.solid()) && !NON_FULL_BLOCK.on_block(state))
}

fn refresh_wall_sides(w: &World, p: BlockPos) {
    if !WALLS.on_block(w.block(p)) {
        return;
    }
    for d in Facings::HORIZONTAL.dirs() {
        let o = d.offset();
        let want = if connects_on(w, p.offset(o.x, o.y, o.z), d.opposite(), wall_connectable) { "true" } else { "false" };
        if w.prop(p, d.name()) != Some(want) {
            w.prop_set(p, d.name(), want);
        }
    }
    let tall = if connects_on(w, p.offset(0, 1, 0), Dir::Down, wall_connectable) { "true" } else { "false" };
    if w.prop(p, "tall") != Some(tall) {
        w.prop_set(p, "tall", tall);
    }
}

/// name is expected to be a valid block name
fn wall<'a>(r: &'a mut Registry, name: &str) -> BlockBuilder<'a> {
    r.tag(&format!("wall_of/{}", name), &[name]);
    let b = r
        .block(Block::generated(format!("{}_wall", name.to_string())))
        .texture(name)
        .sound_group("stone")
        .hardness(1.5)
        .mined_by("pickaxe", 0)
        .shares_cell_with("#water")
        .tag(NON_FULL_BLOCK.name());
    let b = if name == "sandstone" { b.top("sandstone_top").bottom("sandstone_bottom") } else { b };
    b.prop("north", ["false", "true"])
        .prop("east", ["false", "true"])
        .prop("south", ["false", "true"])
        .prop("west", ["false", "true"])
        .prop("tall", ["false", "true"])
        .on_neighbor(|e| refresh_wall_sides(&e.world(), e.pos()))
        .states(|p, s| {
            let straight = (p.is("north", "true") && p.is("south", "true") && !p.is("east", "true") && !p.is("west", "true"))
                || (p.is("east", "true") && p.is("west", "true") && !p.is("north", "true") && !p.is("south", "true"));
            let top = if p.is("tall", "true") { 16.0 } else { 14.0 };
            let post = ([4.0, 0.0, 4.0], [12.0, 16.0, 12.0]);
            let mut s = if straight { s } else { s.model_box(post.0, post.1) };
            for d in Facings::HORIZONTAL
                .dirs()
                .filter(|d| p.is(d.name(), "true"))
            {
                let o = d.offset().to_array().map(|v| v as f32);
                let lo = [0usize, 2].map(|a| {
                    if o[a] < 0.0 {
                        0.0
                    } else if o[a] > 0.0 {
                        8.0
                    } else {
                        4.0
                    }
                });
                let hi = [0usize, 2].map(|a| {
                    if o[a] < 0.0 {
                        8.0
                    } else if o[a] > 0.0 {
                        16.0
                    } else {
                        12.0
                    }
                });
                s = s.model_box([lo[0], 0.0, lo[1]], [hi[0], top, hi[1]]);
            }
            s
        })
        .tag("wall")
        .tag(&format!("wall/{}", name))
        .tab(&crate::tabs::BUILDING)
}
fn seat<'a>(r: &'a mut Registry, block: &'static Block, color_name: &str, tint: u32) -> BlockBuilder<'a> {
    let side = format!("seat_side seat_pillow#{tint:06x}");
    let planks = "planks_oak";
    r.block(block)
        .sound_group("wood")
        .hardness(0.5)
        .mined_by("axe", tool_tier::HAND)
        .tag("seat")
        .tag(&format!("seat/{}", color_name))
        .tag(NON_FULL_BLOCK.name())
        .on_use(|u| {
            let w = u.world();
            let player = u.player();
            let center = w.block_center(u.pos());
            let seat = w
                .entities_near(center, 0.01, Some(&SEAT_ENTITY))
                .into_iter()
                .find(|&id| w.riders(id).iter().all(Option::is_none))
                .unwrap_or_else(|| w.spawn(&SEAT_ENTITY, center));
            w.mount(player, seat)
        })
        .on_break(|w, b| {
            let center = w.block_center(b.pos);
            for id in w.entities_near(center, 0.01, Some(&SEAT_ENTITY)) {
                for rider in w.riders(id).into_iter().flatten() {
                    w.dismount(rider);
                }
                w.despawn(id);
            }
        })
        .states(move |_, s| {
            s.model_box_faces(
                [0.0, 0.0, 0.0],
                [16.0, 8.0, 16.0],
                [
                    (&side, UV_FROM_BOX),
                    (&side, UV_FROM_BOX),
                    (&planks, UV_FROM_BOX),
                    (&format!("seat_top#{tint:06x}"), UV_FROM_BOX),
                    (&side, UV_FROM_BOX),
                    (&side, UV_FROM_BOX),
                ],
            )
        })
        .tab(&crate::tabs::FUNCTIONAL)
}
/// Sand and gravel: with nothing under them they fall as an entity and land as a block.
pub fn register(r: &mut Registry) {
    r.condition(&GRASS_COVER, |ctx| {
        let Some(w) = ctx.world() else { return false };
        let frame = w.frame().unwrap_or(0);
        let Some(local) = w
            .in_space(0)
            .and_then(|root| root.point_in(frame, ctx.pos()))
        else {
            return false;
        };
        let above = block_pos_of(local).offset(0, 1, 0);
        w.block_loaded(above).is_some()
            && w.parts(above)
                .into_iter()
                .all(|block| liquid_of(block).is_none() && (NON_FULL_BLOCK.on_block(block) || AIR_LIKE.on_block(block)))
    });
    r.block(&DIRT)
        .sound_group("gravel")
        .hardness(0.5)
        .mined_by("shovel", tool_tier::HAND)
        .tag("dirt")
        .tag("tillable")
        .spread_result("grass_grow", GRASS.name())
        .tab(&crate::tabs::NATURAL);
    r.block(&COARSE_DIRT)
        .sound_group("gravel")
        .hardness(0.6)
        .mined_by("shovel", tool_tier::HAND)
        .tag("dirt")
        .tag("tillable")
        .tab(&crate::tabs::NATURAL);
    r.block(&GRASS)
        .sound_group("grass")
        .texture("dirt")
        .top("grass_top")
        .tint_kind(&tints::GRASS)
        .sides("dirt")
        .layer("grass_side_overlay")
        .tint_kind(&tints::GRASS)
        .hardness(0.6)
        .mined_by("shovel", tool_tier::HAND)
        .drops("dirt", 1)
        .tag("dirt")
        .tag("tillable")
        // Vanilla's pace: a minute or so under a block, many minutes to cover bare dirt.
        .spreads("#grass_spreads_to", 765.0, 9)
        .spread_kind("grass_grow")
        .spread_when(Cond::new("light(9.., up) & !covered") & Cond::from(&GRASS_COVER))
        .smothered_into("dirt", 68.0)
        .tab(&crate::tabs::NATURAL);
    r.block(&SNOWY_GRASS)
        .sound_group("grass")
        .texture("grass_snow_side")
        .top("snow")
        .bottom("dirt")
        .hardness(0.6)
        .mined_by("shovel", tool_tier::HAND)
        .drops("dirt", 1)
        .tag("dirt")
        .tag("tillable")
        .tab(&crate::tabs::NATURAL);
    r.block(&SAND)
        .sound_group("sand")
        .hardness(0.5)
        .mined_by("shovel", tool_tier::HAND)
        .tag("sand")
        .falling()
        .tab(&crate::tabs::NATURAL);
    r.block(&GRAVEL)
        .sound_group("gravel")
        .hardness(0.6)
        .mined_by("shovel", tool_tier::HAND)
        .falling()
        .tab(&crate::tabs::NATURAL);
    // Vanilla: flint one time in ten instead of the gravel.
    r.loot(&GRAVEL).pool(
        Pool::new()
            .when(Cond::harvested())
            .entry(Entry::item("flint"))
            .entry(Entry::item("gravel").weight(9)),
    );
    r.block(&CLAY)
        .sound_group("gravel")
        .hardness(0.6)
        .mined_by("shovel", tool_tier::HAND)
        .tag("clay")
        .drops("clay_ball", 4)
        .tab(&crate::tabs::NATURAL);
    r.block(&SNOW)
        .sound_group("sand")
        .hardness(0.2)
        .mined_by("shovel", tool_tier::HAND)
        .tab(&crate::tabs::NATURAL);
    // Blue lamps and glass are made with it.
    r.block(&ICE)
        .signal_blocker()
        .sound_group("glass")
        .tag("ice")
        .hardness(0.5)
        .translucent()
        .light_opacity(2)
        .friction(0.98)
        .mined_by("pickaxe", tool_tier::HAND)
        .drops_nothing()
        .tag("dye_source/blue")
        .tab(&crate::tabs::NATURAL);
    r.block(&OBSIDIAN)
        .immovable()
        .sound_group("stone")
        .hardness(50.0)
        .mined_by("pickaxe", tool_tier::DIAMOND)
        .tab(&crate::tabs::NATURAL);
    r.block(&CHAIN)
        .sound_group("stone")
        .texture("chain1")
        .cutout()
        .hardness(0.5)
        .not_solid()
        .hitbox([6.0, 0.0, 6.0], [10.0, 16.0, 10.0])
        .model_box_faces(
            [0.0, 0.0, 8.0],
            [16.0, 16.0, 8.0],
            [
                ("", UV_NO_FACE),
                ("", UV_NO_FACE),
                ("", UV_NO_FACE),
                ("", UV_NO_FACE),
                ("chain1", [0.0, 0.0, 16.0, 16.0]),
                ("chain1", [0.0, 0.0, 16.0, 16.0]),
            ],
        )
        .unshaded()
        .tilted([8.0, 0.0, 8.0], Dir::Up, 45.0)
        .model_box_faces(
            [0.0, 0.0, 8.0],
            [16.0, 16.0, 8.0],
            [
                ("", UV_NO_FACE),
                ("", UV_NO_FACE),
                ("", UV_NO_FACE),
                ("", UV_NO_FACE),
                ("chain2", [0.0, 0.0, 16.0, 16.0]),
                ("chain2", [0.0, 0.0, 16.0, 16.0]),
            ],
        )
        .unshaded()
        .tilted([8.0, 0.0, 8.0], Dir::Up, -45.0)
        .item_sprite(Dir::North)
        .tag("chain")
        .rule(
            Rule::neighbor()
                .when(!(Cond::side(Dir::Up, "") | Cond::side(Dir::Up, "#chain")))
                .breaks(),
        )
        .tab(&crate::tabs::BUILDING);
    fn lantern_chain(body: State) -> State {
        body.model_box_faces([6.0, 11.0, 8.0], [10.0, 16.0, 8.0], chain_segment_faces("chain2", [6.0, 0.0, 10.0, 4.0]))
            .unshaded()
            .tilted([8.0, 12.0, 8.0], Dir::Up, 45.0)
            .model_box_faces([6.0, 11.0, 8.0], [10.0, 16.0, 8.0], chain_segment_faces("chain1", [6.0, 0.0, 10.0, 4.0]))
            .unshaded()
            .tilted([8.0, 12.0, 8.0], Dir::Up, -45.0)
            .hitbox([6.0, 11.0, 6.0], [10.0, 16.0, 10.0])
    }
    fn iron_faces() -> [(&'static str, [f32; 4]); 6] {
        const Y: f32 = 9.0;
        [
            ("iron_block", [5.0, Y, 15.0, Y + 2.0]),
            ("iron_block", [5.0, Y, 15.0, Y + 2.0]),
            ("iron_block", [5.0, Y, 10.0, 15.0]),
            ("iron_block", [5.0, Y, 10.0, 15.0]),
            ("iron_block", [1.0, Y, 5.0, Y + 2.0]),
            ("iron_block", [1.0, Y, 5.0, Y + 2.0]),
        ]
    }
    fn lantern_faces() -> [(&'static str, [f32; 4]); 6] {
        let side = ("lantern_side", [4.0, 3.0, 12.0, 14.0]);
        let metal = ("lantern_bottom", [4.0, 4.0, 12.0, 12.0]);
        [side, side, metal, metal, side, side]
    }
    fn lantern_bars_faces() -> [(&'static str, [f32; 4]); 6] {
        let side = ("lantern_bars", [4.0, 3.0, 12.0, 14.0]);
        let metal = ("lantern_bars_bottom", [4.0, 4.0, 12.0, 12.0]);
        [side, side, metal, metal, side, side]
    }
    r.block(&LANTERN)
        .sound_group("stone")
        .cutout()
        .hardness(0.5)
        .light_rgb(15, 14, 13)
        // Solid for the player, but walls and fences do not join to a light fixture.
        .tag(NON_FULL_BLOCK.name())
        .facing(Facings::HORIZONTAL, Toward::Face)
        .prop("mount", ["floor", "ceiling", "wall"])
        .placement(|place, props| {
            props.set(
                "mount",
                match place.face() {
                    Dir::Up => "floor",
                    Dir::Down => "ceiling",
                    _ => "wall",
                },
            );
        })
        .hitbox([3.0, 0.0, 3.0], [13.0, 11.0, 13.0])
        .states(|p, s| {
            let body = s
                .model_box_faces([4.0, 0.0, 4.0], [12.0, 11.0, 12.0], lantern_faces())
                .model_box_faces([3.0, 0.0, 3.0], [13.0, 11.0, 13.0], lantern_bars_faces());
            if p.is("mount", "wall") {
                // The pole is written toward the south; facing turns it to the clicked side. A
                // wall mount hangs on that pole, not on a chain.
                lantern_chain(body)
                    .hitbox([6.0, 14.0, 6.0], [10.0, 16.0, 16.0])
                    .model_box_faces([6.0, 14.0, 6.0], [10.0, 16.0, 16.0], iron_faces())
                    .needs(Dir::South, "")
            } else if p.is("mount", "ceiling") {
                lantern_chain(body).rule(
                    Rule::neighbor()
                        .when(!(Cond::side(Dir::Up, "") | Cond::side(Dir::Up, "#chain")))
                        .breaks(),
                )
            } else {
                body.needs_below("")
            }
        })
        .tab(&crate::tabs::BUILDING);
    for (block, drop, count, material, tier) in [
        (&COAL_ORE, "coal", 1, "coal", tool_tier::WOOD),
        (&IRON_ORE, "raw_iron", 1, "iron", tool_tier::STONE),
        (&GOLD_ORE, "raw_gold", 1, "gold", tool_tier::IRON),
        (&COPPER_ORE, "raw_copper", 1, "copper", tool_tier::STONE),
        (&DIAMOND_ORE, "diamond", 1, "diamond", tool_tier::IRON),
        (&REDSTONE_ORE, "redstone", 4, "redstone", tool_tier::IRON),
    ] {
        base_api::ores::Ore { material, drop, count, tier, overlay: &format!("{material}_ore") }.register(r, block);
    }
    log(r, &OAK_LOG, "oak", LogType::Regular);
    log(r, &STRIPPED_OAK_LOG, "oak", LogType::Stripped);
    log(r, &OAK_WOOD, "oak", LogType::Wood);
    log(r, &BIRCH_LOG, "birch", LogType::Regular);
    log(r, &STRIPPED_BIRCH_LOG, "birch", LogType::Stripped);
    log(r, &BIRCH_WOOD, "birch", LogType::Wood);
    log(r, &SPRUCE_LOG, "spruce", LogType::Regular);
    log(r, &STRIPPED_SPRUCE_LOG, "spruce", LogType::Stripped);
    log(r, &SPRUCE_WOOD, "spruce", LogType::Wood);
    r.shapes_of("hollow_log", "#logs", "_hollow")
        .sound_group("wood")
        .model_file("hollow_log")
        .model_texture("inside", "{source.mod}:block/{source.name}_inner")
        .axis()
        .signal_blocker()
        .shares_cell_with("#water")
        .liquid_walls(&[Dir::North, Dir::South, Dir::East, Dir::West])
        .outline([0.0; 3], [16.0; 3])
        .outline([2.0, 0.0, 2.0], [14.0, 16.0, 14.0])
        .tag("hollow_log")
        .tab(&crate::tabs::NATURAL);
    crate::leaf_decay::support(r.block(&BUSH_STEM))
        .sound_group("grass")
        .hardness(0.2)
        .cutout()
        .light_opacity(1)
        .signal_blocker()
        .mined_by("shears", tool_tier::HAND)
        .tab(&crate::tabs::NATURAL);
    r.entity(&SEAT_ENTITY)
        .no_egg()
        .texture("core:player")
        .kinematic()
        .unpushable()
        .size(0.1, 0.1)
        .invulnerable()
        .seat(Seat::at([0.0, -0.6, 0.0]).exit(Exit::nearest(1.0)));
    let forms =
        [("planks_{}", "planks"), ("carved_{}_planks", "carved_planks"), ("{}_tiles", "tiles"), ("large_{}_planks", "large_planks")];
    for (hs, window, board_block, fence_block, wood) in [
        ([&OAK_PLANKS, &CARVED_OAK_PLANKS, &OAK_TILES, &LARGE_OAK_PLANKS], &OAK_WINDOW, &OAK_BOARD, &OAK_FENCE, "oak"),
        ([&BIRCH_PLANKS, &CARVED_BIRCH_PLANKS, &BIRCH_TILES, &LARGE_BIRCH_PLANKS], &BIRCH_WINDOW, &BIRCH_BOARD, &BIRCH_FENCE, "birch"),
        (
            [&SPRUCE_PLANKS, &CARVED_SPRUCE_PLANKS, &SPRUCE_TILES, &LARGE_SPRUCE_PLANKS],
            &SPRUCE_WINDOW,
            &SPRUCE_BOARD,
            &SPRUCE_FENCE,
            "spruce",
        ),
    ] {
        for (i, h) in hs.into_iter().enumerate() {
            let mut tag = String::from(forms[i].1);
            tag.push('/');
            tag.push_str(wood);
            r.block(h)
                .sound_group("wood")
                .texture(&forms[i].0.replace("{}", wood))
                .hardness(2.0)
                .mined_by("axe", tool_tier::HAND)
                .tag("planks")
                .tag(&format!("planks/{wood}"))
                .tag(&forms[i].0)
                .tag(&tag)
                .tag("materials/wood")
                .set(&FLAMMABLE, 5)
                .set(&FUEL, 300)
                .tab(&crate::tabs::BUILDING);
            if i == 0 {
                generate_shapes(r, h, false);
            }
        }
        board(r, board_block, 4.0)
            .texture(&format!("planks_{}", wood))
            .tag("board")
            .tag(&format!("board/{}", wood))
            .on_neighbor(|e| refresh_fence_low(&e.world(), e.pos()))
            .on_place(|w, b| refresh_fence_low(w, b.pos))
            .on_break(|w, b| refresh_fence_low(w, b.pos))
            .tab(&crate::tabs::BUILDING);
        fence(r, fence_block, wood);
        glass(r, window)
            .tag("window")
            .tag(&format!("window/{wood}"))
            .tab(&crate::tabs::BUILDING);
        glass_pane(r, Block::generated(format!("{}_window_pane", wood)))
            .tag("window_pane")
            .tag(&format!("window_pane/{wood}"))
            .texture(&format!("{}_window_pane", wood))
            .tab(&crate::tabs::BUILDING);
    }
    for tag in ["#materials/wood", "#planks", "#wood", "#logs"] {
        r.set(tag, &SOUND_ABSORPTION, 0.90);
    }
    leaves(r, &OAK_LEAVES, "leaves_oak", true, &SAPLING, 0.05);
    leaves(r, &BIRCH_LEAVES, "leaves_birch", true, &BIRCH_SAPLING, 0.05);
    leaves(r, &SPRUCE_LEAVES, "leaves_spruce", true, &SPRUCE_SAPLING, 0.05);
    leaves(r, &BUSH_LEAVES, "raspberry_leaves", false, &BUSH_SAPLING, 0.1);
    berry_leaves(r, &RASPBERRY_LEAVES, "raspberry_leaves", "raspberry_leaves_berried", &crate::items::RASPBERRY, &RASPBERRY_SAPLING, 0.1);
    berry_leaves(r, &SNOWBERRY_LEAVES, "raspberry_leaves", "snowberry_leaves_berried", &crate::items::SNOWBERRY, &SNOWBERRY_SAPLING, 0.1);
    // Vanilla numbers: water steps every 5 ticks and reaches 7 blocks, lava every 30 and 3.
    // Players swim in water; what they wear may add more (`SWIMS_IN` on an item).
    r.edit(&PLAYER).set_text(&SWIMS_IN, "#water");
    r.liquid(&WATER)
        .block(|b| {
            b.tint_kind(&tints::WATER)
                .translucent()
                .set_text(&DRIP, abi::particle::DRIP)
                .set_text(&SPLASH, abi::particle::SPLASH)
                .set_text(&BUBBLE, abi::particle::BUBBLE)
                .tag("water")
        })
        .renewable(2)
        .fog(0x050533, -8.0, 96.0)
        .persistent_overlay("", 0.1)
        .environment(
            Environment::new("water_acoustics")
                .priority(-700)
                .acoustics(900.0, 0.0, 1.0),
        )
        .bucket(Item::generated("water_bucket".into()), &crate::items::BUCKET, &crate::tabs::TOOLS);
    r.liquid(&LAVA)
        .block(|b| {
            b.light_rgb(15, 10, 4)
                .drag(0.4)
                .tag("lava")
                .tag("cools_into_stone")
        })
        .flow_delay(30)
        .drop_off(2)
        .slope_find(2)
        .heat(1300)
        .fog(0x991A00, 0.25, 1.0)
        .persistent_overlay("", 0.1)
        .bucket(Item::generated("lava_bucket".into()), &crate::items::BUCKET, &crate::tabs::TOOLS);
    r.liquid_reaction("#cools_into_stone", "#water")
        .source_turns_into("obsidian")
        .flowing_turns_into("cobbled_limestone")
        .below_turns_into("limestone");

    for (block, texture) in [(&TALL_GRASS, "tallgrass"), (&SHORT_GRASS, "short_grass"), (&BLUEGRASS, "bluegrass")] {
        let b = r
            .block(block)
            .sound_group("grass")
            .texture(texture)
            .plant()
            .random_offset(0.25)
            .random_height_scale(0.85, 1.15)
            .random_yaw(0.0, 90.0)
            .replaceable()
            .needs_below("#plant_soil")
            .tint_kind(&tints::GRASS)
            .tab(&crate::tabs::NATURAL);
        if texture == "bluegrass" {
            b.tag("dye_source/blue");
        }
    }
    r.block(&TALL_TALL_GRASS)
        .sound_group("grass")
        .texture("tall_tallgrass_bottom")
        .tall_plant("tall_tallgrass_bottom", "tall_tallgrass_top")
        .replaceable()
        // .two_part("half", ["lower", "upper"], |_| Dir::Up)
        // .state_where("half=upper", |s| s.texture("tall_tallgrass_top"))
        // .state_where("half=lower", |s| s.needs_below("#plant_6oil"))
        .tint_kind(&tints::GRASS)
        .tab(&crate::tabs::NATURAL);
    plant(r, &DANDELION, "flower_dandelion").tag("dye_source/yellow");
    plant(r, &ROSE, "flower_rose").tag("dye_source/red");
    for color in ["orange", "pink", "purple", "red", "white", "yellow"] {
        let name = format!("tulip_{color}");
        plant(r, Block::generated(name.clone()), name.as_str()).tag(&format!("dye_source/{}", color));
    }
    for (block, name, color) in [(&INULA, "inula", "yellow"), (&VERBASCUM, "verbascum", "yellow"), (&LAVENDER, "lavender", "purple")] {
        r.block(block)
            .sound_group("grass")
            .tall_plant(&format!("{}_bottom", name), &format!("{}_top", name))
            .replaceable()
            .needs_below("#plant_soil")
            .item_texture(name)
            .tag(&format!("dye_source/{}", color))
            .tab(&crate::tabs::NATURAL);
        r.loot(block).pool(
            Pool::new()
                .when(Cond::tool("#tools/shears"))
                .item(INULA.name()),
        );
    }
    r.block(&CLOVER)
        .sound_group("grass")
        .needs_below("#plant_soil")
        .hardness(0.0)
        .model_box_faces(
            [0.0, 0.0, 0.0],
            [16.0, 2.0, 16.0],
            [
                ("clover_bottom", UV_NO_FACE),
                ("clover_bottom", UV_NO_FACE),
                ("clover_bottom", UV_NO_FACE),
                ("clover_bottom", [0.0, 0.0, 16.0, 16.0]),
                ("clover_bottom", UV_NO_FACE),
                ("clover_bottom", UV_NO_FACE),
            ],
        )
        .model_box_faces(
            [0.0, 0.0, 0.0],
            [16.0, 4.0, 16.0],
            [
                ("clover_top", UV_NO_FACE),
                ("clover_top", UV_NO_FACE),
                ("clover_top", UV_NO_FACE),
                ("clover_top", [0.0, 0.0, 16.0, 16.0]),
                ("clover_top", UV_NO_FACE),
                ("clover_top", UV_NO_FACE),
            ],
        )
        .hitbox([0.0; 3], [16.0, 4.0, 16.0])
        .tint_kind(&tints::GRASS)
        .not_solid()
        .tab(&crate::tabs::NATURAL);

    for (sapling, texture, tree_kind, shape) in [
        (&SAPLING, "sapling_oak", "oak", ""),
        (&BIRCH_SAPLING, "sapling_birch", "birch", ""),
        (&SPRUCE_SAPLING, "sapling_spruce", "spruce", "cone"),
    ] {
        r.block(sapling)
            .sound_group("grass")
            .texture(texture)
            .plant()
            .needs_below("#plant_soil")
            .grows(470.0, 9)
            .on_grow(move |e| {
                base_api::tree_kind::grow_tree(e.world(), e.pos().to_array(), sapling, TreeKind::kind("base", tree_kind).shape(shape))
            })
            .tab(&crate::tabs::NATURAL);
    }
    for (sapling, texture, bush_kind, has_berries) in [
        (&BUSH_SAPLING, "sapling_bush", "bush", false),
        (&RASPBERRY_SAPLING, "sapling_raspberry", "raspberry", true),
        (&SNOWBERRY_SAPLING, "sapling_snowberry", "snowberry", true),
    ] {
        r.block(sapling)
            .sound_group("grass")
            .texture(texture)
            .plant()
            .needs_below("#plant_soil")
            .grows(470.0, 9)
            .on_grow(move |e| base_api::tree_kind::grow_bush(e.world(), e.pos().to_array(), sapling, bush_kind, has_berries))
            .tab(&crate::tabs::NATURAL);
    }

    r.block(&SUGAR_CANE)
        .sound_group("grass")
        .texture("reeds")
        .item_texture("reeds")
        .plant()
        .needs_below("#sugar_cane_soil")
        .needs_near("#water")
        .grows(270.0, 0)
        .on_grow(|e| grow_column(e, &SUGAR_CANE))
        .tab(&crate::tabs::NATURAL);
    r.damage_cause(&PRICKED).death_message("death.base.cactus");
    r.block(&CACTUS)
        .grid_placement()
        .sound_group("cloth")
        .texture("cactus_side")
        .ends("cactus_top")
        .model_box([1.0, 0.0, 1.0], [15.0, 16.0, 15.0])
        .hitbox([1.0, 0.0, 1.0], [15.0, 16.0, 15.0])
        .hardness(0.4)
        .needs_below("#cactus_soil")
        .hazard(Hazard::touch(1.0, &PRICKED))
        .grows(270.0, 0)
        .on_grow(|e| grow_column(e, &CACTUS))
        .tag("dye_source/green")
        .tab(&crate::tabs::NATURAL);
    r.block(&WHEAT)
        .sound_group("grass")
        .prop("age", 0..=7)
        .states(|p, s| {
            let age = p.int("age") as usize;
            let height = [3.0, 6.0, 7.0, 10.0, 11.0, 13.0, 14.0, 15.0][age];
            s.texture(&format!("wheat_stage_{age}"))
                .hitbox([2.0, 0.0, 2.0], [14.0, height, 14.0])
        })
        .plant()
        .needs_below("#crop_soil")
        .no_item()
        .grows(205.0, 9);
    // Modern's: unripe gives its seed back, ripe gives the wheat and up to 3 more seeds.
    r.loot(&WHEAT)
        .pool(Pool::new().when(Cond::state("age=7")).item("wheat"))
        .pool(Pool::new().entry(Entry::item("wheat_seeds")))
        .pool(
            Pool::new()
                .when(Cond::state("age=7"))
                .entry(Entry::item("wheat_seeds").count(0, 3)),
        );
    r.block(&FARMLAND)
        .sound_group("gravel")
        .texture("dirt")
        .top("farmland")
        .model_box([0.0, 0.0, 0.0], [16.0, 15.0, 16.0])
        .hardness(0.6)
        .mined_by("shovel", tool_tier::HAND)
        .drops("dirt", 1)
        .tab(&crate::tabs::NATURAL);

    glass(r, &GLASS).tag("glass").tab(&crate::tabs::BUILDING);
    glass_pane(r, &GLASS_PANE)
        .tag("glass_pane")
        .texture("glass_pane")
        .tab(&crate::tabs::BUILDING);
    // Every color of glass and wool is one white picture tinted: a color more is a line here.
    for &(name, glass_color, wool, filter) in COLORS {
        glass(r, Block::generated(format!("{name}_stained_glass")))
            .tag(&format!("stained_glass/{name}"))
            .texture("stained_glass")
            .translucent()
            .tint(glass_color)
            .light_filter(filter[0], filter[1], filter[2])
            .tab(&crate::tabs::COLORED);
        glass_pane(r, Block::generated(format!("{name}_stained_glass_pane")))
            .tag(&format!("stained_glass_pane/{name}"))
            .texture("stained_glass_pane")
            .translucent()
            .tint(glass_color)
            .light_filter(filter[0], filter[1], filter[2])
            .tab(&crate::tabs::COLORED);
        r.block(Block::generated(format!("{name}_wool")))
            .sound_group("cloth")
            .tag("wool")
            .tag(&format!("wool/{name}"))
            .texture("wool_white")
            .tint(wool)
            .hardness(0.8)
            .set(&FLAMMABLE, 30)
            .tab(&crate::tabs::COLORED);
        let lamp = r
            .block(Block::generated(format!("{name}_led")))
            .sound_group("glass")
            .tag("led")
            .tag(&format!("led/{name}"))
            .signal_sink()
            .prop("power", ["off", "on"])
            .states(move |p, s| {
                if p.is("power", "on") { s.texture("lamp_white").tint(glass_color) } else { s.texture("lamp_white_off").tint(glass_color) }
            })
            .texture(&format!("lamp_white"))
            .tint(glass_color)
            .hardness(0.3)
            .tab(&crate::tabs::COLORED);
        drop(lamp);
        seat(r, Block::generated(format!("{}_seat", name)), name, wool);
    }
    r.block(&CRAFTING_TABLE)
        .sound_group("wood")
        .texture("crafting_table_side")
        .bottom("crafting_table_bottom")
        .top("crafting_table_top")
        .north("crafting_table_front")
        .south("crafting_table_front")
        .hardness(2.5)
        .mined_by("axe", tool_tier::HAND)
        .set(&FUEL, 300)
        .opens(&crate::player::CRAFTING)
        .tab(&crate::tabs::FUNCTIONAL);
    r.block(&TORCH)
        .sound_group("wood")
        .ambient_particles(&["core:flame", "core:smoke"])
        .facing(TORCH_FACINGS, Toward::Face)
        .states(|p, s| torch_state(p.facing(), s, "torch"))
        .item_texture("torch")
        .not_solid()
        .light_rgb(15, 13, 10)
        .hardness(0.0)
        .tab(&crate::tabs::FUNCTIONAL);
    // On walls only, up to four in one block.
    r.block(&LADDER)
        .sound_group("wood")
        .on_sides(Facings::HORIZONTAL)
        .climbable()
        .not_solid()
        .hardness(0.4)
        .tab(&crate::tabs::FUNCTIONAL);
    r.block(&GLOWSTONE)
        .sound_group("glass")
        .tag("glowstone")
        .light(15)
        .hardness(0.3)
        .tab(&crate::tabs::NATURAL);
    r.block(&BRICKS)
        .west("bricks_side_1")
        .east("bricks_side_4")
        .bottom("bricks_bottom")
        .top("bricks_top")
        .north("bricks_side_3")
        .south("bricks_side_2")
        .sound_group("stone")
        .hardness(2.0)
        .mined_by("pickaxe", 0)
        .tag("bricks")
        // .tag("bricks/clay")
        .tab(&crate::tabs::BUILDING);
    generate_shapes(r, &BRICKS, true);

    stone_blockset(
        r,
        "limestone",
        Some(&LIMESTONE),
        Some(&COBBLED_LIMESTONE),
        Some(&MOSSY_COBBLED_LIMESTONE),
        Some(&SMOOTH_LIMESTONE),
        Some(&LIMESTONE_BRICKS),
        Some(&CRACKED_LIMESTONE_BRICKS),
        Some(&MOSSY_LIMESTONE_BRICKS),
        Some(&LIMESTONE_TILES),
        Some(&CRACKED_LIMESTONE_TILES),
        Some(&MOSSY_LIMESTONE_TILES),
        Some(&LIMESTONE_PILLAR),
    );
    stone_blockset(
        r,
        "basalt",
        Some(&BASALT),
        Some(&COBBLED_BASALT),
        Some(&MOSSY_COBBLED_BASALT),
        Some(&SMOOTH_BASALT),
        Some(&BASALT_BRICKS),
        Some(&CRACKED_BASALT_BRICKS),
        Some(&MOSSY_BASALT_BRICKS),
        Some(&BASALT_TILES),
        Some(&CRACKED_BASALT_TILES),
        Some(&MOSSY_BASALT_TILES),
        Some(&BASALT_PILLAR),
    );
    stone_blockset(
        r,
        "marble",
        Some(&MARBLE),
        Some(&COBBLED_MARBLE),
        Some(&MOSSY_COBBLED_MARBLE),
        Some(&SMOOTH_MARBLE),
        Some(&MARBLE_BRICKS),
        Some(&CRACKED_MARBLE_BRICKS),
        Some(&MOSSY_MARBLE_BRICKS),
        Some(&MARBLE_TILES),
        Some(&CRACKED_MARBLE_TILES),
        Some(&MOSSY_MARBLE_TILES),
        Some(&MARBLE_PILLAR),
    );
    r.block(&SANDSTONE)
        .sound_group("stone")
        .texture("sandstone_side")
        .top("sandstone_top")
        .bottom("sandstone_bottom")
        .tag("rock")
        .tag("rock/sandstone")
        .tag("sandstone")
        .tag("stone_ore_replaceables")
        .hardness(0.8)
        .mined_by("pickaxe", 0)
        .tab(&crate::tabs::BUILDING);
    generate_shapes(r, &SANDSTONE, false);
    wall(r, "sandstone")
        .texture("sandstone_side")
        .top("sandstone_top")
        .bottom("sandstone_bottom");
    stone_blockset(
        r,
        "sandstone",
        None,
        Some(&COBBLED_SANDSTONE),
        Some(&MOSSY_COBBLED_SANDSTONE),
        Some(&SMOOTH_SANDSTONE),
        Some(&SANDSTONE_BRICKS),
        Some(&CRACKED_SANDSTONE_BRICKS),
        Some(&MOSSY_SANDSTONE_BRICKS),
        Some(&SANDSTONE_TILES),
        Some(&CRACKED_SANDSTONE_TILES),
        Some(&MOSSY_SANDSTONE_TILES),
        Some(&SANDSTONE_PILLAR),
    );
    stone_blockset(
        r,
        "granite",
        Some(&GRANITE),
        Some(&COBBLED_GRANITE),
        Some(&MOSSY_COBBLED_GRANITE),
        Some(&SMOOTH_GRANITE),
        Some(&GRANITE_BRICKS),
        Some(&CRACKED_GRANITE_BRICKS),
        Some(&MOSSY_GRANITE_BRICKS),
        Some(&GRANITE_TILES),
        Some(&CRACKED_GRANITE_TILES),
        Some(&MOSSY_GRANITE_TILES),
        Some(&GRANITE_PILLAR),
    );
    storage_block(r, &IRON_BLOCK, "iron", 5.0, tool_tier::STONE);
    storage_block(r, &GOLD_BLOCK, "gold", 3.0, tool_tier::IRON);
    storage_block(r, &DIAMOND_BLOCK, "diamond", 5.0, tool_tier::IRON);
    storage_block(r, &COPPER_BLOCK, "copper", 3.0, tool_tier::STONE);
    storage_block(r, &COAL_BLOCK, "coal", 5.0, tool_tier::WOOD);
    r.block(&MOSS)
        .grid_placement()
        .on_sides(Facings::ALL)
        .sound_group("grass")
        .shares_cell_with("#water")
        .hardness(0.1)
        .signal_blocker()
        .tag("dye_source/dark_green")
        .tab(&crate::tabs::NATURAL);
    for (block, texture, item) in [
        (&PORCINI_MUSHROOM, "porcini_mushroom", "porcini"),
        (&CHANTERELLE_MUSHROOM, "chanterelle_mushroom", "chanterelle"),
        (&TOADSTOOL_MUSHROOM, "toadstool_mushroom", "toadstool"),
    ] {
        r.block(block)
            .sound_group("grass")
            .shares_cell_with("#water")
            .hardness(0.1)
            .needs_below("")
            .plant()
            .texture(texture)
            .drops(item, 1)
            .tab(&crate::tabs::NATURAL);
    }
    let top_uv = [0.1, 0.1, 15.9, 7.9];
    let bottom_uv = [0.1, 8.1, 15.9, 15.9];
    fn flip_v(uv: [f32; 4]) -> [f32; 4] {
        [uv[0], uv[3], uv[2], uv[1]]
    }
    fn shelf_faces(top: [f32; 4], bottom: [f32; 4]) -> [(&'static str, [f32; 4]); 6] {
        let tex = "dryads_saddle_mushroom";
        let none = (tex, UV_NO_FACE);
        [none, none, (tex, bottom), (tex, top), none, none]
    }
    r.block(&DRYADS_SADDLE_MUSHROOM)
        .grid_placement()
        .sound_group("wood")
        .shares_cell_with("#water")
        .hardness(0.1)
        .texture("dryads_saddle_mushroom")
        .facing(Facings::HORIZONTAL, Toward::Face)
        .states(|_p, s| s.needs(Dir::South, ""))
        .model_box_faces(
            [0.0, 12.0, 8.0],
            [16.0, 12.2, 16.0],
            shelf_faces(top_uv, flip_v(top_uv)), // upper: top half both sides
        )
        .tilted([8.0, 12.0, 16.0], Dir::East, -18.0)
        .model_box_faces(
            [0.0, 7.0, 8.0],
            [16.0, 7.2, 16.0],
            shelf_faces(bottom_uv, flip_v(bottom_uv)), // lower: bottom half both sides
        )
        .tilted([8.0, 7.0, 16.0], Dir::East, -24.0)
        .not_solid()
        .hitbox([0.0, 6.0, 8.0], [16.0, 13.0, 16.0])
        .drops("dryads_saddle", 1)
        .tab(&crate::tabs::NATURAL);
    r.block(&FERN)
        .grid_placement()
        .sound_group("grass")
        .shares_cell_with("#water")
        .hardness(0.1)
        .needs_below("#plant_soil")
        .tint_kind(&tints::GRASS)
        .tab(&crate::tabs::NATURAL)
        .not_solid()
        .tag("dye_source/green")
        .hitbox([2.0, 0.0, 2.0], [14.0, 16.0, 14.0]);
    let shears = Cond::tool("#tools/shears");
    for (grass, chance) in
        [(&TALL_GRASS, 0.125), (&SHORT_GRASS, 0.125), (&BLUEGRASS, 0.125), (&CLOVER, 0.125), (&FERN, 0.125), (&TALL_TALL_GRASS, 0.25)]
    {
        r.loot(grass)
            .pool(Pool::new().when(shears.clone()).item(grass.name()))
            .pool(
                Pool::new()
                    .when(!shears.clone())
                    .when(Cond::chance(chance))
                    .item(crate::items::WHEAT_SEEDS.name()),
            );
    }

    // What may grow or stand where, from the common `dirt` and `sand` tags like modern vanilla:
    // a mod's sand tagged `sand` gets cactus and sugar cane, in the world and from players.
    r.tag("plant_soil", &["#dirt"]);
    r.tag("torches", &["torch"]);
    r.tag("furnaces", &["furnace"]);
    r.tag("crafting_tables", &["crafting_table"]);
    r.tag("cobblestone", &["cobbled_limestone"]);
    r.tag("plant_soil", &["farmland"]);
    r.tag("sugar_cane_soil", &["#dirt"]);
    r.tag("sugar_cane_soil", &["#sand"]);
    r.tag("sugar_cane_soil", &["sugar_cane"]);
    r.tag("cactus_soil", &["#sand"]);
    r.tag("cactus_soil", &["cactus"]);
    r.tag("crop_soil", &["farmland"]);
    r.tag("grass_spreads_to", &["dirt"]);
    r.tag("animal_spawn", &["grass"]);

    // A hoe's own use, as vanilla's, any mod's hoe: the soil stays a block nothing happens to
    // when clicked, so a block placed on it shows at once.
    r.edit_pattern::<kind::Item>("#tools/hoe").on_use(till_soil);
}

fn till_soil(u: &mut ItemUse) -> bool {
    let w = u.world();
    let Some((pos, _)) = u.target_block() else { return false };
    if w.block(pos.above()) != 0 || !TILLABLE.on_block(w.block(pos)) || !w.set_block(pos, FARMLAND.id()) {
        return false;
    }
    if !w.creative(u.entity()) {
        u.set_stack(u.stack().add_wear(1));
    }
    true
}

pub use weft_sdk::shapes::{TORCH_FACINGS, stick_faces, torch_state};

/// Sugar cane and cacti grow a block on top, up to three high.
fn grow_column(e: &mut BlockEvent, me: &'static Block) {
    let w = e.world();
    let p = e.pos();
    let above = [p.x, p.y + 1, p.z];
    if w.block(above) != 0 {
        return;
    }
    let mut height = 1;
    while height < 3 && me.is(w.block([p.x, p.y - height, p.z])) {
        height += 1;
    }
    if height < 3 {
        w.set_block(above, me.id());
    }
}
