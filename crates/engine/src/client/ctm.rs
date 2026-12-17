//! Connected and varied block textures. A texture that is a folder of tiles instead of one
//! picture, `block/glass/` with `glass.ctm` in it (in a mod or a resource pack), has rules for
//! every cube face showing it, on any block and any face (a log side is just its side texture).
//! Where nothing connects it (items, particles, distant terrain, faces a rule isn't for) it is the
//! tile a block alone gets (`assets::ctm_alone`). A pack's plain `glass.png` over a mod's folder
//! has no rules; a folder and a picture of one mod or pack stop the game. Methods and keys follow
//! OptiFine/MCPatcher CTM so existing packs port with little more than moving files:
//!
//! ```text
//! method = compact       # ctm (47 tiles), compact (5), horizontal, vertical, h+v, v+h (4/4/7/7),
//!                        # top (2: plain, then under the same block), random, repeat, fixed (1)
//! tiles = 0-4            # in this folder (or `mod:block/x` anywhere); ranges expand
//! connect = tile         # tile (default: neighbors showing this texture on that face, whatever
//!                        # block they are), block (same block), state (same block state)
//! faces = sides          # all, top, bottom, sides, north, south, east, west
//! inner_seams = true     # covered neighbors do not connect
//! hides_neighbors = false  # the block no longer hides the faces next to it
//! weights = 8 1 1        # random
//! symmetry = opposite    # random: none, opposite (pairs opposite faces), all
//! width = 2              # repeat
//! height = 2
//! blocks = base:limestone #ores/* !base:oak_log[axis=y]
//! heights = 0-40 100-    # world y ranges
//! biomes = !base:desert #cold
//!
//! [another rule]         # starts a further rule; the first one whose filters pass wins
//! ```
//!
//! Resolving is a texture id swap at mesh time, so records and shaders are unchanged. Compact sets
//! are expanded to all 47 tiles when the block textures are listed.
//!
//! Every method works on every block: what a method looks at are the neighbors in the plane of a
//! face, whatever is drawn there (a plant counts as face 0, a side). Only compact doesn't go with
//! custom models, its tiles being cut for a cube's face. Such a rule stops the game.
//!
//! A tile with a model file of its name (`models/block/...`) is that model: the method picks it
//! for the whole block, and its faces then resolve as any others. `hides_neighbors = false` says
//! a block this applies to has holes, so what is next to it is drawn.

use std::sync::{Arc, RwLock};
use weft_abi::entry_kind as ek;

use rustc_hash::{FxHashMap, FxHashSet};

use super::looks::{Drawn, Looks, Names};
use super::mesher::{NORMALS, Neighborhood, pidx};
use crate::assets::Assets;
use crate::content::{Content, ModelBox};

#[derive(Clone, Copy, PartialEq, Debug)]
enum Method {
    Ctm,
    Horizontal,
    Vertical,
    HorizontalVertical,
    VerticalHorizontal,
    Top,
    Random,
    Repeat,
    Fixed,
}

#[derive(Clone, Debug)]
enum Connect {
    Block,
    Tile,
    State,
    Matcher(Vec<u64>),
}

#[derive(Clone, Debug)]
struct Rule {
    method: Method,
    connect: Connect,
    overlay: bool,
    /// Bit per face direction.
    faces: u8,
    inner_seams: bool,
    ignore_corners: bool,
    tint: Option<u8>,
    /// The block states it is for, a bit each (`refs::compile`); empty: any.
    blocks: Vec<u64>,
    heights: Vec<(i32, i32)>,
    biomes: Option<Vec<u64>>,
    tiles: Vec<u32>,
    /// Per tile the model it is in `Ctm::models`, or `NO_MODEL`. Empty: only textures.
    models: Vec<u32>,
    /// `hides_neighbors = false`.
    open: bool,
    /// Random: tile index for the top byte of the position hash.
    pick: Vec<u8>,
    /// Random: face groups sharing a hash (1 none, 2 opposite, 6 all).
    symmetry: u8,
    size: (i32, i32),
}

#[derive(Default)]
pub struct Ctm {
    /// Per texture id: range in `rules`.
    by_texture: Vec<(u32, u32)>,
    rules: Vec<Rule>,
    /// Per texture id: the one it connects as, a tinted copy (`content::tinted_copy`) as its
    /// picture, so tinted glass joins any glass by tile.
    connects_as: Vec<u32>,
    /// What tiles draw that are models.
    models: Vec<Vec<ModelBox>>,
    /// Per state, if its faces aren't simply its `textures`: what they show. Neighbors connect
    /// by what shows.
    shown: Vec<Option<Box<[Vec<u32>; 6]>>>,
    /// Per state: the face and texture whose rules may pick it a model, or `NO_MODEL` as the
    /// texture. Empty if no rule has models.
    model_from: Vec<(u8, u32)>,
    /// Per state: drawn with holes, so it hides nothing. Empty if no rule says so.
    open: Vec<bool>,
}

const NO_MODEL: u32 = u32::MAX;

/// Textures needed on top of the content's block textures.
#[derive(Default)]
pub struct Extra {
    /// Tile textures, ids continue after the content's block textures.
    pub names: Vec<String>,
    /// Compact sets expanded to 47 tiles: per tile, the source texture id of each quadrant
    /// (top-left, top-right, bottom-left, bottom-right). Ids continue after `names`.
    pub composites: Vec<[u32; 4]>,
    /// Tiles of tinted copies: the tile's texture id and the color. Ids continue after
    /// `composites`.
    pub tinted: Vec<(u32, u32)>,
}

static CURRENT: RwLock<Option<Arc<Ctm>>> = RwLock::new(None);

pub fn current() -> Arc<Ctm> {
    CURRENT.read().unwrap().clone().unwrap_or_default()
}

pub fn set(ctm: Ctm) {
    *CURRENT.write().unwrap() = Some(Arc::new(ctm));
}

/// MCPatcher's neighbor bits (L 1, DL 2, D 4, DR 8, R 16, UR 32, U 64, UL 128) to the 47-tile
/// template index.
const CTM47: [u8; 256] = [
    0, 3, 0, 3, 12, 5, 12, 15, 0, 3, 0, 3, 12, 5, 12, 15, 1, 2, 1, 2, 4, 7, 4, 29, 1, 2, 1, 2, 13, 31, 13, 14, //
    0, 3, 0, 3, 12, 5, 12, 15, 0, 3, 0, 3, 12, 5, 12, 15, 1, 2, 1, 2, 4, 7, 4, 29, 1, 2, 1, 2, 13, 31, 13, 14, //
    36, 17, 36, 17, 24, 19, 24, 43, 36, 17, 36, 17, 24, 19, 24, 43, 16, 18, 16, 18, 6, 46, 6, 21, 16, 18, 16, 18, 28, 9, 28, 22, //
    36, 17, 36, 17, 24, 19, 24, 43, 36, 17, 36, 17, 24, 19, 24, 43, 37, 40, 37, 40, 30, 8, 30, 34, 37, 40, 37, 40, 25, 23, 25, 45, //
    0, 3, 0, 3, 12, 5, 12, 15, 0, 3, 0, 3, 12, 5, 12, 15, 1, 2, 1, 2, 4, 7, 4, 29, 1, 2, 1, 2, 13, 31, 13, 14, //
    0, 3, 0, 3, 12, 5, 12, 15, 0, 3, 0, 3, 12, 5, 12, 15, 1, 2, 1, 2, 4, 7, 4, 29, 1, 2, 1, 2, 13, 31, 13, 14, //
    36, 39, 36, 39, 24, 41, 24, 27, 36, 39, 36, 39, 24, 41, 24, 27, 16, 42, 16, 42, 6, 20, 6, 10, 16, 42, 16, 42, 28, 35, 28, 44, //
    36, 39, 36, 39, 24, 41, 24, 27, 36, 39, 36, 39, 24, 41, 24, 27, 37, 38, 37, 38, 30, 11, 30, 32, 37, 38, 37, 38, 25, 33, 25, 26,
];

/// Compact tile per quadrant (TL, TR, BL, BR) of each 47 template tile: 0 isolated, 1 connected
/// all round, 2 connected up/down, 3 connected left/right, 4 inner corner. Tile 41 differs from
/// Angelica's generator, which repeats tile 27 there and loses the inner corner.
const COMPACT: [[u8; 4]; 47] = [
    [0, 0, 0, 0],
    [0, 3, 0, 3],
    [3, 3, 3, 3],
    [3, 0, 3, 0],
    [0, 3, 2, 4],
    [3, 0, 4, 2],
    [2, 4, 2, 4],
    [3, 3, 4, 4],
    [4, 1, 4, 4],
    [4, 4, 4, 1],
    [1, 4, 1, 4],
    [1, 1, 4, 4],
    [0, 0, 2, 2],
    [0, 3, 2, 1],
    [3, 3, 1, 1],
    [3, 0, 1, 2],
    [2, 4, 0, 3],
    [4, 2, 3, 0],
    [4, 4, 3, 3],
    [4, 2, 4, 2],
    [1, 4, 4, 4],
    [4, 4, 1, 4],
    [4, 4, 1, 1],
    [4, 1, 4, 1],
    [2, 2, 2, 2],
    [2, 1, 2, 1],
    [1, 1, 1, 1],
    [1, 2, 1, 2],
    [2, 4, 2, 1],
    [3, 3, 1, 4],
    [2, 1, 2, 4],
    [3, 3, 4, 1],
    [1, 1, 1, 4],
    [1, 1, 4, 1],
    [4, 1, 1, 4],
    [1, 4, 4, 1],
    [2, 2, 0, 0],
    [2, 1, 0, 3],
    [1, 1, 3, 3],
    [1, 2, 3, 0],
    [4, 1, 3, 3],
    [1, 2, 4, 2],
    [1, 4, 3, 3],
    [4, 2, 1, 2],
    [1, 4, 1, 1],
    [4, 1, 1, 1],
    [4, 4, 4, 4],
];

fn faces(v: &str) -> u8 {
    v.split_whitespace().fold(0, |m, f| {
        m | match f {
            "all" => 0b111111,
            "bottom" => 1 << 2,
            "top" => 1 << 3,
            "sides" => 0b110011,
            "west" => 1 << 0,
            "east" => 1 << 1,
            "north" => 1 << 4,
            "south" => 1 << 5,
            _ => 0,
        }
    })
}

fn ranges(v: &str) -> Vec<(i32, i32)> {
    v.split_whitespace()
        .filter_map(|r| match r.split_once('-') {
            Some((a, b)) => Some((a.parse().unwrap_or(i32::MIN), b.parse().unwrap_or(i32::MAX))),
            None => r.parse().ok().map(|y| (y, y)),
        })
        .collect()
}

/// Whether something drawn other than as a cube shows `tex`, on a face in `faces`.
fn off_cube(d: &Drawn, tex: u32, faces: u8) -> bool {
    d.cube().is_none() && (0..6).any(|f| faces & (1 << f) != 0 && d.on_face(f).contains(&tex))
}

/// The tile `name` as a model, if it has a file. A face the file names no texture for shows the
/// picture of the same name if there is one, else `plain`.
fn tile_model(assets: &Assets, name: &str, plain: u32, names: &mut Names) -> Option<Vec<ModelBox>> {
    assets.path(name, "models", "json")?;
    let read = |n: &str| {
        assets
            .read(n, "models", "json")
            .map(|b| String::from_utf8_lossy(&b).into_owned())
    };
    let m = crate::block_model::load(name, &read).unwrap_or_else(|e| {
        log::error!("tile {e}");
        None
    })?;
    let own = if assets.path(name, "textures", "png").is_some() { names.id(name) } else { plain };
    let boxes = super::looks::file_boxes(&m, &|_| own, &mut |t| names.id(t));
    (!boxes.is_empty()).then_some(boxes)
}

/// Reads the `.ctm` files of all block textures, those `looks` brought included (all in `names`)
/// and those of tiles that are models. Other textures get ids after those.
pub fn load(assets: &Assets, c: &Content, looks: &Looks, mut names: Names) -> (Ctm, Extra) {
    let base = c.textures.len();
    let mut extra = Extra::default();
    let mut ctm = Ctm::default();
    let mut todo: Vec<u32> = (0..names.list.len() as u32).collect();
    let mut queued: FxHashSet<u32> = todo.iter().copied().collect();
    // A tinted copy has its picture's rules, tiles tinted: that picture's are read too.
    let copies: Vec<(u32, u32, u32)> = (0..base as u32)
        .filter_map(|t| {
            let (of, rgb) = crate::content::tinted_copy(&names.list[t as usize])?;
            let of = of.to_string();
            Some((t, names.id(&of), rgb))
        })
        .collect();
    for &(_, of, _) in &copies {
        if queued.insert(of) {
            todo.push(of);
        }
    }
    let mut tile_models: FxHashMap<(String, u32), u32> = FxHashMap::default();
    // Compact sets waiting for their composite ids, which come after every tile name.
    let mut compact: Vec<(usize, u32, Vec<u32>)> = Vec::new();
    let mut next = 0;
    while let Some(&tex) = todo.get(next) {
        next += 1;
        let name = names.list[tex as usize].clone();
        let Some(src) = assets
            .ctm_rules(&name)
            .and_then(|p| std::fs::read(p).ok())
            .map(|b| String::from_utf8_lossy(&b).into_owned())
        else {
            continue;
        };
        let start = ctm.rules.len() as u32;
        for section in crate::kv::sections(&src) {
            let kv: FxHashMap<&str, &str> = section.iter().map(|p| (p.1, p.2)).collect();
            if kv.is_empty() {
                continue;
            }
            let overlay = kv.get("type") == Some(&"overlay");
            let method = match kv.get("method").copied().unwrap_or("ctm") {
                "ctm" | "glass" | "default" => Method::Ctm,
                "compact" | "ctm_compact" => Method::Ctm,
                "horizontal" | "bookshelf" => Method::Horizontal,
                "vertical" => Method::Vertical,
                "h+v" | "horizontal+vertical" => Method::HorizontalVertical,
                "v+h" | "vertical+horizontal" => Method::VerticalHorizontal,
                "top" | "sandstone" => Method::Top,
                "random" => Method::Random,
                "repeat" | "pattern" => Method::Repeat,
                "fixed" | "static" => Method::Fixed,
                m => {
                    log::warn!("{name}.ctm: unknown method {m}");
                    continue;
                }
            };
            let is_compact = matches!(kv.get("method").copied(), Some("compact" | "ctm_compact"));
            let (mut tiles, mut models) = (Vec::new(), Vec::new());
            for n in crate::assets::ctm_tiles(kv.get("tiles").copied().unwrap_or(""), &name) {
                if overlay {
                    tiles.push(names.id(&n));
                    continue;
                }
                let known = tile_models.get(&(n.clone(), tex)).copied();
                let model = known.or_else(|| {
                    let boxes = tile_model(assets, &n, tex, &mut names)?;
                    for t in boxes.iter().flat_map(|b| b.textures) {
                        if queued.insert(t) {
                            todo.push(t);
                        }
                    }
                    ctm.models.push(boxes);
                    let m = ctm.models.len() as u32 - 1;
                    tile_models.insert((n.clone(), tex), m);
                    Some(m)
                });
                // A model's tile shown on a single face is the plain texture: the face is the
                // model's now.
                tiles.push(if model.is_some() { tex } else { names.id(&n) });
                models.push(model.unwrap_or(NO_MODEL));
            }
            let needed = match method {
                Method::Ctm if is_compact => 5,
                Method::Ctm => 47,
                Method::Horizontal | Method::Vertical => 4,
                Method::HorizontalVertical | Method::VerticalHorizontal => 7,
                Method::Top => 2,
                Method::Repeat => {
                    let w = kv
                        .get("width")
                        .and_then(|v| v.parse::<usize>().ok())
                        .unwrap_or(1)
                        .max(1);
                    let h = kv
                        .get("height")
                        .and_then(|v| v.parse::<usize>().ok())
                        .unwrap_or(1)
                        .max(1);
                    w * h
                }
                _ => 1,
            };
            if tiles.len() < needed {
                log::warn!("{name}.ctm: {:?} needs {needed} tiles, has {}", method, tiles.len());
                continue;
            }
            let has_models = models.iter().any(|m| *m != NO_MODEL);
            if !has_models {
                models.clear();
            }
            if is_compact && has_models {
                let why = format!(
                    "{name}.ctm: compact ctm doesn't support custom models, and its tiles have model files: use ctm with all 47 tiles"
                );
                log::error!("{why}");
                panic!("{why}");
            }
            let rule_index = ctm.rules.len();
            if is_compact {
                compact.push((rule_index, tex, tiles[..5].to_vec()));
                tiles.clear();
            }
            let pick = if method == Method::Random {
                let given: Vec<u32> = kv.get("weights").map_or(Vec::new(), |w| {
                    w.split_whitespace()
                        .filter_map(|x| x.parse().ok())
                        .collect()
                });
                let avg = if given.is_empty() { 1 } else { (given.iter().sum::<u32>() / given.len() as u32).max(1) };
                let weights: Vec<u32> = (0..tiles.len())
                    .map(|i| given.get(i).copied().unwrap_or(avg))
                    .collect();
                let total: u32 = weights.iter().sum::<u32>().max(1);
                let mut lut = Vec::with_capacity(256);
                let (mut acc, mut i) = (0u32, 0usize);
                for slot in 0..256u32 {
                    while i + 1 < weights.len() && (slot * total) / 256 >= acc + weights[i] {
                        acc += weights[i];
                        i += 1;
                    }
                    lut.push(i as u8);
                }
                lut
            } else {
                Vec::new()
            };
            // A matcher like anywhere else: names, `name[prop=value]`, `#tag`, `#pattern/*`, `!`.
            let matcher = |key: &str, v: &str| {
                crate::refs::compile(v, c.game.catalog.ids(ek::BLOCK), &c.blocks, &c.components).unwrap_or_else(|e| {
                    log::error!("{name}.ctm: {key}: {e}");
                    // No block, rather than every block.
                    vec![0]
                })
            };
            let blocks = kv
                .get("blocks")
                .map_or(Vec::new(), |v| matcher("blocks", v));
            let biomes = kv.get("biomes").map(|v| {
                let (invert, list) = v.strip_prefix('!').map_or((false, *v), |r| (true, r));
                match crate::refs::bits(
                    list,
                    crate::components::BIOME,
                    c.game.catalog.ids(ek::BIOME),
                    c.biomes.len() as u32,
                    &c.components,
                    "biome",
                ) {
                    Ok(mut bits) => {
                        if invert {
                            bits.iter_mut().for_each(|b| *b = !*b);
                        }
                        bits
                    }
                    Err(e) => {
                        log::error!("{name}.ctm: biomes: {e}");
                        Vec::new()
                    }
                }
            });
            let tint = kv.get("tint").and_then(|&kind| {
                if kind == "none" {
                    return Some(0);
                }
                let id = if kind.contains(':') { kind.to_owned() } else { format!("core:{kind}") };
                let index = c.tint_kinds.iter().position(|k| k.0 == id);
                if index.is_none() {
                    log::warn!("{name}: unknown tint {kind}");
                }
                index.map(|i| i as u8 + 1)
            });
            ctm.rules.push(Rule {
                tint,
                ignore_corners: kv.get("ignore_corners") == Some(&"true"),
                method,
                connect: match kv.get("connect").copied() {
                    Some("block") => Connect::Block,
                    Some("state") => Connect::State,
                    None | Some("tile") => Connect::Tile,
                    Some(v) => Connect::Matcher(matcher("connect", v)),
                },
                overlay,
                faces: kv.get("faces").map_or(0b111111, |v| faces(v)),
                inner_seams: kv.get("inner_seams").is_some_and(|v| *v == "true"),
                blocks,
                heights: kv.get("heights").map_or(Vec::new(), |v| ranges(v)),
                biomes,
                tiles,
                models,
                open: !overlay && kv.get("hides_neighbors").is_some_and(|v| *v == "false"),
                pick,
                // A model is one for the block, so every face's look at the rule must agree.
                symmetry: match kv.get("symmetry").copied() {
                    _ if has_models => 6,
                    Some("opposite") => 2,
                    Some("all") => 6,
                    _ => 1,
                },
                size: (
                    kv.get("width")
                        .and_then(|v| v.parse().ok())
                        .unwrap_or(1)
                        .max(1),
                    kv.get("height")
                        .and_then(|v| v.parse().ok())
                        .unwrap_or(1)
                        .max(1),
                ),
            });
        }
        if ctm.by_texture.len() <= tex as usize {
            ctm.by_texture.resize(tex as usize + 1, (0, 0));
        }
        ctm.by_texture[tex as usize] = (start, ctm.rules.len() as u32 - start);
    }
    let first_composite = names.list.len() as u32;
    for (rule, tex, src) in compact {
        let r = &ctm.rules[rule];
        let name = &names.list[tex as usize];
        let on = c.states.iter().enumerate().find_map(|(st, s)| {
            let hit = r.covers(st as u32) && off_cube(&looks.drawn(st as u32, s), tex, r.faces);
            hit.then(|| {
                c.game
                    .catalog
                    .ids(ek::BLOCK)
                    .iter()
                    .find(|n| *n.1 == s.block)
                    .map_or("a block", |n| n.0.as_str())
            })
        });
        if let Some(on) = on {
            let why = format!(
                "{name}.ctm: compact ctm doesn't support custom models, and {on} shows this texture on one: use ctm with all 47 tiles (or leave it out with blocks =)"
            );
            log::error!("{why}");
            panic!("{why}");
        }
        if ctm
            .models
            .iter()
            .flatten()
            .any(|b| (0..6).any(|d| r.faces & (1 << d) != 0 && super::mesher::box_face(b, d).is_some() && b.textures[d] == tex))
        {
            let why = format!(
                "{name}.ctm: compact ctm doesn't support custom models, and a tile's model shows this texture: use ctm with all 47 tiles"
            );
            log::error!("{why}");
            panic!("{why}");
        }
        let start = first_composite + extra.composites.len() as u32;
        extra
            .composites
            .extend(COMPACT.iter().map(|q| q.map(|code| src[code as usize])));
        ctm.rules[rule].tiles = (start..start + 47).collect();
    }
    let first_tinted = first_composite + extra.composites.len() as u32;
    let mut tinted_tiles: FxHashMap<(u32, u32), u32> = FxHashMap::default();
    for &(copy, of, rgb) in &copies {
        let &(start, len) = ctm.by_texture.get(of as usize).unwrap_or(&(0, 0));
        if len == 0 {
            continue;
        }
        let from = ctm.rules.len() as u32;
        for r in start..start + len {
            let mut rule = ctm.rules[r as usize].clone();
            for t in &mut rule.tiles {
                let next = first_tinted + extra.tinted.len() as u32;
                *t = *tinted_tiles.entry((*t, rgb)).or_insert_with(|| {
                    extra.tinted.push((*t, rgb));
                    next
                });
            }
            ctm.rules.push(rule);
        }
        if ctm.by_texture.len() <= copy as usize {
            ctm.by_texture.resize(copy as usize + 1, (0, 0));
        }
        ctm.by_texture[copy as usize] = (from, len);
    }
    ctm.connects_as = (0..names.list.len() as u32).collect();
    for &(copy, of, _) in &copies {
        ctm.connects_as[copy as usize] = of;
    }
    extra.names = names.list.split_off(base);
    if !ctm.rules.is_empty() {
        ctm.see_states(c, looks);
        log::info!(
            "connected textures: {} rules, {} models, {} textures, {} generated",
            ctm.rules.len(),
            ctm.models.len(),
            extra.names.len(),
            extra.composites.len()
        );
    }
    (ctm, extra)
}

impl Rule {
    fn layer(&self, tile: usize, tint: u8) -> Option<crate::content::FaceLayer> {
        Some(crate::content::FaceLayer { tex: *self.tiles.get(tile)?, tint: self.tint.unwrap_or(tint) })
    }
    fn covers(&self, state: u32) -> bool {
        self.blocks.is_empty() || crate::refs::has(&self.blocks, state)
    }
}

fn face_axes(dir: usize, turn: u8) -> ([i32; 3], [i32; 3]) {
    let c = &crate::gpu_layout::CORNERS[dir];
    let start = (turn & 3) as usize;
    let axis = |step: usize| std::array::from_fn(|i| c[(start + step) & 3][i] - c[start][i]);
    (axis(1), axis(3))
}

impl Ctm {
    /// Works out what the rules mean for each block state.
    fn see_states(&mut self, c: &Content, looks: &Looks) {
        let (any_models, any_open) = (self.rules.iter().any(|r| !r.models.is_empty()), self.rules.iter().any(|r| r.open));
        // What a face shows is each of its layers, as they connect.
        let leaves = |list: Vec<u32>| -> Vec<u32> {
            list.into_iter()
                .flat_map(|t| c.layers(t).iter().map(|l| self.connects_as(l.tex)))
                .collect()
        };
        let layered = |t: &u32| {
            c.layers(*t).len() > 1
                || c.layers(*t)
                    .first()
                    .is_some_and(|l| l.tex != *t || l.tint != 0)
        };
        let shown: Vec<_> = c
            .states
            .iter()
            .enumerate()
            .map(|(st, s)| {
                let d = looks.drawn(st as u32, s);
                let plain = d.cube().is_some_and(|b| b.textures == s.textures)
                    && d.textures == s.textures
                    && !s
                        .textures
                        .iter()
                        .any(|t| layered(t) || self.connects_as(*t) != *t);
                (!plain).then(|| Box::new(std::array::from_fn(|f| leaves(d.on_face(f)))))
            })
            .collect();
        self.shown = shown;
        if any_models {
            self.model_from = vec![(0, NO_MODEL); c.states.len()];
        }
        if any_open {
            self.open = vec![false; c.states.len()];
        }
        if !any_models && !any_open {
            return;
        }
        for (st, s) in c
            .states
            .iter()
            .enumerate()
            .filter(|(_, s)| s.liquid.is_none())
        {
            let d = looks.drawn(st as u32, s);
            for dir in 0..6 {
                for tex in d
                    .on_face(dir)
                    .into_iter()
                    .flat_map(|t| c.layers(t).iter().map(|l| l.tex))
                {
                    let &(start, len) = self.by_texture.get(tex as usize).unwrap_or(&(0, 0));
                    for rule in &self.rules[start as usize..(start + len) as usize] {
                        if !rule.covers(st as u32) {
                            continue;
                        }
                        if rule.open {
                            self.open[st] = true;
                        }
                        if !rule.models.is_empty() && rule.faces & (1 << dir) != 0 && self.model_from[st].1 == NO_MODEL {
                            self.model_from[st] = (dir as u8, tex);
                        }
                    }
                }
            }
        }
    }
}

impl Ctm {
    /// The texture `tex` connects as: a tinted copy as its picture.
    #[inline]
    fn connects_as(&self, tex: u32) -> u32 {
        self.connects_as.get(tex as usize).copied().unwrap_or(tex)
    }

    /// Whether a block of these flags hides the faces next to it.
    #[inline]
    pub fn hides(&self, flags: u32, state: u32) -> bool {
        flags & weft_abi::block_flags::OPAQUE != 0 && !self.open.get(state as usize).is_some_and(|o| *o)
    }

    /// Whether a rule says this state is drawn with holes.
    #[inline]
    pub fn is_open(&self, state: u32) -> bool {
        self.open.get(state as usize).is_some_and(|o| *o)
    }

    pub fn uses_texture(&self, tex: u32) -> bool {
        self.by_texture
            .get(tex as usize)
            .is_some_and(|&(_, count)| count != 0)
    }

    /// The model a rule picks for the block at `(x, y, z)` in the cube, if any.
    #[inline]
    pub fn model(&self, c: &Content, n: &Neighborhood, x: i32, y: i32, z: i32, state: u32) -> Option<&[ModelBox]> {
        let (dir, tex) = self.model_source(state)?;
        let &(start, len) = self.by_texture.get(tex as usize)?;
        let (rule, tile) = self
            .picks(c, n, x, y, z, dir as usize, 0, tex, start as usize..(start + len) as usize, [0; 3], false)
            .next()?;
        self.models
            .get(*rule.models.get(tile)? as usize)
            .map(Vec::as_slice)
    }

    pub fn model_source(&self, state: u32) -> Option<(u8, u32)> {
        self.model_from
            .get(state as usize)
            .copied()
            .filter(|f| f.1 != NO_MODEL)
    }

    /// Texture for face `dir` of the block at `(x, y, z)` in the cube, `tex` being its plain one.
    #[inline]
    #[allow(clippy::too_many_arguments)]
    pub fn resolve(
        &self,
        c: &Content,
        n: &Neighborhood,
        x: i32,
        y: i32,
        z: i32,
        dir: usize,
        turn: u8,
        layer: crate::content::FaceLayer,
        offset: [i32; 3],
    ) -> crate::content::FaceLayer {
        let tex = layer.tex;
        let Some(&(start, len)) = self.by_texture.get(tex as usize).filter(|v| v.1 > 0) else { return layer };
        self.picks(c, n, x, y, z, dir, turn, tex, start as usize..(start + len) as usize, offset, false)
            .next()
            .and_then(|(rule, tile)| rule.layer(tile, layer.tint))
            .unwrap_or(layer)
    }

    /// Additional material layers in resource-pack rule order.
    #[allow(clippy::too_many_arguments)]
    pub(super) fn overlays<'a>(
        &'a self,
        c: &'a Content,
        n: &'a Neighborhood,
        x: i32,
        y: i32,
        z: i32,
        dir: usize,
        turn: u8,
        layer: crate::content::FaceLayer,
        offset: [i32; 3],
    ) -> impl Iterator<Item = crate::content::FaceLayer> + 'a {
        let tex = layer.tex;
        let (start, len) = self
            .by_texture
            .get(tex as usize)
            .copied()
            .unwrap_or_default();
        self.picks(c, n, x, y, z, dir, turn, tex, start as usize..(start + len) as usize, offset, true)
            .filter_map(move |(rule, tile)| rule.layer(tile, layer.tint))
    }

    /// Whether `state` shows `tex` on face `dir`, in any of its layers, tinted or not.
    fn shows(&self, c: &Content, state: u32, dir: usize, tex: u32) -> bool {
        let tex = self.connects_as(tex);
        match self.shown.get(state as usize) {
            Some(Some(faces)) => faces[dir].contains(&tex),
            _ => c.states[state as usize].textures[dir] == tex,
        }
    }

    /// The first rule that goes for this face, and which of its tiles it wants.
    #[allow(clippy::too_many_arguments)]
    fn picks<'a>(
        &'a self,
        c: &'a Content,
        n: &'a Neighborhood,
        x: i32,
        y: i32,
        z: i32,
        dir: usize,
        turn: u8,
        tex: u32,
        rules: std::ops::Range<usize>,
        offset: [i32; 3],
        overlay: bool,
    ) -> impl Iterator<Item = (&'a Rule, usize)> + 'a {
        let s = n.states[pidx(x, y, z)];
        let info = &c.states[s as usize];
        let world = [n.origin[0] + x + offset[0], n.origin[1] + y + offset[1], n.origin[2] + z + offset[2]];
        let (r, u) = face_axes(dir, turn);
        let nrm = NORMALS[dir];
        let at = move |a: i32, b: i32, extra: [i32; 3]| {
            pidx(x + r[0] * a + u[0] * b + extra[0], y + r[1] * a + u[1] * b + extra[1], z + r[2] * a + u[2] * b + extra[2])
        };
        self.rules[rules].iter().filter_map(move |rule| {
            if rule.overlay != overlay || rule.faces & (1 << dir) == 0 || !rule.covers(s) {
                return None;
            }
            if !rule.heights.is_empty()
                && !rule
                    .heights
                    .iter()
                    .any(|&(lo, hi)| world[1] >= lo && world[1] <= hi)
            {
                return None;
            }
            if let Some(set) = &rule.biomes {
                let b = n.biomes[(z * 16 + x) as usize] as usize;
                if !crate::refs::has(set, b as u32) {
                    return None;
                }
            }
            let connects = |a: i32, b: i32| -> bool {
                let ns = n.states[at(a, b, [0; 3])];
                let same = match &rule.connect {
                    Connect::Block => c.states[ns as usize].block == info.block,
                    Connect::State => ns == s,
                    Connect::Tile => self.shows(c, ns, dir, tex),
                    Connect::Matcher(bits) => crate::refs::has(bits, ns),
                };
                // With inner seams a neighbor whose own face here is covered breaks the run.
                same && !(rule.inner_seams && {
                    let front = n.states[at(a, b, nrm)];
                    front != 0 && self.hides(c.states[front as usize].flags, front)
                })
            };
            let tile = match rule.method {
                Method::Ctm => {
                    let mut bits = 0usize;
                    for (bit, (a, b)) in [(-1, 0), (-1, -1), (0, -1), (1, -1), (1, 0), (1, 1), (0, 1), (-1, 1)]
                        .into_iter()
                        .enumerate()
                    {
                        if (!rule.ignore_corners || bit % 2 == 0) && connects(a, b) {
                            bits |= 1 << bit;
                        }
                    }
                    if overlay && bits == 0 {
                        return None;
                    }
                    if rule.ignore_corners {
                        let sides = bits as u8;
                        bits |= (sides.rotate_left(1) & sides.rotate_right(1)) as usize;
                    }
                    CTM47[bits] as usize
                }
                Method::Horizontal | Method::HorizontalVertical => {
                    let h = [3, 2, 0, 1][connects(-1, 0) as usize | (connects(1, 0) as usize) << 1];
                    if h != 3 || rule.method == Method::Horizontal {
                        h
                    } else {
                        let down = connects(0, -1) && !connects(-1, -1) && !connects(1, -1);
                        let up = connects(0, 1) && !connects(-1, 1) && !connects(1, 1);
                        match (down, up) {
                            (false, true) => 4,
                            (true, true) => 5,
                            (true, false) => 6,
                            _ => 3,
                        }
                    }
                }
                Method::Vertical | Method::VerticalHorizontal => {
                    let v = [3, 2, 0, 1][connects(0, -1) as usize | (connects(0, 1) as usize) << 1];
                    if v != 3 || rule.method == Method::Vertical {
                        v
                    } else {
                        let left = connects(-1, 0) && !connects(-1, 1) && !connects(-1, -1);
                        let right = connects(1, 0) && !connects(1, 1) && !connects(1, -1);
                        match (left, right) {
                            (false, true) => 4,
                            (true, true) => 5,
                            (true, false) => 6,
                            _ => 3,
                        }
                    }
                }
                Method::Top => {
                    let above = n.states[pidx(x, y + 1, z)];
                    if dir == 2 || dir == 3 || c.states[above as usize].block != info.block {
                        return None;
                    }
                    1
                }
                Method::Random => {
                    let group = (dir as u32) / rule.symmetry as u32;
                    rule.pick[(weft_noise::hash(group as u64, world[0] as i64, world[1] as i64, world[2] as i64) >> 56) as usize] as usize
                }
                Method::Repeat => {
                    let dot = |a: [i32; 3]| world[0] * a[0] + world[1] * a[1] + world[2] * a[2];
                    let (w, h) = rule.size;
                    (w * (-dot(u)).rem_euclid(h) + dot(r).rem_euclid(w)) as usize
                }
                Method::Fixed => 0,
            };
            Some((rule, tile))
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_what_shows_a_texture_off_a_cube_counts() {
        use weft_abi::BlockModel;
        let (t, sides_only) = ([7; 6], 0b110011);
        let cube = [ModelBox::whole(t)];
        assert!(!off_cube(&Drawn { model: BlockModel::Boxes, boxes: &cube, textures: t }, 7, 0b111111));
        let mut top = ModelBox::whole([0, 0, 0, 7, 0, 0]);
        top.max[1] = 0.5;
        let top = [top];
        let boxes = Drawn { model: BlockModel::Boxes, boxes: &top, textures: [0; 6] };
        assert!(off_cube(&boxes, 7, 0b111111));
        assert!(!off_cube(&boxes, 8, 0b111111));
        assert!(!off_cube(&boxes, 7, sides_only), "not on the faces the rule is for");
        // A face the file leaves out holds a texture only to fill the field.
        let mut gone = ModelBox::whole([7; 6]);
        gone.uv = [weft_abi::UV_NO_FACE; 6];
        let gone = [gone];
        assert!(!off_cube(&Drawn { model: BlockModel::Boxes, boxes: &gone, textures: [0; 6] }, 7, 0b111111));
    }

    #[test]
    fn axes_match_mesher_corners() {
        let mut model = crate::content::ModelBox::whole([1; 6]);
        for dir in 0..6 {
            for turn in 0..4 {
                model.turn[dir] = turn;
                let (corners, _) = super::super::mesher::box_face(&model, dir).unwrap();
                let axis = |end: usize| std::array::from_fn(|i| (corners[end][i] - corners[0][i]) as i32);
                assert_eq!(face_axes(dir, turn), (axis(1), axis(3)), "face {dir}, turn {turn}");
            }
        }
    }

    #[test]
    fn compact_table_agrees_with_quadrant_rule() {
        // Each quadrant of a 47 tile follows from its two edges and diagonal.
        for bits in 0..256usize {
            let has = |b: usize| bits & b != 0;
            let quad = |side_h: usize, side_v: usize, diag: usize| match (has(side_h), has(side_v)) {
                (true, true) if has(diag) => 1,
                (true, true) => 4,
                (true, false) => 3,
                (false, true) => 2,
                _ => 0,
            };
            let expect = [quad(1, 64, 128), quad(16, 64, 32), quad(1, 4, 2), quad(16, 4, 8)];
            assert_eq!(COMPACT[CTM47[bits] as usize], expect, "bits {bits:08b}");
        }
    }

    #[test]
    fn tile_ranges_expand() {
        let t = crate::assets::ctm_tiles("0-2 other:x/y", "base:block/glass");
        assert_eq!(t, ["base:block/glass/0", "base:block/glass/1", "base:block/glass/2", "other:x/y"]);
    }
}
