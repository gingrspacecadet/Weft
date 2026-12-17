//! Blocks as entries (`abi::comp::block`). A block's states are every combination of its
//! properties, each made of the block's parts whose keys fit it, in order, then the edits by tag.
//! Templates (`SHAPES_OF`) make a block for each source first, which edits and patterns then reach
//! like any other.

use glam::IVec3;
use std::borrow::Cow;

use rustc_hash::FxHashMap;
use weft_abi::{self as abi, BlockModel, ModId, RenderLayer, block_flags as bf, comp::block as b, data, value_op as vo};

use crate::components::{RawValue, matches};
use crate::content::{AIR, BlockCallbacks, BlockDef, ModelBox, Piece, Prop, Signal, StateInfo};
use crate::entries::{self, Entry, Folded, RawEntry, RawOp};

type Part = (String, Vec<RawOp>);

/// What the blocks came to, in id order (`core:air` first).
pub(crate) struct Blocks {
    pub states: Vec<StateInfo>,
    pub block_defs: Vec<BlockDef>,
    pub instance_data: FxHashMap<u32, crate::registry::RawBlockData>,
    /// Per block, its owner and each state's components.
    pub block_values: Vec<(ModId, Vec<Vec<RawValue>>)>,
    /// The menu each block but air opens, by name.
    pub opens_names: Vec<String>,
    pub block_names: FxHashMap<String, u32>,
    /// What may share a cell with a block though their shapes overlap (a matcher).
    pub shares: Vec<(String, String)>,
    /// Made by templates: (name, source, lang key).
    pub shapes: Vec<(String, String, String)>,
    /// (block, [(texture, its replacement)]): its item's follow.
    pub retextures: Vec<(String, Vec<(String, String)>)>,
    /// Edits by pattern: mod, name, whether they matched anything.
    pub patterns: Vec<(ModId, String, bool)>,
    /// Each state's rules, still text.
    pub rules: Vec<(usize, Vec<abi::BlockRule>)>,
    /// Each state's hazards, still text.
    pub hazards: Vec<(usize, Vec<abi::Hazard>)>,
    pub action_hooks: FxHashMap<String, Vec<u32>>,
    pub drops: Vec<RawEntry>,
    /// States with explicit attachment rules, including an empty list to disable attachment.
    pub adhesion: Vec<(u32, Vec<abi::Adhesion>)>,
}

/// Every mod's block entries in load order, frozen. Templates copy their item in `items` for each
/// block they make; `hot` blocks burn what touches them; `liquids` are liquids' blocks; `tex`
/// gives a texture's id.
#[allow(clippy::too_many_arguments)]
pub(crate) fn freeze(
    raw: Vec<RawEntry>,
    items: &mut Folded,
    hot: &[String],
    liquids: &[String],
    read_model: &dyn Fn(&str) -> Option<String>,
    tex: &mut dyn FnMut(&str) -> u32,
    mod_name: &dyn Fn(ModId) -> String,
    errors: &mut Vec<String>,
) -> Blocks {
    let mut f = entries::fold("block", raw, mod_name, errors);
    for e in &mut f.entries {
        for (list, tag) in [(hot, abi::comp::HOT), (liquids, abi::comp::LIQUIDS)] {
            if list.contains(&e.name) {
                e.parts
                    .push((String::new(), vec![set_op(RawValue::tag(tag))]));
            }
        }
    }
    let (tagged, named): (Vec<RawEntry>, Vec<RawEntry>) = std::mem::take(&mut f.patterns)
        .into_iter()
        .partition(|p| p.name.starts_with('#'));
    let (mut named_hits, mut tag_hits) = (vec![false; named.len()], vec![false; tagged.len()]);
    let mut blocks = f.entries;
    let own: Vec<usize> = blocks.iter().map(|e| e.parts.len()).collect();
    by_name(&mut blocks, &named, &mut named_hits, errors);
    let (made, shapes) = expand_templates(&mut blocks, &own, &tagged, items, errors);
    let first_made = blocks.len();
    blocks.extend(made);
    for (e, why) in std::mem::take(&mut f.missing) {
        match blocks[first_made..].iter_mut().find(|m| m.name == e.name) {
            Some(m) => entries::edit(m, e, errors),
            None => errors.push(why),
        }
    }
    for (e, why) in std::mem::take(&mut items.missing) {
        match items.entries.iter_mut().find(|i| i.name == e.name) {
            Some(i) => entries::edit(i, e, errors),
            None => items.missing.push((e, why)),
        }
    }
    by_name(&mut blocks[first_made..], &named, &mut named_hits, errors);
    blocks.sort_by(|a, b| a.name.cmp(&b.name));

    let mut out = Blocks {
        states: vec![air()],
        block_defs: vec![BlockDef {
            placement_mode: abi::PlacementMode::Player,
            name: "core:air".into(),
            owner: crate::registry::ENGINE,
            first_state: 0,
            states: 1,
            props: Vec::new(),
            opens: None,
            sneak_use: abi::sneak_use::EMPTY_HANDS,
            cb: BlockCallbacks::default(),
            sides: 0,
        }],
        block_values: vec![(crate::registry::ENGINE, vec![Vec::new()])],
        opens_names: Vec::new(),
        block_names: FxHashMap::default(),
        instance_data: FxHashMap::default(),
        shares: Vec::new(),
        rules: Vec::new(),
        hazards: Vec::new(),
        action_hooks: FxHashMap::default(),
        drops: Vec::new(),
        adhesion: Vec::new(),
        shapes,
        retextures: Vec::new(),
        patterns: Vec::new(),
    };
    let mut heads: Vec<(usize, String)> = Vec::new();
    for mut e in blocks {
        let index = out.block_defs.len() as u32;
        let first = out.states.len() as u32;
        for &c in &e.cells {
            crate::registry::write_cell(c, first);
        }
        let (props, count) = layout(&e, errors);
        let picks = picks(&e.name, &props, count, &e.parts, errors);
        let retexture: Vec<(String, String)> = e
            .or::<Vec<abi::Retexture>>(b::RETEXTURE, Vec::new())
            .into_iter()
            .map(|r| (r.from, r.to))
            .collect();
        // Its states may each have a model file and textures for it of their own: each read once.
        let mut files: FxHashMap<(String, Vec<(String, String)>), Option<crate::block_model::FileModel>> = FxHashMap::default();
        let mut state_values = Vec::with_capacity(count as usize);
        let mut pieces = Vec::new();
        let mut tagged_here = vec![false; tagged.len()];
        for picked in &picks {
            let mut s = Values::of(&e.parts, picked, &e.name, errors);
            s.apply_tagged(&tagged, &e.name, errors, |i| tagged_here[i] = true);
            if s.0.iter().any(|v| has_source(v)) {
                let textures = own_textures(&e.name);
                for v in s.0.iter_mut().filter(|v| has_source(v)) {
                    *v = Cow::Owned(of_source((**v).clone(), &e.name, &textures));
                }
            }
            for hook in s.or::<Vec<String>>(b::ACTION_HOOKS, Vec::new()) {
                out.action_hooks
                    .entry(hook)
                    .or_default()
                    .push(out.states.len() as u32);
            }
            if s.or(abi::comp::HARDNESS, 1.0f32) < 0.0 && !liquids.contains(&e.name) {
                s.0.push(Cow::Owned(RawValue::tag(abi::comp::UNBREAKABLE)));
            }
            let file_name = s
                .text(b::MODEL_FILE)
                .filter(|f| !f.is_empty())
                .unwrap_or(&e.name);
            let own: Vec<(String, String)> = s
                .or::<Vec<abi::ModelTexture>>(b::MODEL_TEXTURES, Vec::new())
                .into_iter()
                .map(|t| (t.name, t.texture))
                .collect();
            let file = files
                .entry((file_name.to_string(), own))
                .or_insert_with_key(|(name, own)| model_file(name, own, read_model, errors));
            let Baked { info, head, pieces: raw, rules: own_rules, tint } =
                bake_state(&e.name, index, &s, &retexture, file.as_ref(), tex, errors);
            // What its layers say of the tint is all there is of it.
            s.0.retain(|v| v.name != abi::comp::TINT && v.name != abi::comp::TINT_FACES);
            if let Some((kind, sides)) = tint {
                let text =
                    RawValue { name: abi::comp::TINT.into(), schema: "tint".into(), bytes: abi::data::bytes_of(&kind), text: Some(kind) };
                let sides = RawValue { name: abi::comp::TINT_FACES.into(), schema: "u8".into(), bytes: vec![sides], text: None };
                s.0.extend([Cow::Owned(text), Cow::Owned(sides)]);
            }
            if !own_rules.is_empty() {
                out.rules.push((out.states.len(), own_rules));
            }
            let hazards = s.or::<Vec<abi::Hazard>>(b::HAZARDS, Vec::new());
            if !hazards.is_empty() {
                out.hazards.push((out.states.len(), hazards));
            }
            if let Some(adhesion) = s.get(b::ADHESION) {
                out.adhesion.push((out.states.len() as u32, adhesion));
            }
            if !head.is_empty() {
                heads.push((out.states.len(), head));
            }
            if !raw.is_empty() {
                pieces.push((out.states.len(), raw));
            }
            out.states.push(info);
            state_values.push(
                s.0.into_iter()
                    .filter(|v| !v.name.starts_with("block."))
                    .map(Cow::into_owned)
                    .collect(),
            );
        }
        // On its sides: which ones each state lies on, from its `west`..`south` properties.
        let on_sides = state_values
            .first()
            .is_some_and(|v: &Vec<RawValue>| v.iter().any(|x| x.name == abi::comp::block::ON_SIDES));
        let side_props: Vec<(u8, &Prop)> = props
            .iter()
            .filter(|_| on_sides)
            .filter_map(|p| {
                let f = abi::FACE_NAMES.iter().position(|n| *n == p.name)?;
                (p.values.len() == 2 && p.values.iter().any(|v| v == "true")).then_some((f as u8, p))
            })
            .collect();
        let sides = side_props.iter().fold(0u8, |m, (f, _)| m | 1 << f);
        for (i, st) in out.states[first as usize..].iter_mut().enumerate() {
            st.sides = side_props
                .iter()
                .filter(|(_, p)| p.values[(i as u32 / p.stride) as usize % 2] == "true")
                .fold(0, |m, (f, _)| m | 1 << f);
        }
        // What a state gives, from its `power` property: two values are off and full.
        let power = props
            .iter()
            .find(|p| p.name == "power")
            .map(|p| (p.values.len() as u32, p.stride));
        for (i, st) in out.states[first as usize..].iter_mut().enumerate() {
            match power {
                Some((n, each)) => {
                    let at = (i as u32 / each) % n;
                    st.signal.levels = n.min(16) as u8;
                    st.signal.stride = each;
                    st.signal.level = if n == 2 { at as u8 * 15 } else { at.min(15) as u8 };
                }
                None if st.signal.kind == abi::signal_kind::SWITCH && !e.has(b::MANUAL_SIGNAL) => st.signal.level = 15,
                None => {}
            }
        }
        // What an edit by tag says of the block as a whole, if a state of it has the tag.
        for (i, p) in tagged.iter().enumerate().filter(|(i, _)| tagged_here[*i]) {
            tag_hits[i] = true;
            for op in p.ops.iter().filter(|op| block_only(&op.value.name)) {
                e.apply(op, p.owner, errors);
            }
        }
        if let Some(pools) = e.value(b::LOOT_POOLS).and_then(|v| {
            let v = of_source(v.clone(), &e.name, &own_textures(&e.name));
            data::from_bytes::<Vec<abi::LootPool>>(&v.bytes)
        }) {
            out.drops
                .push(RawEntry::engine(abi::entry_kind::LOOT, &e.name).set(abi::comp::loot::POOLS, pools));
        }
        let slots = e.or(b::INSTANCE_SLOTS, 0u32);
        let attach = e.or::<Vec<abi::Attach>>(b::INSTANCE_ATTACH, Vec::new());
        let shown = e.or::<Vec<u32>>(b::INSTANCE_SHOWN, Vec::new());
        let animation = e
            .text(b::INSTANCE_MODEL)
            .zip(e.text(b::INSTANCE_CLIP))
            .map(|(model, clip)| crate::registry::BlockAnimation {
                model: model.to_owned(),
                clip: clip.to_owned(),
                menu: e.has(b::ANIMATE_MENU),
            });
        if slots != 0 || !attach.is_empty() || !shown.is_empty() || animation.is_some() || e.has(b::INSTANCE_DATA) {
            out.instance_data
                .insert(index, crate::registry::RawBlockData { slots, attach, shown, animation });
        }
        out.block_values.push((e.owner, state_values));
        out.opens_names
            .push(e.text(b::OPENS).unwrap_or_default().to_string());
        if let Some(shares) = e.text(b::SHARES_CELL).filter(|t| !t.is_empty()) {
            out.shares.push((e.name.clone(), shares.to_string()));
        }
        if !retexture.is_empty() {
            out.retextures.push((e.name.clone(), retexture));
        }
        let cb = BlockCallbacks {
            preview_placement: e.callback(b::PREVIEW_PLACEMENT),
            on_use: e.callback(b::ON_USE),
            on_neighbor: e.callback(b::ON_NEIGHBOR),
            on_scheduled: e.callback(b::ON_SCHEDULED),
            on_carried: e.callback(b::ON_CARRIED),
            signal_read: e.callback(b::SIGNAL_READ),
            placement: e.callback(b::PLACEMENT),
            merge: e.callback(b::MERGE),
            on_grow: e.callback(b::ON_GROW),
            on_signal: e.callback(b::ON_SIGNAL),
            signal_gate: e.callback(b::SIGNAL_GATE),
        };
        let sneak_use = e.or(b::SNEAK_USE, abi::sneak_use::EMPTY_HANDS);
        use abi::PlacementMode;
        let placement_mode = match e.get::<u8>(b::PLACEMENT_MODE) {
            Some(mode) if mode == PlacementMode::Grid as u8 => PlacementMode::Grid,
            Some(mode) if mode == PlacementMode::Face as u8 => PlacementMode::Face,
            Some(mode) if mode == PlacementMode::Hit as u8 => PlacementMode::Hit,
            Some(_) => PlacementMode::Player,
            None if e.has(b::GRID_PLACEMENT) || e.has("plantable") => PlacementMode::Grid,
            None => PlacementMode::Player,
        };
        let def = BlockDef {
            name: e.name,
            owner: e.owner,
            first_state: first,
            states: count,
            props,
            cb,
            opens: None,
            sneak_use,
            sides,
            placement_mode,
        };
        // A piece's properties are of the state it is in.
        for (state, raw) in pieces {
            let to = |text: &str| def.changed_text(state as u32, text);
            for (bounds, left, alone) in raw {
                match (to(&left), to(&alone)) {
                    (Ok(left), Ok(alone)) => {
                        // What lies on sides is gone with its last one.
                        let left = if sides != 0 && out.states[left as usize].sides == 0 { AIR } else { left };
                        out.states[state].pieces.push(Piece { bounds, left, alone });
                    }
                    (Err(e), _) | (_, Err(e)) => errors.push(format!("{} piece: {e}", def.name)),
                }
            }
        }
        out.block_defs.push(def);
    }
    out.block_names = out
        .block_defs
        .iter()
        .enumerate()
        .map(|(i, b)| (b.name.clone(), i as u32))
        .collect();
    for (state, name) in heads {
        out.states[state].signal.head = out.block_names.get(&name).copied();
    }
    let hits = named_hits.into_iter().chain(tag_hits);
    out.patterns = named
        .into_iter()
        .chain(tagged)
        .zip(hits)
        .map(|(p, hit)| (p.owner, p.name, hit))
        .collect();
    out
}

fn set_op(value: RawValue) -> RawOp {
    RawOp { op: abi::value_op::SET, value, anchor: String::new() }
}

/// Edits by name (`*` in it, `name[prop=value]`) onto the blocks they name, as parts; without
/// properties their operations go on the block itself too.
fn by_name(blocks: &mut [Entry], named: &[RawEntry], hits: &mut [bool], errors: &mut Vec<String>) {
    let index: FxHashMap<String, usize> = blocks
        .iter()
        .enumerate()
        .map(|(i, e)| (e.name.clone(), i))
        .collect();
    for (p, hit) in named.iter().zip(hits.iter_mut()) {
        let (name, key) = entries::split_pattern(&p.name);
        let key = key.unwrap_or_default().trim();
        let found: Vec<usize> = match name.contains('*') {
            true => (0..blocks.len())
                .filter(|&i| matches(name, &blocks[i].name))
                .collect(),
            false => index.get(name).copied().into_iter().collect(),
        };
        for i in found {
            *hit = true;
            let e = &mut blocks[i];
            if key.is_empty() {
                for op in p.ops.iter().filter(|op| block_only(&op.value.name)) {
                    e.apply(op, p.owner, errors);
                }
            }
            e.parts.push((key.to_string(), p.ops.clone()));
        }
    }
}

/// A block's properties, each with the states between two of its values, and how many states
/// that makes: every combination, the last property changing fastest.
fn layout(e: &Entry, errors: &mut Vec<String>) -> (Vec<Prop>, u32) {
    let mut props: Vec<Prop> = Vec::new();
    let mut stride = 1u32;
    for p in e
        .or::<Vec<abi::BlockProp>>(b::PROPS, Vec::new())
        .into_iter()
        .rev()
    {
        if p.values.is_empty() || props.iter().any(|q| q.name == p.name) {
            errors.push(format!("block {}: property {} has no values or is there twice", e.name, p.name));
            continue;
        }
        let n = p.values.len() as u32;
        props.push(Prop { name: p.name, values: p.values, stride });
        stride *= n;
    }
    props.reverse();
    (props, stride)
}

/// For each state, the parts that go on it, in order.
fn picks(name: &str, props: &[Prop], count: u32, parts: &[Part], errors: &mut Vec<String>) -> Vec<Vec<u32>> {
    let mut out = vec![Vec::new(); count as usize];
    for (i, (key, _)) in parts.iter().enumerate() {
        match picked(props, count, key) {
            Ok(states) => states
                .into_iter()
                .for_each(|s| out[s as usize].push(i as u32)),
            Err(err) => errors.push(format!("block {name}: {err}")),
        }
    }
    out
}

/// The states (from 0) a key `prop=value,..` picks: those with every value it names.
fn picked(props: &[Prop], count: u32, key: &str) -> Result<Vec<u32>, String> {
    let mut fixed: Vec<(&Prop, u32)> = Vec::new();
    for (k, v) in crate::content::prop_pairs(key)? {
        let Some(p) = props.iter().find(|p| p.name == k) else {
            let known: Vec<&str> = props.iter().map(|p| p.name.as_str()).collect();
            return Err(format!("no property {k} (it has: {})", if known.is_empty() { "none".into() } else { known.join(", ") }));
        };
        let Some(i) = p.values.iter().position(|x| x == v) else {
            return Err(format!("property {k} has no value {v} (values: {})", p.values.join(", ")));
        };
        fixed.push((p, i as u32));
    }
    let fits = |s: u32| {
        fixed
            .iter()
            .all(|(p, v)| (s / p.stride) % p.values.len() as u32 == *v)
    };
    // Every property named: one state, worked out.
    if props
        .iter()
        .all(|p| fixed.iter().any(|f| std::ptr::eq(f.0, p)))
    {
        let s = fixed.iter().map(|(p, v)| v * p.stride).sum();
        return Ok(if fits(s) { vec![s] } else { Vec::new() });
    }
    Ok((0..count).filter(|&s| fits(s)).collect())
}

/// The key naming every property's value in state `s` of a layout.
fn full_key(props: &[Prop], s: u32) -> String {
    props
        .iter()
        .map(|p| format!("{}={}", p.name, p.values[((s / p.stride) % p.values.len() as u32) as usize]))
        .collect::<Vec<_>>()
        .join(",")
}

/// What only a block as a whole has: its states leave it out.
const BLOCK_ONLY: &[&str] = &[
    b::LOOT_POOLS,
    b::INSTANCE_DATA,
    b::INSTANCE_ATTACH,
    b::INSTANCE_SLOTS,
    b::INSTANCE_SHOWN,
    b::INSTANCE_MODEL,
    b::INSTANCE_CLIP,
    b::ANIMATE_MENU,
    b::PROPS,
    b::ON_USE,
    b::PREVIEW_PLACEMENT,
    b::MANUAL_SIGNAL,
    b::ON_NEIGHBOR,
    b::ON_SCHEDULED,
    b::ON_CARRIED,
    b::ON_GROW,
    b::PLACEMENT,
    b::GRID_PLACEMENT,
    b::PLACEMENT_MODE,
    b::MERGE,
    b::ON_SIGNAL,
    b::SIGNAL_GATE,
    b::SIGNAL_READ,
    b::OPENS,
    b::SNEAK_USE,
    b::SHARES_CELL,
    b::SHAPES_OF,
    b::RETEXTURE,
];

pub(crate) fn block_only(name: &str) -> bool {
    name.starts_with("block.") && BLOCK_ONLY.contains(&name)
}

/// One state's values, those its parts set borrowed from them.
struct Values<'a>(Vec<Cow<'a, RawValue>>);

impl<'a> Values<'a> {
    /// The parts `picked` of a block, in order.
    fn of(parts: &'a [Part], picked: &[u32], what: &str, errors: &mut Vec<String>) -> Values<'a> {
        let mut v = Values(Vec::new());
        for &i in picked {
            for op in parts[i as usize]
                .1
                .iter()
                .filter(|op| !block_only(&op.value.name))
            {
                v.apply(op, what, errors);
            }
        }
        v
    }

    fn apply(&mut self, op: &'a RawOp, what: &str, errors: &mut Vec<String>) {
        let at = self.0.iter().position(|v| v.name == op.value.name);
        match (op.op, at) {
            (vo::SET, Some(i)) => self.0[i] = Cow::Borrowed(&op.value),
            (vo::SET, None) => self.0.push(Cow::Borrowed(&op.value)),
            (vo::UNSET, Some(i)) => drop(self.0.remove(i)),
            (vo::UNSET, None) => {}
            _ => {
                // A list operation, on its own copy of the list.
                let mut one: Vec<RawValue> = at
                    .map(|i| self.0.remove(i).into_owned())
                    .into_iter()
                    .collect();
                entries::apply(&mut one, op, what, errors);
                self.0.extend(one.into_iter().map(Cow::Owned));
            }
        }
    }

    fn apply_tagged(&mut self, tagged: &'a [RawEntry], what: &str, errors: &mut Vec<String>, mut hit: impl FnMut(usize)) {
        for (i, p) in tagged.iter().enumerate() {
            if self
                .0
                .iter()
                .any(|v| v.schema.is_empty() && matches(&p.name[1..], &v.name))
            {
                hit(i);
                for op in p.ops.iter().filter(|op| !block_only(&op.value.name)) {
                    self.apply(op, what, errors);
                }
            }
        }
    }

    fn value(&self, name: &str) -> Option<&RawValue> {
        self.0.iter().map(|v| &**v).find(|v| v.name == name)
    }

    fn has(&self, name: &str) -> bool {
        self.value(name).is_some()
    }

    fn text(&self, name: &str) -> Option<&str> {
        self.value(name).and_then(|v| v.text.as_deref())
    }

    fn get<T: data::Data>(&self, name: &str) -> Option<T> {
        self.value(name)
            .filter(|v| v.schema == entries::schema::<T>())
            .and_then(|v| data::from_bytes(&v.bytes))
    }

    fn or<T: data::Data>(&self, name: &str, default: T) -> T {
        self.get(name).unwrap_or(default)
    }

    /// Value `name` of `schema` read in place by `f`.
    fn read<'v, T>(&'v self, name: &str, schema: &str, f: impl FnOnce(&mut &'v [u8]) -> Option<T>) -> Option<T> {
        self.value(name)
            .filter(|v| v.schema == schema)
            .and_then(|v| f(&mut v.bytes.as_slice()))
    }

    fn owned(self) -> Entry {
        Entry { values: self.0.into_iter().map(Cow::into_owned).collect(), ..Entry::default() }
    }
}

/// The first state of a block, from `parts`.
fn first_state<'a>(e: &Entry, parts: &'a [Part]) -> Values<'a> {
    let (props, _) = layout(e, &mut Vec::new());
    let picked: Vec<u32> = (0..parts.len() as u32)
        .filter(|&i| picked(&props, 1, &parts[i as usize].0).is_ok_and(|s| s.contains(&0)))
        .collect();
    Values::of(parts, &picked, &e.name, &mut Vec::new())
}

fn read<T: data::Data>(r: &mut &[u8]) -> Option<T> {
    T::read(r)
}

/// A packed `str` off the front of `r`, in place.
fn name<'a>(r: &mut &'a [u8]) -> Option<&'a str> {
    let n = read::<u32>(r)? as usize;
    let (text, rest) = (r.get(..n)?, r.get(n..)?);
    *r = rest;
    std::str::from_utf8(text).ok()
}

fn names<'a>(r: &mut &'a [u8]) -> Option<[&'a str; 6]> {
    let mut out = [""; 6];
    for t in &mut out {
        *t = name(r)?;
    }
    Some(out)
}

fn floats<const N: usize>(r: &mut &[u8]) -> Option<[f32; N]> {
    let mut out = [0.0; N];
    for v in &mut out {
        *v = read(r)?;
    }
    Some(out)
}

/// An `abi::ModelBox` read in place.
struct BoxView<'a> {
    min: [f32; 3],
    max: [f32; 3],
    textures: [&'a str; 6],
    uv: [[f32; 4]; 6],
    turn: [u8; 6],
    tilt: abi::BoxTilt,
    flat: bool,
}

impl<'a> BoxView<'a> {
    fn read(r: &mut &'a [u8]) -> Option<BoxView<'a>> {
        let (min, max, textures) = (floats(r)?, floats(r)?, names(r)?);
        let mut uv = [[0.0; 4]; 6];
        for f in &mut uv {
            *f = floats(r)?;
        }
        let mut turn = [0; 6];
        for t in &mut turn {
            *t = read(r)?;
        }
        let tilt = abi::BoxTilt { origin: floats(r)?, axis: floats(r)?, degrees: read(r)? };
        Some(BoxView { min, max, textures, uv, turn, tilt, flat: read(r)? })
    }
}

fn model_of(v: u32) -> BlockModel {
    match v {
        0 => BlockModel::None,
        2 => BlockModel::Cross,
        4 => BlockModel::Boxes,
        8 => BlockModel::Wire,
        _ => BlockModel::Cube,
    }
}

fn layer_of(v: u32) -> RenderLayer {
    match v {
        1 => RenderLayer::Cutout,
        2 => RenderLayer::Translucent,
        _ => RenderLayer::Opaque,
    }
}

/// `<ns>:block/<name>` on every face.
fn own_textures(block: &str) -> [String; 6] {
    let (ns, path) = block.split_once(':').unwrap_or(("core", block));
    std::array::from_fn(|_| format!("{ns}:block/{path}"))
}

/// A state's model file (`models/block/<name>.json` of its namespace's mod, the block's name or
/// `MODEL_FILE`), `own` its textures for the file's `#names`: read here, so collision and
/// selection follow it on the server and every client alike.
fn model_file(
    file: &str,
    own: &[(String, String)],
    read: &dyn Fn(&str) -> Option<String>,
    errors: &mut Vec<String>,
) -> Option<crate::block_model::FileModel> {
    let (ns, path) = file.split_once(':')?;
    crate::block_model::load_with(&format!("{ns}:block/{path}"), read, own).unwrap_or_else(|err| {
        errors.push(err);
        None
    })
}

/// Cross is only a registration preset; every consumer receives ordinary boxes.
pub(crate) fn cross(textures: [u32; 6], tall: bool) -> Vec<ModelBox> {
    let edge = 0.5 - 0.35 * std::f32::consts::SQRT_2;
    [(0.0, textures[0]), (1.0, textures[3])]
        .into_iter()
        .take(1 + tall as usize)
        .flat_map(|(y, tex)| {
            [-45.0, 45.0].map(|degrees| {
                let mut bx = ModelBox::whole([tex; 6]);
                bx.min = [edge, y, 0.5];
                bx.max = [1.0 - edge, y + 1.0, 0.5];
                bx.uv = [abi::UV_NO_FACE; 6];
                bx.uv[4] = [0.0, 0.0, 16.0, 16.0];
                bx.uv[5] = [0.0, 0.0, 16.0, 16.0];
                bx.tilt = abi::BoxTilt { origin: [0.5, y, 0.5], axis: [0.0, 1.0, 0.0], degrees };
                bx.flat = true;
                bx
            })
        })
        .collect()
}

/// One state as its values say (absent: the defaults), its textures renamed by `retexture` and
/// shaped by its block's model file. Also gives its piston head's name and its pieces, their
/// properties still text.
fn bake_state(
    name: &str,
    block: u32,
    s: &Values,
    retexture: &[(String, String)],
    file: Option<&crate::block_model::FileModel>,
    tex: &mut dyn FnMut(&str) -> u32,
    errors: &mut Vec<String>,
) -> Baked {
    let mut model = model_of(s.or(b::MODEL, BlockModel::Cube as u32));
    let own_layer = if model == BlockModel::Boxes { RenderLayer::Cutout } else { RenderLayer::Opaque };
    let mut layer = layer_of(s.or(b::LAYER, own_layer as u32));
    // Names read where they are: a state's are mostly the same as many others'.
    let own;
    let mut textures: [&str; 6] = match s.read(b::TEXTURES, entries::schema::<[String; 6]>(), names) {
        Some(t) => t,
        None => {
            own = own_textures(name);
            std::array::from_fn(|i| own[i].as_str())
        }
    };
    let mut boxes: Vec<BoxView> = s
        .read(b::BOXES, entries::schema::<Vec<abi::ModelBox>>(), |r| (0..read::<u32>(r)?).map(|_| BoxView::read(r)).collect())
        .unwrap_or_default();
    // A model file: its elements become the boxes (faces left to the block keep the state's
    // textures), a cube parent sets the face textures.
    let mut opacity = s.get::<u8>(b::LIGHT_OPACITY);
    if let Some(m) = file {
        if let Some(cube) = &m.cube {
            for (i, t) in cube.iter().enumerate().filter(|(_, t)| !t.is_empty()) {
                textures[i] = t;
            }
        }
        if !m.boxes.is_empty() {
            model = BlockModel::Boxes;
            opacity = Some(0);
            if layer == RenderLayer::Opaque {
                layer = RenderLayer::Cutout;
            }
            boxes = m
                .boxes
                .iter()
                .map(|x| BoxView {
                    min: x.min,
                    max: x.max,
                    textures: std::array::from_fn(|i| x.textures[i].as_str()),
                    uv: x.uv,
                    turn: x.turn,
                    tilt: x.tilt,
                    flat: x.flat,
                })
                .collect();
        }
    }
    let mut flags = crate::tag_bits::block::TAGS
        .iter()
        .filter(|f| s.has(f.0))
        .fold(if s.has(b::NOT_SOLID) { 0 } else { bf::SOLID }, |all, f| all | f.1);
    if model == BlockModel::Cube && layer == RenderLayer::Opaque {
        flags |= bf::OPAQUE;
    }
    let opacity = opacity.unwrap_or(if flags & bf::OPAQUE != 0 { 15 } else { 0 });
    let filter: [u8; 3] = s.or(b::LIGHT_FILTER, [0; 3]);
    let turn = match s.get::<u8>(b::TURN) {
        Some(i) => weft_abi::Turn::from_index(i).unwrap_or_else(|| {
            errors.push(format!("{name}: turn {i} is none of the 24"));
            weft_abi::Turn::NONE
        }),
        None => weft_abi::Turn::NONE,
    };
    let sixteenths = |name: &str| -> Vec<[f32; 6]> {
        s.or::<Vec<[f32; 6]>>(name, Vec::new())
            .into_iter()
            .map(|x| {
                let (a, b) = turn.bounds([x[0], x[1], x[2]], [x[3], x[4], x[5]], 16.0);
                [a[0], a[1], a[2], b[0], b[1], b[2]].map(|v| v / 16.0)
            })
            .collect()
    };
    let (mut hitbox, outline) = (sixteenths(b::HITBOX), sixteenths(b::OUTLINE));
    let cylinder = s
        .get::<[f32; 3]>(b::CYLINDER)
        .and_then(|[radius, half, grip]| {
            if !(0.0 < radius && radius <= 1.5 && 0.0 < half && half <= 0.5 && (0.0..=4.0).contains(&grip)) {
                errors.push(format!("{name}: invalid cylinder radius, half length or grip"));
                return None;
            }
            let axis = glam::DVec3::from_array(turn.vector([0, 0, 1]).map(f64::from));
            let shape = crate::physics::Cylinder {
                center: glam::DVec3::splat(0.5),
                axis,
                radius: f64::from(radius),
                half: f64::from(half),
                grip: f64::from(grip),
            };
            let b = shape.bounds();
            hitbox = vec![[b.min.x as f32, b.min.y as f32, b.min.z as f32, b.max.x as f32, b.max.y as f32, b.max.z as f32]];
            (flags & bf::SOLID != 0).then_some(shape)
        });
    let rules = s.or::<Vec<abi::BlockRule>>(b::RULES, Vec::new());
    let pieces = s
        .or::<Vec<abi::Piece>>(b::PIECES, Vec::new())
        .into_iter()
        .map(|p| {
            let (a, b) = turn.bounds(p.min, p.max, 16.0);
            ([a[0], a[1], a[2], b[0], b[1], b[2]].map(|v| v / 16.0), p.left, p.alone)
        })
        .collect();
    let signal: abi::SignalDesc = s.get(b::SIGNAL).unwrap_or(abi::SignalDesc::DEFAULT);
    // Its faces' layers, each tinted by a kind or not: what reads one kind of a block (particles,
    // an item's icon) gets the first, on the sides any drawn face has one.
    let mut kind = None;
    let faces: [String; 6] = std::array::from_fn(|i| face_texture(textures[i], retexture));
    let mut kinded = 0u8;
    let mut note = |t: &str, side: usize| {
        if let Some(k) = abi::layers(t).find_map(|l| l.kind) {
            kind.get_or_insert_with(|| k.to_string());
            kinded |= 1 << side;
        }
    };
    let mut boxes: Vec<ModelBox> = boxes
        .iter()
        .map(|x| {
            let textures = std::array::from_fn(|i| {
                let t = if x.textures[i].is_empty() { faces[i].clone() } else { face_texture(x.textures[i], retexture) };
                if x.uv[i] != abi::UV_NO_FACE {
                    note(&t, i);
                }
                tex(&t)
            });
            ModelBox {
                turn: x.turn,
                tilt: weft_abi::BoxTilt { origin: x.tilt.origin.map(|v| v / 16.0), ..x.tilt },
                min: x.min.map(|v| v / 16.0),
                max: x.max.map(|v| v / 16.0),
                textures,
                uv: x.uv,
                flat: x.flat,
            }
        })
        .map(|b| if turn == weft_abi::Turn::NONE { b } else { b.turned(turn) })
        .collect();
    if model != BlockModel::Boxes && model != BlockModel::None {
        for (i, t) in faces.iter().enumerate() {
            note(t, i);
        }
    }
    let tint = kind.map(|k| (k, kinded));
    boxes.shrink_to_fit();
    let of_model = || -> Vec<[f32; 6]> {
        boxes
            .iter()
            .map(|b| [b.min[0], b.min[1], b.min[2], b.max[0], b.max[1], b.max[2]])
            .collect()
    };
    // What stops a walker: nothing at all unless it is solid, decided here once for whoever asks.
    let physical = sixteenths(b::COLLISION_BOX);
    let collision = if flags & bf::SOLID == 0 {
        Vec::new()
    } else if !physical.is_empty() {
        physical
    } else if !hitbox.is_empty() {
        hitbox.clone()
    } else if model == BlockModel::Boxes {
        of_model()
    } else {
        vec![[0.0, 0.0, 0.0, 1.0, 1.0, 1.0]]
    };
    let selection: Vec<[f32; 6]> = if !hitbox.is_empty() {
        hitbox
    } else if model == BlockModel::Cube {
        vec![[0.0, 0.0, 0.0, 1.0, 1.0, 1.0]]
    } else if !boxes.is_empty() {
        of_model()
    } else if model == BlockModel::Cross {
        vec![[0.125, 0.0, 0.125, 0.875, 0.8, 0.875]]
    } else {
        vec![[0.0, 0.0, 0.0, 1.0, 1.0, 1.0]]
    };
    // Offsets in coverage records use signed 16.16 coordinates. Bound the indexing work
    // before enumerating cells, including malformed bounds read from a model file.
    let target = if flags & bf::TARGET_OUTLINE != 0 { outline.as_slice() } else { &[] };
    let extra = if collision == selection { &[][..] } else { collision.as_slice() };
    let bounds = || selection.iter().chain(target).chain(extra);
    let valid = bounds().all(|b| b.iter().all(|v| v.is_finite() && v.abs() < 32767.0) && (0..3).all(|i| b[i] <= b[i + 3]))
        && bounds()
            .map(|b| {
                (0..3)
                    .map(|i| f64::from(b[i + 3].ceil() - b[i].floor()))
                    .product::<f64>()
            })
            .sum::<f64>()
            <= 1_048_576.0;
    if !valid {
        errors.push(format!("{name}: invalid or excessively large block hitbox"));
    }
    use crate::world::placement::covered_cells;
    let cells = if valid { covered_cells(&selection, cylinder, target, extra, IVec3::ZERO) } else { Vec::new() };
    let tall = cells.contains(&IVec3::Y)
        && (target.is_empty()
            || model != BlockModel::Cross
            || covered_cells(&selection, cylinder, &[], &[], IVec3::ZERO).contains(&IVec3::Y));
    let own: [u32; 6] = if model == BlockModel::None { [0; 6] } else { std::array::from_fn(|i| tex(&faces[i])) };
    let item_face = match s.get::<u8>(b::ITEM_FACE) {
        Some(f) => Some(f),
        None => matches!(model, BlockModel::Cross | BlockModel::None | BlockModel::Wire).then_some(0),
    }
    .map(|f| if f < 6 { turn.face(f as usize) as u8 } else { f });
    if model == BlockModel::Cube {
        let mut cube = ModelBox::whole(crate::content::turned_faces(turn, own));
        cube.turn = crate::content::turned_pictures(turn, s.or(b::TURNS, [0u8; 6]).map(|t| t % 4));
        boxes = vec![cube];
        model = BlockModel::Boxes;
    }
    if model == BlockModel::Cross {
        boxes = cross(own, tall)
            .into_iter()
            .map(|b| if turn == abi::Turn::NONE { b } else { b.turned(turn) })
            .collect();
        model = BlockModel::Boxes;
    }
    let info = StateInfo {
        liquid_walls: match s.or(b::LIQUID_WALLS, u8::MAX) {
            u8::MAX => u8::MAX,
            walls => turn.faces(walls),
        },
        block,
        turn,
        sides: 0,
        flags,
        // Light, tint, hardness, friction, drag and support come from components.
        light: [0; 3],
        absorb: std::array::from_fn(|i| opacity.saturating_add(filter[i])),
        opacity,
        tint: 0,
        tint_faces: 0x3F,
        layer,
        level: 0,
        model,
        item_face,
        random_transform: crate::content::RandomTransform {
            offset: s.or(b::RANDOM_OFFSET, 0.0),
            height_scale: s.or(b::RANDOM_HEIGHT_SCALE, [1.0; 2]),
            width_scale: s.or(b::RANDOM_WIDTH_SCALE, [1.0; 2]),
            scale: s.or(b::RANDOM_SCALE, [1.0; 2]),
            yaw: s.or(b::RANDOM_YAW, [0.0f32; 2]),
            pitch: s.or(b::RANDOM_PITCH, [0.0f32; 2]),
            roll: s.or(b::RANDOM_ROLL, [0.0f32; 2]),
        },
        signal: Signal {
            kind: signal.kind,
            inputs: turn.faces(signal.inputs as u8),
            locks: turn.faces(signal.locks as u8),
            watches: turn.faces(signal.watches as u8),
            gives: turn.faces(signal.gives as u8),
            strong: turn.faces(signal.strong as u8),
            front: if signal.front < 6 { turn.face(signal.front as usize) as u8 } else { 6 },
            delay: signal.delay.min(31) as u8,
            flags: signal.flags as u8,
            ..Signal::default()
        },
        // A box model's faces default to these (the particles of breaking it show them too).
        textures: crate::content::turned_faces(turn, own),
        boxes,
        collision,
        cylinder,
        selection,
        outline,
        hardness: 1.0,
        sound_absorption: 0.18,
        friction: 0.6,
        drag: 1.0,
        conductor: false,
        liquid: None,
        spread: None,
        effects: [crate::content::Fx::NONE; 6],
        pieces: Vec::new(),
        cells,
        rules: Vec::new(),
        hazards: Vec::new(),
    };
    Baked { info, head: signal.head, pieces, rules, tint }
}

/// A state as `bake_state` made it: also its piston head's name, its pieces with their properties
/// still text, its rules, and the tint kind its faces' layers have and the sides they have it on.
struct Baked {
    info: StateInfo,
    head: String,
    pieces: Vec<([f32; 6], String, String)>,
    rules: Vec<abi::BlockRule>,
    tint: Option<(String, u8)>,
}

/// A face's layers (`abi::comp::LAYERS`) renamed by `retexture`, as one text.
fn face_texture(spec: &str, retexture: &[(String, String)]) -> String {
    let renamed = |n: &str| -> String {
        retexture
            .iter()
            .find(|r| r.0 == n)
            .map_or(n, |r| r.1.as_str())
            .to_string()
    };
    if !spec.contains([' ', '#', '@']) {
        return renamed(spec);
    }
    let names: Vec<String> = abi::layers(spec).map(|l| renamed(l.name)).collect();
    abi::layers_text(
        abi::layers(spec)
            .zip(&names)
            .map(|(l, n)| abi::Layer { name: n, ..l }),
    )
}

fn air() -> StateInfo {
    StateInfo {
        cylinder: None,
        turn: weft_abi::Turn::NONE,
        sides: 0,
        liquid_walls: u8::MAX,
        signal: Signal::default(),
        block: 0,
        flags: bf::REPLACEABLE | bf::NOT_TARGETABLE,
        light: [0; 3],
        absorb: [0; 3],
        opacity: 0,
        tint: 0,
        tint_faces: 0,
        layer: RenderLayer::Opaque,
        level: 0,
        model: BlockModel::None,
        item_face: None,
        random_transform: crate::content::RandomTransform::NONE,
        textures: [0; 6],
        boxes: Vec::new(),
        collision: Vec::new(),
        selection: Vec::new(),
        outline: Vec::new(),
        hardness: -1.0,
        sound_absorption: 1.0,
        friction: 0.6,
        drag: 1.0,
        conductor: false,
        liquid: None,
        spread: None,
        effects: [crate::content::Fx::NONE; 6],
        pieces: Vec::new(),
        cells: Vec::new(),
        rules: Vec::new(),
        hazards: Vec::new(),
    }
}

/// Is it what a block should be counted for: a value, or a tag saying how it is mined. Other tags
/// say what it is, which a stair of it isn't.
fn carries_over(v: &RawValue) -> bool {
    // Its steps are states of that block, which a stair hasn't got.
    if v.name.starts_with("block.") {
        return false;
    }
    !v.schema.is_empty() || !v.bytes.is_empty() || v.text.is_some() || v.name.starts_with("mineable/")
}

/// The blocks templates make (`Registry::shapes_of`), of every mod's, each template gone from
/// the lists, each with a copy of the template's item where that was. A source is a full cube
/// by its own registration, found by its name or a tag edits by name may have given it; a made
/// block shows its textures and is mined like it. `own` is how many parts each block had before
/// the edits by name. Gives the blocks and (name, source's name, lang key) of each.
fn expand_templates(
    blocks: &mut Vec<Entry>,
    own: &[usize],
    tagged: &[RawEntry],
    items: &mut Folded,
    errors: &mut Vec<String>,
) -> (Vec<Entry>, Vec<(String, String, String)>) {
    let mut templates: Vec<(usize, abi::ShapesOf)> = blocks
        .iter()
        .enumerate()
        .filter_map(|(i, entry)| Some((i, entry.get(b::SHAPES_OF)?)))
        .collect();
    if templates.is_empty() {
        return (Vec::new(), Vec::new());
    }
    templates.sort_by_key(|(i, of)| (of.single_source().is_none(), blocks[*i].name.as_str()));
    // Geometry comes from the source registration. Material values include edits to the source.
    let firsts: Vec<Option<(Values, Values)>> = blocks
        .iter()
        .zip(own)
        .map(|(e, &own)| {
            if e.has(b::SHAPES_OF) {
                return None;
            }
            let original = first_state(e, &e.parts[..own]);
            if model_of(original.or(b::MODEL, BlockModel::Cube as u32)) != BlockModel::Cube {
                return None;
            }
            let mut edited = first_state(e, &e.parts);
            // The final bake reports edit errors on the source itself.
            edited.apply_tagged(tagged, &e.name, &mut Vec::new(), |_| {});
            Some((original, edited))
        })
        .collect();
    let mut made: Vec<Entry> = Vec::new();
    // By the template's item.
    let mut made_items: FxHashMap<String, Vec<Entry>> = FxHashMap::default();
    let mut source_tags: Vec<(usize, String)> = Vec::new();
    let mut shapes = Vec::new();
    for (t, of) in &templates {
        let template = &blocks[*t];
        let short = &of.kind;
        let item = items
            .entries
            .iter()
            .find(|i| i.text(abi::comp::item::BLOCK) == Some(template.name.as_str()));
        let (props, count) = layout(template, errors);
        let picks = picks(&template.name, &props, count, &template.parts, errors);
        let states: Vec<Vec<RawValue>> = picks
            .iter()
            .map(|p| {
                Values::of(&template.parts, p, &template.name, errors)
                    .owned()
                    .values
            })
            .collect();
        let taken = crate::refs::compile_with(&of.sources, blocks.len() as u32, |term| {
            Ok(blocks
                .iter()
                .enumerate()
                .filter_map(|(i, source)| {
                    let (_, edited) = firsts[i].as_ref()?;
                    let fits = match &term {
                        crate::refs::Ref::Tags(pattern) => edited
                            .0
                            .iter()
                            .any(|v| v.schema.is_empty() && matches(pattern, &v.name)),
                        crate::refs::Ref::Name(n, props) => props.is_empty() && source.name == *n,
                    };
                    fits.then_some(i as u32)
                })
                .collect())
        })
        .unwrap_or_else(|e| {
            errors.push(format!("{}: {e}", template.name));
            Vec::new()
        });
        for (s, source) in blocks.iter().enumerate() {
            let Some((first, edited)) = &firsts[s] else { continue };
            if !crate::refs::has(&taken, s as u32) {
                continue;
            }
            let name = format!("{}{}", source.name, of.suffix);
            // Two mods asking for the same, or a mod's own block by that name, are the one.
            if made.iter().any(|m| m.name == name) || blocks.iter().any(|b| b.name == name) {
                continue;
            }
            let id = source.name.replace(':', ".");
            source_tags.push((s, format!("{short}_of/{id}")));
            let mut textures: [String; 6] = edited
                .get(b::TEXTURES)
                .unwrap_or_else(|| own_textures(&source.name));
            for r in source.or::<Vec<abi::Retexture>>(b::RETEXTURE, Vec::new()) {
                textures
                    .iter_mut()
                    .filter(|t| **t == r.from)
                    .for_each(|t| *t = r.to.clone());
            }
            let of_source = |v: RawValue| of_source(v, &source.name, &textures);
            let parts: Vec<Part> = states
                .iter()
                .enumerate()
                .map(|(i, own)| {
                    let v = shaped(own.clone(), first, edited, &textures, &format!("{short}/{id}"));
                    (full_key(&props, i as u32), v.into_iter().map(of_source).map(set_op).collect())
                })
                .collect();
            let mut values: Vec<RawValue> = template.values.iter().cloned().map(of_source).collect();
            values.retain(|v| v.name != b::SHAPES_OF);
            shapes.push((name.clone(), source.name.clone(), format!("shape.{short}")));
            if let Some(i) = item {
                let mut it = Entry { name: name.clone(), cells: Vec::new(), ..i.clone() };
                it.set(abi::comp::item::BLOCK, name.clone());
                it.set(abi::comp::LAYERS, String::new());
                made_items.entry(i.name.clone()).or_default().push(it);
            }
            made.push(Entry { name, owner: template.owner, cells: Vec::new(), values, callers: template.callers.clone(), parts });
        }
    }
    drop(firsts);
    for (s, tag) in source_tags {
        blocks[s]
            .parts
            .push((String::new(), vec![set_op(RawValue::tag(&tag))]));
    }
    let names: Vec<String> = templates
        .iter()
        .map(|(t, _)| blocks[*t].name.clone())
        .collect();
    blocks.retain(|e| !e.has(b::SHAPES_OF));
    items.entries = std::mem::take(&mut items.entries)
        .into_iter()
        .flat_map(|i| match made_items.remove(&i.name) {
            Some(list) => list,
            None if names
                .iter()
                .any(|n| i.text(abi::comp::item::BLOCK) == Some(n.as_str())) =>
            {
                Vec::new()
            }
            None => vec![i],
        })
        .collect();
    (made, shapes)
}

fn has_source(v: &RawValue) -> bool {
    v.bytes.windows(7).any(|w| w == b"{source")
}

/// `v` of a block made of `source` (its name) with `{source}` in its texts as that name,
/// `{source.name}` and `{source.mod}` as its parts (for paths: no `:` in them) and
/// `{source.side}` (`top`, `bottom`, or a face: `north`..) as its texture there. Of texts with
/// alternatives (`{source.side}_inner | {source.top}`) the first texture that exists is taken.
fn of_source(v: RawValue, source: &str, textures: &[String; 6]) -> RawValue {
    if !has_source(&v) {
        return v;
    }
    let face = |name: &str| match name {
        "side" => Some(4),
        "top" => Some(3),
        "bottom" => Some(2),
        n => abi::FACE_NAMES.iter().position(|f| *f == n),
    };
    let one = |t: &str| -> String {
        let (owner, path) = source.split_once(':').unwrap_or(("", source));
        let mut out = t
            .trim()
            .replace("{source}", source)
            .replace("{source.name}", path)
            .replace("{source.mod}", owner);
        while let Some(at) = out.find("{source.") {
            let Some(end) = out[at..].find('}') else { break };
            let tex = face(&out[at + 8..at + end])
                .map_or("", |f| textures[f].as_str())
                .to_string();
            out.replace_range(at..at + end + 1, &tex);
        }
        out
    };
    let mut f = |t: &str| -> String {
        if !t.contains("{source") {
            return t.to_string();
        }
        if !t.contains('|') {
            return one(t);
        }
        let all: Vec<String> = t.split('|').map(one).collect();
        let exists = |n: &&String| crate::modloader::asset_exists(n, "textures", "png");
        all.iter()
            .find(exists)
            .or(all.last())
            .cloned()
            .unwrap_or_default()
    };
    let bytes = crate::components::map_texts(&v.schema, &v.bytes, &mut f).unwrap_or(v.bytes);
    let text = v
        .text
        .as_ref()
        .map(|_| abi::data::from_bytes::<String>(&bytes).unwrap_or_default());
    RawValue { bytes, text, ..v }
}

/// A template's state `own` made of `source`'s first state: its textures and light filter; for a
/// cube its look and flags too, for another shape a translucent source's layer; its values (but
/// how it grows) unless the template sets them; and the tag `tag` naming the source.
fn shaped(mut own: Vec<RawValue>, source: &Values, material: &Values, textures: &[String; 6], tag: &str) -> Vec<RawValue> {
    let inherit = |own: &mut Vec<RawValue>, name: &str| {
        if !own.iter().any(|v| v.name == name) {
            own.extend(source.value(name).cloned());
        }
    };
    if !own.iter().any(|v| v.name == b::TEXTURES) {
        let mut e = Entry { values: own, ..Entry::default() };
        e.set(b::TEXTURES, textures.clone());
        own = e.values;
    }
    inherit(&mut own, b::LIGHT_FILTER);
    let model = model_of(Entry { values: own.clone(), ..Entry::default() }.or(b::MODEL, BlockModel::Cube as u32));
    if model == BlockModel::Cube {
        for name in [b::LAYER, b::LIGHT_OPACITY, b::NOT_SOLID]
            .into_iter()
            .chain(crate::tag_bits::block::TAGS.iter().map(|f| f.0))
        {
            inherit(&mut own, name);
        }
    } else if layer_of(source.or(b::LAYER, 0)) == RenderLayer::Translucent {
        inherit(&mut own, b::LAYER);
        inherit(&mut own, b::CULL_SAME);
    }
    let carried: Vec<RawValue> = material
        .0
        .iter()
        .filter(|v| carries_over(v) && !own.iter().any(|o| o.name == v.name))
        .map(|v| v.as_ref().clone())
        .collect();
    own.extend(carried);
    own.push(RawValue::tag(tag));
    own
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn keys_pick_states() {
        let prop = |name: &str, values: &[&str], stride| Prop {
            name: name.into(),
            values: values.iter().map(|v| v.to_string()).collect(),
            stride,
        };
        let props = [prop("facing", &["north", "east", "south", "west"], 2), prop("lit", &["false", "true"], 1)];
        assert_eq!(picked(&props, 8, "").unwrap().len(), 8);
        assert_eq!(picked(&props, 8, "lit=true").unwrap(), [1, 3, 5, 7]);
        assert_eq!(picked(&props, 8, " lit = true , facing=south").unwrap(), [5], "in any order, the last property fastest");
        assert_eq!(picked(&props, 8, "lit=true,lit=false").unwrap(), Vec::<u32>::new());
        assert!(picked(&props, 8, "age=1").is_err() && picked(&props, 8, "lit=maybe").is_err());
        assert_eq!(full_key(&props, 5), "facing=south,lit=true");
    }

    #[test]
    fn values_of_the_source() {
        let textures: [String; 6] = std::array::from_fn(|i| format!("m:block/log{}", if i / 2 == 1 { "_top" } else { "" }));
        let mut e = Entry::default();
        e.set(b::MODEL_TEXTURES, vec![abi::ModelTexture { name: "inside".into(), texture: "{source.side}_none | {source.top}".into() }]);
        e.set(abi::comp::item::BLOCK, "{source}".to_string());
        let [list, name] = [&e.values[0], &e.values[1]].map(|v| of_source(v.clone(), "m:log", &textures));
        let list: Vec<abi::ModelTexture> = abi::data::from_bytes(&list.bytes).unwrap();
        // No such texture: the next one.
        assert_eq!(list[0].texture, "m:block/log_top");
        assert_eq!(name.text.as_deref(), Some("m:log"));
    }

    #[test]
    fn shape_material_follows_source_edits_and_allows_overrides() {
        let block = |name| RawEntry::engine(abi::entry_kind::BLOCK, name);
        let edit = |name| RawEntry { mode: abi::entry_mode::EDIT, ..block(name) };
        let shape = |name: &'static str, suffix: &str| {
            block(name).set(
                b::SHAPES_OF,
                abi::ShapesOf { kind: name.trim_start_matches("m:").into(), sources: "#shape_source".into(), suffix: suffix.into() },
            )
        };
        let mut errors = Vec::new();
        let mod_name = |_: ModId| "m".into();
        let mut items = entries::fold("item", Vec::new(), &mod_name, &mut errors);
        let mut textures = Vec::new();
        let blocks = freeze(
            vec![
                block("m:wood").tag("wood").set(b::DENSITY, 1.0f32),
                edit("m:wood[]")
                    .set(abi::comp::HARDNESS, 3.0f32)
                    .set(b::TEXTURES, ["m:block/grain"; 6].map(str::to_string)),
                edit("#wood").tag("shape_source").set(b::DENSITY, 0.55f32),
                shape("m:first", "_first"),
                block("m:first/source/m/wood")
                    .set(b::SHAPES_OF, abi::ShapesOf { kind: "first".into(), sources: "m:wood".into(), suffix: "_first".into() })
                    .set(b::DENSITY, 0.6f32),
                shape("m:second", "_second")
                    .set(b::DENSITY, 0.7f32)
                    .set(b::TEXTURES, abi::FACE_NAMES.map(|face| format!("{{source.{face}}} m:block/overlay"))),
                edit("#first/*").set(abi::comp::HARDNESS, 2.0f32),
                edit("#wood")
                    .set(abi::comp::SPREAD_RESULTS, vec![abi::SpreadResult { kind: "m:moss".into(), result: "{source}_moss".into() }])
                    .set(b::LOOT_POOLS, vec![crate::loot::harvested("{source.mod}:{source.name}")]),
                edit("m:wood[]").set(b::ACTION_HOOKS, vec!["m:wood_hooks".to_string()]),
            ],
            &mut items,
            &[],
            &[],
            &|_| None,
            &mut |face| {
                textures.push(face.to_owned());
                textures.len() as u32
            },
            &mod_name,
            &mut errors,
        );
        assert!(errors.is_empty(), "{errors:?}");
        let wood = &blocks.block_defs[blocks.block_names["m:wood"] as usize];
        assert_eq!(blocks.action_hooks["m:wood_hooks"], [wood.first_state]);
        let raw = blocks.drops.iter().find(|e| e.name == wood.name).unwrap();
        let pools: Vec<abi::LootPool> = data::from_bytes(&raw.ops[0].value.bytes).unwrap();
        assert_eq!(pools[0].entries[0].item, "m:wood");
        let state = &blocks.block_values[blocks.block_names["m:wood"] as usize].1[0];
        let spread: Vec<abi::SpreadResult> = data::from_bytes(
            &state
                .iter()
                .find(|v| v.name == abi::comp::SPREAD_RESULTS)
                .unwrap()
                .bytes,
        )
        .unwrap();
        assert_eq!(spread[0].result, "m:wood_moss");
        for (name, density, hardness) in [("m:wood", 0.55f32, 3.0f32), ("m:wood_first", 0.6, 2.0), ("m:wood_second", 0.7, 3.0)] {
            let block = blocks.block_names[name] as usize;
            let (_, states) = &blocks.block_values[block];
            let values = Values(states[0].iter().map(Cow::Borrowed).collect());
            assert_eq!(values.get(b::DENSITY), Some(density), "{name}");
            assert_eq!(values.get(abi::comp::HARDNESS), Some(hardness), "{name}");
            let want = if name == "m:wood_second" { "m:block/grain m:block/overlay" } else { "m:block/grain" };
            for face in blocks.states[blocks.block_defs[block].first_state as usize].textures {
                assert_eq!(textures[(face - 1) as usize], want, "{name}");
            }
        }
    }
}
