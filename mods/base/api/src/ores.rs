use weft_sdk::*;

/// One ore family. Tags use the same material name in every mod.
/// Qualify the drop and overlay when extending someone else's ore.
pub struct Ore<'a> {
    pub material: &'a str,
    pub drop: &'a str,
    pub count: u32,
    pub tier: u32,
    pub overlay: &'a str,
}

impl Ore<'_> {
    /// Register the limestone (fallback) block and the other base hosts.
    pub fn register(&self, r: &mut Registry, block: &'static Block) {
        self.variant(r, block, "limestone", "base:limestone");
        for rock in ["granite", "marble", "basalt", "sandstone"] {
            let block = Block::generated(format!("{}_{}_ore", rock, self.material));
            self.variant(r, block, rock, &format!("base:{rock}"));
        }
    }

    /// Pair this block with any host tagged `rock/<rock>`.
    pub fn variant(&self, r: &mut Registry, block: &'static Block, rock: &str, texture: &str) {
        let b = r
            .block(block)
            .sound_group("stone")
            .hardness(3.0)
            .mined_by("pickaxe", self.tier)
            .drops(self.drop, self.count)
            .tag("ores")
            .tag(&format!("ores/{}", self.material))
            .tag(&format!("ores/{}/{rock}", self.material))
            .tab(&crate::tabs::NATURAL);
        if texture == "base:sandstone" {
            b.texture("base:sandstone_side")
                .layer(self.overlay)
                .top("base:sandstone_top")
                .layer(self.overlay)
                .bottom("base:sandstone_bottom")
                .layer(self.overlay);
        } else {
            b.texture(texture).layer(self.overlay);
        }
    }
}

/// A vein that picks the matching variant after all mods have registered.
pub fn vein<'a>(r: &'a mut Registry, block: &Block, material: &str) -> FeatureBuilder<'a> {
    r.ore(block)
        .replaces("#stone_ore_replaceables")
        .replaces_by_tag("rock", &format!("ores/{material}"))
}
