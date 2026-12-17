use base_api::components::FoodItem as _;
use weft_sdk::*;

use crate::blocks::COLORS;
pub use base_api::items::*;

pub use base_api::{
    attributes::{ARMOR, ARMOR_TOUGHNESS},
    components::{FLAMMABLE, FOOD, FUEL, Food},
    tags::ARMOR_PIECE,
};
/// Tags of armor pieces, head to feet; `<tag>/<material>` picks the recipe (see recipes.rs).
pub const ARMOR_SLOTS: [&str; 4] = ["armor_head", "armor_chest", "armor_legs", "armor_feet"];

struct Material {
    name: &'static str,
    level: u32,
    speed: f32,
    durability: u32,
    damage: f32,
    is_metal: bool,
}

const MATERIALS: [Material; 6] = [
    Material { name: "wood", level: tool_tier::WOOD, speed: 2.0, durability: 59, damage: 0.0, is_metal: false },
    Material { name: "stone", level: tool_tier::STONE, speed: 4.0, durability: 131, damage: 1.0, is_metal: false },
    Material { name: "copper", level: tool_tier::STONE, speed: 5.0, durability: 190, damage: 1.0, is_metal: true },
    Material { name: "iron", level: tool_tier::IRON, speed: 6.0, durability: 250, damage: 2.0, is_metal: true },
    Material { name: "gold", level: tool_tier::WOOD, speed: 12.0, durability: 32, damage: 0.0, is_metal: true },
    Material { name: "diamond", level: tool_tier::DIAMOND, speed: 8.0, durability: 1561, damage: 3.0, is_metal: true }, // dont ask
];

pub fn register(r: &mut Registry) {
    r.item(&SHIELD)
        .tag("offhand_preferred")
        .max_stack(1)
        .durability(336)
        .use_until_released()
        .set(&comps::BLOCKS_ATTACKS, Blocking { delay_ticks: 0, arc: 180.0, wear_threshold: 3.0, wear_base: 1, wear_factor: 1.0 })
        .set(
            &comps::CATCH_PROJECTILES,
            ProjectileCatch { bone: "guard".into(), min: [-4.0, -6.0, -4.0], max: [4.0, 6.0, -4.0], direction: [0.0, 0.0, 1.0] },
        )
        .tab(&crate::tabs::COMBAT);
    r.shaped(&crate::recipes::CRAFTING, "shield", 1, &["pip", "ppp", " p "], &[('p', "#planks"), ('i', "#ingots/iron")]);
    r.item(&STICK)
        .tag("stick")
        .handheld()
        .set(&FUEL, 100)
        .tab(&crate::tabs::INGREDIENTS);
    r.item(&COAL)
        .tag("gems/coal")
        .set(&FUEL, 1600)
        .tag("dye_source/black")
        .tab(&crate::tabs::INGREDIENTS);
    r.item(&IRON_INGOT)
        .tag("ingots/iron")
        .tag("materials/iron")
        .tab(&crate::tabs::INGREDIENTS);
    r.item(&COPPER_INGOT)
        .tag("ingots/copper")
        .tag("materials/copper")
        .tab(&crate::tabs::INGREDIENTS);
    r.item(&GOLD_INGOT)
        .tag("ingots/gold")
        .tag("materials/gold")
        .tab(&crate::tabs::INGREDIENTS);
    // Metal ores drop raw pieces (like modern versions) that smelt into ingots.
    r.item(Item::generated("raw_iron".into()))
        .tag("raw_ores/iron")
        .tag("dye_source/ochre")
        .tab(&crate::tabs::INGREDIENTS);
    r.item(&RAW_COPPER)
        .tag("raw_ores/copper")
        .tag("dye_source/orange")
        .tab(&crate::tabs::INGREDIENTS);
    r.item(Item::generated("raw_gold".into()))
        .tag("raw_ores/gold")
        .tag("dye_source/yellow")
        .tab(&crate::tabs::INGREDIENTS);
    r.item(&DIAMOND)
        .tag("gems/diamond")
        .tag("materials/diamond")
        .tag("dye_source/light_blue")
        .tab(&crate::tabs::INGREDIENTS);
    r.item(&WHEAT_SEEDS)
        .tag("livestock_feed/seeds")
        .places(&crate::blocks::WHEAT)
        .tab(&crate::tabs::NATURAL);
    r.item(&WHEAT)
        .tag("livestock_feed/grain")
        .tag("crops/wheat")
        .tab(&crate::tabs::INGREDIENTS);
    // What gravel and clay drop.
    r.item(&FLINT).tab(&crate::tabs::INGREDIENTS);
    r.item(&CLAY_BALL).tab(&crate::tabs::INGREDIENTS);
    // Filled buckets come with their liquids (blocks.rs); the engine fills and pours them.
    r.item(&BUCKET).max_stack(16).tab(&crate::tabs::TOOLS);
    r.set("lava_bucket", &FUEL, 20000);
    r.tag("buckets/lava", &["lava_bucket"]);
    r.tag("bread", &["bread"]);

    for (name, hunger, saturation, tag) in [
        ("apple", 4, 2.4, ""),
        ("bread", 5, 6.0, ""),
        ("porkchop", 3, 1.8, "raw_meat/pork"),
        ("cooked_porkchop", 8, 12.8, "cooked_meat/pork"),
        ("beef", 3, 1.8, "raw_meat/beef"),
        ("cooked_beef", 8, 12.8, "cooked_meat/beef"),
        ("rotten_flesh", 4, 0.8, ""),
        ("chicken", 2, 1.2, "raw_meat/chicken"),
        ("cooked_chicken", 6, 7.2, "cooked_meat/chicken"),
        ("mutton", 2, 1.2, "raw_meat/mutton"),
        ("cooked_mutton", 6, 9.6, "cooked_meat/mutton"),
        ("spider_eye", 2, 3.2, ""),
        ("porcini", 1, 1.2, "mushrooms"),
        ("chanterelle", 1, 1.2, "mushrooms"),
        ("cooked_dryads_saddle", 4, 2.4, "mushrooms"),
    ] {
        let i = r
            .item(Item::generated(name.into()))
            .food(Food { hunger, saturation })
            .tab(&crate::tabs::FOOD);
        let i = if tag.starts_with("cooked_meat/") { i.tag("cooked_meat") } else { i };
        if !tag.is_empty() {
            i.tag(tag);
        }
    }
    r.tag("dye_source/brown", &["porcini"]);
    r.tag("dye_source/orange", &["chanterelle"]);
    r.item(&TOADSTOOL)
        .set(&FOOD, Food { hunger: 1, saturation: 1.2 })
        .use_ticks(16)
        .on_use(base_api::components::eat)
        .gives_effect(&crate::effects::NAUSEA, 1, 20.0)
        .gives_effect(&crate::effects::POISON, 1, 30.0)
        .tag("mushrooms")
        .tag("dye_source/red")
        .tab(&crate::tabs::FOOD);
    r.item(&SNOWBERRY)
        .set(&FOOD, Food { hunger: 0, saturation: 1.2 })
        .use_ticks(16)
        .on_use(base_api::components::eat)
        .gives_effect(&crate::effects::NAUSEA, 1, 20.0)
        .gives_effect(&crate::effects::POISON, 1, 30.0)
        .tag("dye_source/light_gray")
        .tab(&crate::tabs::FOOD);
    r.item(&RASPBERRY)
        .set(&FOOD, Food { hunger: 1, saturation: 1.2 })
        .use_ticks(16)
        .on_use(base_api::components::eat)
        .tag("dye_source/red")
        .tab(&crate::tabs::FOOD);
    r.item(&DRYADS_SADDLE)
        .tag("mushrooms")
        .tab(&crate::tabs::INGREDIENTS);
    r.item(Item::generated("leather".into()))
        .tag("materials/leather")
        .tab(&crate::tabs::INGREDIENTS);
    r.item(&BONE)
        .tag("bone")
        .tag("dye_source/white")
        .tab(&crate::tabs::INGREDIENTS);
    r.item(&GUNPOWDER)
        .tag("dye_source/gray")
        .tab(&crate::tabs::INGREDIENTS);
    for name in ["string", "sugar", "feather", "arrow", "egg", "paper"] {
        r.item(Item::generated(name.into()))
            .tag(name)
            .tab(&crate::tabs::INGREDIENTS);
    }
    for &(name, tint, _, _) in COLORS {
        r.item(Item::generated(format!("{}_dye", name)))
            .texture("dye")
            .tint(tint)
            .tab(&crate::tabs::INGREDIENTS);
    }

    for m in &MATERIALS {
        // `.tool(kind)` tags it `tools/<kind>`; `<kind>s/<material>` picks its recipe.
        let tool = |r: &mut Registry, kind: &str, damage: f32, speed: f32| {
            if kind == "shears" && !m.is_metal {
                return;
            }
            let b = r
                .item(Item::generated(format!("{}_{kind}", m.name)))
                .tool(kind, m.level)
                .mining_speed(m.speed)
                .durability(m.durability)
                .attack_damage(damage)
                .attack_speed(speed)
                .tag(&format!("{kind}s/{}", m.name))
                // Vanilla: weapons wear by one per hit, tools (made for blocks) by two.
                .set(&WEAR_PER_HIT, if kind == "sword" { 1 } else { 2 })
                .tab(if kind == "sword" { &crate::tabs::COMBAT } else { &crate::tabs::TOOLS });
            if kind == "sword" {
                b.sweeps().no_creative_break();
            } else if kind == "axe" {
                b.set(&comps::DISABLE_BLOCKING, 5.0);
            } else {
                b.tag(&format!("tools/{}", m.name));
            }
        };
        tool(r, "pickaxe", 2.0 + m.damage, 1.2);
        tool(r, "shovel", 2.5 + m.damage, 1.0);
        tool(r, "sword", 4.0 + m.damage, 1.6);
        // Modern's: slow and strong axes, hoes barely hit but swing fast with the material.
        let (axe_damage, axe_speed, hoe_speed) = match m.name {
            "wood" => (7.0, 0.8, 1.0),
            "stone" => (9.0, 0.8, 2.0),
            "iron" => (9.0, 0.9, 3.0),
            "diamond" => (9.0, 1.0, 4.0),
            _ => (7.0, 1.0, 1.0),
        };
        tool(r, "axe", axe_damage, axe_speed);
        tool(r, "hoe", 1.0, hoe_speed);
        tool(r, "shears", 1.0, 1.0);
        if m.name == "wood" {
            continue;
        }
        r.item(Item::generated(format!("{}_mortar", m.name)))
            .durability(m.durability)
            .tag("mortar")
            .tag(&format!("mortar/{}", m.name))
            .tab(&crate::tabs::TOOLS);
    }

    // Points per piece, head to feet, as in modern.
    for (mat, points, toughness, durability) in [
        ("leather", [1u32, 3, 2, 1], 0.0f32, 5u32),
        ("iron", [2, 6, 5, 2], 0.0, 15),
        ("gold", [2, 5, 3, 1], 0.0, 7),
        ("diamond", [3, 8, 6, 3], 2.0, 33),
    ] {
        for (slot, piece, dur) in [(0, "helmet", 11), (1, "chestplate", 16), (2, "leggings", 15), (3, "boots", 13)] {
            let points = points[slot];
            let tag = ARMOR_SLOTS[slot];
            // Leggings are the inner layer, drawn closer to the body.
            let (inflate, layer) = if mat == "leather" {
                match slot {
                    0 => (0.65, 1),
                    2 => (0.35, 2),
                    _ => (0.5, 1),
                }
            } else if slot == 2 {
                (0.5, 2)
            } else {
                (0.75, 1)
            };
            let item = r.item(Item::generated(format!("{mat}_{piece}")));
            let item = if mat == "gold" { item.light_rgb(5, 5, 0) } else { item };
            let mut b = item
                .durability(durability * dur)
                .modifier(Modifier::add(&ARMOR, points as f64).worn());
            if toughness > 0.0 {
                b = b.modifier(Modifier::add(&ARMOR_TOUGHNESS, toughness as f64).worn());
            }
            b.tag(ARMOR_PIECE.name())
                .tag(tag)
                .tag(&format!("{tag}/{mat}"))
                .wearable(crate::player::EQUIPMENT[slot as usize], inflate, &format!("armor/{mat}_{layer}"))
                .tab(&crate::tabs::COMBAT);
        }
    }
}
