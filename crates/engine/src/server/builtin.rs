//! The engine's own chat commands: name, usage (parsed and completed by `commands`) and handler
//! side by side, so a listed command always has one.

use glam::{DVec3, IVec3};
use weft_abi::{ItemStack, Who, damage_cause as damage, entry_kind as ek};

use super::Server;
use crate::commands::Args;
use crate::content::Content;
use crate::net::Shown;
use crate::ui::text::{Arg, Msg, Name};
use crate::world::GameMode;

/// What a handler gets besides the server.
pub struct Ctx<'a> {
    pub c: &'static Content,
    /// Index of the player who typed it.
    pub pi: usize,
    pub a: &'a Args,
    /// Where the player stands.
    pub here: DVec3,
    /// The player's dimension and entity.
    pub me: (u32, u64),
}

impl Ctx<'_> {
    /// Entities a `targets` argument selects, the player without it.
    fn targets(&self, s: &Server, key: &str) -> Vec<(u32, u64)> {
        match self.a.get(key) {
            Some(crate::commands::Value::Targets(sel)) => s.select(self.pi, sel, self.here),
            _ => vec![self.me],
        }
    }
}

fn block_at(a: &Args) -> Option<IVec3> {
    a.pos("pos").map(|p| p.floor().as_ivec3())
}

type Handler = fn(&mut Server, &Ctx) -> Vec<Msg>;

/// One reply line: `command.<key>` with its arguments.
fn say(key: &str, args: Vec<Arg>) -> Vec<Msg> {
    vec![Msg::new(&format!("command.{key}"), args)]
}

fn text(s: &str) -> Arg {
    Arg::Text(s.to_string())
}

fn int(v: impl TryInto<i64>) -> Arg {
    Arg::Int(v.try_into().unwrap_or(i64::MAX))
}

use weft_abi::permission as p;

/// Name, usage, what it does, the permission level it asks for.
pub const COMMANDS: &[(&str, &str, Handler, u32)] = &[
    ("worldspawn", "[pos:pos]", world_spawn, p::GAME_MASTER),
    ("spawnradius", "<radius:int>", spawn_radius, p::GAME_MASTER),
    ("spawnradious", "<radius:int>", spawn_radius, p::GAME_MASTER),
    ("help", "[command:word]", help, p::EVERYONE),
    ("tp", "<pos:pos> | <to:targets> | <who:targets> <pos:pos> | <who:targets> <to:targets>", tp, p::GAME_MASTER),
    ("dim", "<dim:dim> [who:targets]", dim, p::GAME_MASTER),
    ("give", "<who:targets> <item:item> [count:int] | <item:item> [count:int]", give, p::GAME_MASTER),
    ("time", "set <time:time> | add <ticks:int> | query", time, p::GAME_MASTER),
    ("summon", "<entity:entity> [pos:pos] [count:int]", summon, p::GAME_MASTER),
    ("clear", "item [filter:item] | item <who:targets> [filter:item] | entity [who:targets]", clear, p::GAME_MASTER),
    ("setblock", "<pos:pos> <block:block>", set_block, p::GAME_MASTER),
    ("insert", "<pos:pos> <item:item> [count:int]", insert, p::GAME_MASTER),
    ("block", "<pos:pos>", block, p::GAME_MASTER),
    ("gamemode", "<mode:word(#core:game_modes)> [who:targets]", game_mode, p::GAME_MASTER),
    ("heal", "[who:targets]", heal, p::GAME_MASTER),
    (
        "effect",
        "give <who:targets> <effect:word(#core:effects)> [seconds:int(infinite)] [level:int] | clear <who:targets> [effect:word(#core:effects)]",
        effect,
        p::GAME_MASTER,
    ),
    ("tick", "query | rate <tps:int> | freeze | unfreeze | step [ticks:int] | sprint <ticks:int>", tick, p::ADMIN),
    ("regions", "", regions, p::GAME_MASTER),
    ("seed", "", seed, p::GAME_MASTER),
    ("locate", "biome <biome_name:word(#core:biomes)> [radius:int] | structure <name:word> [radius:int]", locate, p::GAME_MASTER),
    ("weather", "vary | default | <weather:word(#core:weathers)> [ticks:int]", weather, p::GAME_MASTER),
    ("op", "<who:targets> [level:int]", op, p::ADMIN),
    ("deop", "<who:targets>", deop, p::ADMIN),
    ("rule", "[name:word(#core:rules)] [value:float]", rule, p::ADMIN),
    (
        "title",
        "<who:targets> title <text:text> | <who:targets> subtitle <text:text> | <who:targets> hint <text:text> | <who:targets> show <x:float> <y:float> <size:float> <text:text> | <who:targets> times <fade_in:float> <stay:float> <fade_out:float> | <who:targets> clear | <who:targets> reset",
        title,
        p::GAME_MASTER,
    ),
    ("say", "<text:text>", say_all, p::GAME_MASTER),
    ("msg", "<who:player> <text:text>", whisper, p::EVERYONE),
    ("tellraw", "<who:targets> <text:text>", tellraw, p::GAME_MASTER),
    (
        "structure",
        "save <name:word> <from:pos> <to:pos> | load <name:word> [pos:pos] [transform:int] | undo | locate <name:word> [radius:int]",
        structure,
        p::GAME_MASTER,
    ),
];

/// `/structure`: a box of the world saved to `structures/<name>.json` beside the saves, a
/// template or a saved file placed (turned by `transform`, `abi::transform`), the last placing
/// undone, the nearest start of a feature found.
fn structure(s: &mut Server, x: &Ctx) -> Vec<Msg> {
    let (c, a, dim) = (x.c, x.a, x.me.0);
    let name = a.text("name").unwrap_or("");
    if a.get("save").is_some() {
        let (Some(from), Some(to)) = (a.pos("from"), a.pos("to")) else { return Vec::new() };
        let (lo, hi) = (from.floor().as_ivec3().min(to.floor().as_ivec3()), from.floor().as_ivec3().max(to.floor().as_ivec3()));
        let Some(size) = super::dim::Dim::capture_size(lo, hi) else {
            return say("structure.bad", vec![text(name)]);
        };
        if name.is_empty() || name.contains(['/', '\\', '.', ':']) {
            return say("structure.bad", vec![text(name)]);
        }
        let Some(dir) = s.structures_dir() else { return say("structure.no_folder", Vec::new()) };
        let Some(parts) = s.dims[dim as usize]
            .region_at(lo)
            .and_then(|r| r.capture(0, c, lo, hi))
        else {
            return say("not_loaded", Vec::new());
        };
        let file = dir.join(format!("{name}.json"));
        let written = std::fs::create_dir_all(&dir).and_then(|_| std::fs::write(&file, crate::template::write_json(size, &parts)));
        return match written {
            Ok(()) => say("structure.saved", vec![text(name), int(parts.blocks.len())]),
            Err(e) => say("structure.not_saved", vec![text(&e.to_string())]),
        };
    }
    if a.get("load").is_some() {
        let at = a.pos("pos").unwrap_or(x.here).floor().as_ivec3();
        let t = crate::template::Transform::new(a.int("transform").unwrap_or(0).clamp(0, 7) as u32);
        let file_def;
        let def = match c.game.catalog.ids(ek::TEMPLATE).get(name) {
            Some(&t) => &c.templates[t as usize],
            None => {
                let Some(path) = s.structures_dir().map(|d| d.join(format!("{name}.json"))) else {
                    return say("structure.unknown", vec![text(name)]);
                };
                let parts = match crate::template::read_file(&path) {
                    Ok(p) => p,
                    Err(_) => return say("structure.unknown", vec![text(name)]),
                };
                let mut errors = Vec::new();
                file_def = crate::template::TemplateDef::from_parts(name, parts, |b| c.parse_state(b), &mut errors);
                for e in errors {
                    log::warn!("/structure load: {e}");
                }
                &file_def
            }
        };
        return match s.dims[dim as usize].region_at(at) {
            Some(r) => match r.place_template(0, c, def, at, t, None) {
                Some(_) => say("structure.placed", vec![text(name)]),
                None => say("not_loaded", Vec::new()),
            },
            None => say("not_loaded", Vec::new()),
        };
    }
    if a.get("undo").is_some() {
        let at = x.here.floor().as_ivec3();
        let Some(r) = s.dims[dim as usize].region_at(at) else { return say("not_loaded", Vec::new()) };
        return match r.last_placing() {
            Some(id) if r.unplace(0, c, id) => say("structure.undone", Vec::new()),
            _ => say("structure.nothing", Vec::new()),
        };
    }
    locate_structure(s, x, name)
}

fn locate(s: &mut Server, x: &Ctx) -> Vec<Msg> {
    let Some(name) = x.a.text("biome_name") else { return locate_structure(s, x, x.a.text("name").unwrap_or_default()) };
    let Some(biome) = x.c.game.catalog.find(ek::BIOME, name) else { return say("unknown_biome", vec![text(name)]) };
    let origin = x.here.floor().as_ivec3();
    let dim = x.me.0 as usize;
    let world = &mut s.dims[dim];
    let radius = x.a.int("radius").unwrap_or(4096).clamp(1, 1 << 14) as i32;
    let here = world
        .region_at(origin)
        .and_then(|r| r.space.cubes.get(&crate::world::cube_of(origin)))
        .map(|cube| u32::from(cube.biome((origin.x & 15) as usize, (origin.z & 15) as usize)));
    let found = if here == Some(biome) {
        Some(origin)
    } else {
        x.c.dims[dim]
            .terrain
            .as_ref()
            .and_then(|t| t.locate_biome(world.seed(), origin, biome, radius))
    };
    located(name, radius, found)
}

fn locate_structure(s: &Server, x: &Ctx, name: &str) -> Vec<Msg> {
    let radius = x.a.int("radius").unwrap_or(4096).clamp(1, 1 << 16) as i32;
    let dim = x.me.0;
    let seed = s.dims[dim as usize].seed();
    located(name, radius, crate::features::nearest(x.c, dim, seed, name, x.here.floor().as_ivec3(), radius))
}

fn located(name: &str, radius: i32, pos: Option<IVec3>) -> Vec<Msg> {
    match pos {
        Some(p) => {
            let coords = Msg::template(&format!("{{link:suggest:/tp {} {} {}}}[{}, {}, {}]{{/link}}", p.x, p.y, p.z, p.x, p.y, p.z));
            say("structure.found", vec![text(name), Arg::Msg(coords)])
        }
        None => say("structure.none", vec![text(name), int(radius)]),
    }
}

fn title(s: &mut Server, x: &Ctx) -> Vec<Msg> {
    use weft_abi::show_place as place;
    let a = x.a;
    let players: Vec<usize> = x
        .targets(s, "who")
        .iter()
        .filter_map(|t| s.player_index(t.1))
        .collect();
    let text = a.text("text").unwrap_or("");
    let shown = |p: u32| Shown::new(p, Msg::template(text));
    let to_all = |s: &mut Server, shown: Shown| {
        for &pi in &players {
            let times = s.players[pi].title_times;
            let timed = if shown.place == place::FREE || shown.place == place::HINT { None } else { times };
            let one = Shown { times: timed.unwrap_or(shown.times), ..shown.clone() };
            s.show(Who::Player(s.players[pi].entity), one);
        }
    };
    if a.get("times").is_some() {
        let t = [a.float("fade_in").unwrap_or(0.0), a.float("stay").unwrap_or(0.0), a.float("fade_out").unwrap_or(0.0)];
        for &pi in &players {
            s.players[pi].title_times = Some(t.map(|v| v.max(0.0) as f32));
        }
    } else if a.get("reset").is_some() {
        for &pi in &players {
            s.players[pi].title_times = None;
        }
    } else if a.get("clear").is_some() {
        let empty = Msg::new("", vec![]);
        for p in [place::TITLE, place::SUBTITLE] {
            to_all(s, Shown::new(p, empty.clone()));
        }
    } else if a.get("show").is_some() {
        let at = [a.float("x").unwrap_or(0.5) as f32, a.float("y").unwrap_or(0.5) as f32];
        let scale = a.float("size").unwrap_or(1.0) as f32;
        to_all(s, Shown { at: Some(at), scale, ..shown(place::FREE) });
    } else {
        let named = [("subtitle", place::SUBTITLE), ("hint", place::HINT), ("title", place::TITLE)];
        for (_, p) in named.into_iter().filter(|(name, _)| a.get(name).is_some()) {
            to_all(s, shown(p));
        }
    }
    say("title.done", vec![int(players.len())])
}

fn say_all(s: &mut Server, x: &Ctx) -> Vec<Msg> {
    let name = s.players[x.pi].identity.name.clone();
    let line = Msg::new("chat.say", vec![Arg::Text(name), text(x.a.text("text").unwrap_or(""))]);
    s.show(Who::All, Shown::chat(line));
    Vec::new()
}

fn whisper(s: &mut Server, x: &Ctx) -> Vec<Msg> {
    let said = text(x.a.text("text").unwrap_or(""));
    let to = x.a.text("who").unwrap_or("");
    let Some(target) = s
        .players
        .iter()
        .find(|p| p.identity.name == to)
        .map(|p| p.entity)
    else {
        return Vec::new();
    };
    let name = s.players[x.pi].identity.name.clone();
    let heard = Msg::new("chat.whisper", vec![Arg::Text(name), said.clone()]);
    s.show(Who::Player(target), Shown { from: Shown::PLAYER, ..Shown::chat(heard) });
    vec![Msg::new("chat.whisper_to", vec![text(to), said])]
}

fn tellraw(s: &mut Server, x: &Ctx) -> Vec<Msg> {
    let line = Msg::template(x.a.text("text").unwrap_or(""));
    for (_, id) in x.targets(s, "who") {
        s.show(Who::Player(id), Shown::chat(line.clone()));
    }
    Vec::new()
}

fn help(s: &mut Server, x: &Ctx) -> Vec<Msg> {
    let (c, a) = (x.c, x.a);
    match a.text("command") {
        Some(n) => c
            .commands
            .iter()
            .find(|d| d.name == n)
            .map_or_else(|| say("unknown", vec![text(n)]), |d| say("usage_line", vec![text(&d.name), text(&d.usage)])),
        None => c
            .commands
            .iter()
            .filter(|d| d.level <= s.permission_of(x.pi))
            .flat_map(|d| say("usage_line", vec![text(&d.name), text(&short_usage(&d.usage))]))
            .collect(),
    }
}

/// A command's usage for the list of them: a line. `/help <command>` has it all.
fn short_usage(usage: &str) -> String {
    const ROOM: usize = 80;
    let mut out = String::new();
    for alt in usage.split(" | ") {
        if !out.is_empty() && out.len() + alt.len() + 3 > ROOM {
            out.push_str(" | ...");
            break;
        }
        if !out.is_empty() {
            out.push_str(" | ");
        }
        out.push_str(alt);
    }
    out
}

fn seed(s: &mut Server, x: &Ctx) -> Vec<Msg> {
    say("seed.done", vec![text(&crate::saves::shown_seed(s.dims[x.me.0 as usize].seed()))])
}

fn tp(s: &mut Server, x: &Ctx) -> Vec<Msg> {
    let (c, a, pi, here, me) = (x.c, x.a, x.pi, x.here, x.me);
    let who = x.targets(s, "who");
    let dest = match (a.pos("pos"), a.get("to")) {
        (Some(p), _) => Some((me.0, p)),
        (None, Some(crate::commands::Value::Targets(sel))) => s
            .select(pi, sel, here)
            .first()
            .and_then(|&(d, id)| s.position_of(d, id).map(|p| (d, p))),
        _ => None,
    };
    let Some((to_dim, pos)) = dest else { return say("tp.nowhere", Vec::new()) };
    for &(d, id) in &who {
        s.teleport(c, d, id, to_dim, pos);
    }
    say("tp.done", vec![int(who.len()), Arg::Float(pos.x, 1), Arg::Float(pos.y, 1), Arg::Float(pos.z, 1)])
}

fn dim(s: &mut Server, x: &Ctx) -> Vec<Msg> {
    let (c, a) = (x.c, x.a);
    let d = a.id("dim").unwrap_or(0);
    let spawn = s.dims[d as usize].spawn_point(c);
    let who = x.targets(s, "who");
    for &(from, id) in &who {
        s.teleport(c, from, id, d, spawn);
    }
    say("dim.done", vec![text(a.text("dim").unwrap_or_default())])
}

fn give(s: &mut Server, x: &Ctx) -> Vec<Msg> {
    let (c, a) = (x.c, x.a);
    let count = a.int("count").unwrap_or(1).clamp(1, 1 << 20) as u32;
    let item = a.id("item").unwrap_or(0);
    let mut given = 0;
    for (d, id) in x.targets(s, "who") {
        if let Some(r) = s.dims[d as usize].entity_region(id) {
            given += count
                - r.entities
                    .insert_item(c, id, ItemStack::new(item, count))
                    .count;
        }
    }
    say("give.done", vec![int(given), Arg::Name(Name::Item(item))])
}

fn world_spawn(s: &mut Server, x: &Ctx) -> Vec<Msg> {
    if x.me.0 != x.c.spawn_dim {
        return say("worldspawn.dimension", Vec::new());
    }
    let pos = block_at(x.a).unwrap_or_else(|| x.here.floor().as_ivec3());
    s.dims[x.c.spawn_dim as usize].world_spawn = Some(pos.to_array());
    say("worldspawn.done", vec![int(pos.x), int(pos.y), int(pos.z)])
}

fn spawn_radius(s: &mut Server, x: &Ctx) -> Vec<Msg> {
    let r = x.a.int("radius").unwrap_or_default().clamp(0, 32767) as u32;
    s.dims[x.c.spawn_dim as usize].spawn_radius = r;
    say("spawnradius.done", vec![int(r)])
}

fn time(s: &mut Server, x: &Ctx) -> Vec<Msg> {
    let (c, a, me) = (x.c, x.a, x.me);
    let d = &mut s.dims[me.0 as usize];
    let day_length = c.dims[d.id as usize].day_length;
    let len = day_length.max(1) as u64;
    let day = d.day_time();
    if a.get("query").is_some() {
        return say("time.query", vec![int(day % len), int(day / len), int(d.time)]);
    }
    if day_length == 0 {
        return say("time.fixed", Vec::new());
    }
    let now = match (a.int("time"), a.int("ticks")) {
        (Some(t), _) => day - day % len + t.max(0) as u64,
        (None, Some(add)) => day.saturating_add_signed(add),
        _ => day,
    };
    d.set_day_time(now);
    say("time.set", vec![int(now % len)])
}

fn summon(s: &mut Server, x: &Ctx) -> Vec<Msg> {
    let (c, a, here, me) = (x.c, x.a, x.here, x.me);
    let count = a.int("count").unwrap_or(1).clamp(1, 100_000);
    let pos = a.pos("pos").unwrap_or(here);
    let (kind, kname) = (a.id("entity").unwrap_or(0), a.text("entity").unwrap_or_default().to_string());
    let r = s.dims[me.0 as usize].ensure_region(c, pos);
    for _ in 0..count {
        r.spawn_by(0, c, kind, pos, weft_abi::spawn_cause::COMMAND, |_| {});
    }
    say("summon.done", vec![int(count), text(&kname)])
}

fn clear(s: &mut Server, x: &Ctx) -> Vec<Msg> {
    let c = x.c;
    let who = x.targets(s, "who");
    if x.a.get("entity").is_some() {
        for &(d, id) in &who {
            if let Some(r) = s.dims[d as usize].entity_region(id) {
                r.damage(0, c, id, &weft_abi::Damage::new(f32::MAX, damage::VOID));
            }
        }
        return say("clear.killed", vec![int(who.len())]);
    }
    let filter = x.a.id("filter");
    let mut total: u64 = 0;
    for (d, id) in who {
        let Some(r) = s.dims[d as usize].entity_region(id) else { continue };
        let slots = r.entities.inventories.get(&id).map_or(0, Vec::len) as u32;
        for slot in 0..slots {
            let stack = r.entities.inventory_slot(id, slot);
            if stack.is_empty() || filter.is_some_and(|item| item != stack.item) {
                continue;
            }
            total += u64::from(stack.count);
            r.entities.set_slot(id, slot, ItemStack::EMPTY);
        }
    }
    say("clear.done", vec![int(total)])
}

fn set_block(s: &mut Server, x: &Ctx) -> Vec<Msg> {
    let (c, a, dim) = (x.c, x.a, x.me.0);
    let (Some(p), Some(state)) = (block_at(a), a.id("block")) else { return Vec::new() };
    if !c.dims[dim as usize].editable {
        return say("locked", vec![text(&c.dims[dim as usize].name)]);
    }
    match s.dims[dim as usize].region_at(p) {
        Some(r) => {
            r.set(0, c, p, state);
            say("setblock.done", vec![Arg::Name(Name::Block(state))])
        }
        None => say("not_loaded", Vec::new()),
    }
}

fn insert(s: &mut Server, x: &Ctx) -> Vec<Msg> {
    let (c, a, dim) = (x.c, x.a, x.me.0);
    let (Some(p), Some(item)) = (block_at(a), a.id("item")) else { return Vec::new() };
    let count = a.int("count").unwrap_or(1).clamp(1, 1 << 20) as u32;
    match s.dims[dim as usize].region_at(p) {
        Some(r) => match r.anchored(0, p) {
            Some(owner) => {
                use super::holder::{self, At, Inv};
                let left = holder::insert(r, c, Inv::own(At::Block(owner)), ItemStack::new(item, count));
                say("insert.done", vec![int(count - left.count), Arg::Name(Name::Item(item))])
            }
            None => say("insert.no_entity", Vec::new()),
        },
        None => say("not_loaded", Vec::new()),
    }
}

fn block(s: &mut Server, x: &Ctx) -> Vec<Msg> {
    let (c, a, dim) = (x.c, x.a, x.me.0);
    let Some(p) = block_at(a) else { return Vec::new() };
    let d = &s.dims[dim as usize];
    let dim_name = text(&c.dims[d.id as usize].name);
    match d.get(p) {
        Some(state) => say("block.done", vec![text(&c.state_name(state)), dim_name]),
        None => say("block.unloaded", vec![dim_name]),
    }
}

fn game_mode(s: &mut Server, x: &Ctx) -> Vec<Msg> {
    let a = x.a;
    let named = a.text("mode").unwrap_or("");
    let Some(mode) = GameMode::parse(named) else {
        return say("gamemode.unknown", vec![text(named)]);
    };
    let who: Vec<usize> = x
        .targets(s, "who")
        .iter()
        .filter_map(|t| s.player_index(t.1))
        .collect();
    for &p in &who {
        s.set_mode(p, mode);
    }
    say("gamemode.done", vec![Arg::Key(format!("gamemode.{}", mode.name())), int(who.len())])
}

fn weather(s: &mut Server, x: &Ctx) -> Vec<Msg> {
    let d = &mut s.dims[x.me.0 as usize];
    if !x.c.dims[d.id as usize].has_weather() {
        return say("weather.none", Vec::new());
    }
    if x.a.get("vary").is_some() || x.a.get("default").is_some() {
        d.set_weather(None, 0);
        return say("weather.done", Vec::new());
    }
    let named = x.a.text("weather").unwrap_or("clear");
    let names = x.c.game.catalog.ids(ek::WEATHER);
    let Some(&w) = names
        .get(named)
        .or_else(|| names.get(&format!("core:{named}")))
    else {
        return say("weather.unknown", vec![text(named)]);
    };
    let ticks = x.a.int("ticks").map_or(u64::MAX, |t| t.max(1) as u64);
    d.set_weather(Some(w as u16), ticks);
    say("weather.done", Vec::new())
}

/// `/op`: nobody gives out more than it has itself.
fn set_level(s: &mut Server, x: &Ctx, level: u32) -> Vec<Msg> {
    let own = s.permission_of(x.pi);
    if level > own {
        return say("op.too_high", vec![int(own)]);
    }
    let mut lines = Vec::new();
    for (_, id) in x.targets(s, "who") {
        if let Some(pi) = s.players.iter().position(|p| p.joined && p.entity == id) {
            s.set_permission(pi, level);
            lines.extend(say("op.done", vec![text(&s.players[pi].identity.name), int(level)]));
        }
    }
    lines
}

fn op(s: &mut Server, x: &Ctx) -> Vec<Msg> {
    let level =
        x.a.int("level")
            .map_or(weft_abi::permission::OWNER, |l| l.clamp(0, weft_abi::permission::OWNER as i64) as u32);
    set_level(s, x, level)
}

fn deop(s: &mut Server, x: &Ctx) -> Vec<Msg> {
    set_level(s, x, weft_abi::permission::EVERYONE)
}

fn heal(s: &mut Server, x: &Ctx) -> Vec<Msg> {
    let c = x.c;
    for (d, id) in x.targets(s, "who") {
        if let Some(r) = s.dims[d as usize].entity_region(id) {
            let max = r.max_health(0, c, id);
            if let Some(e) = r.entities.get_mut(id) {
                if e.alive() {
                    e.health = max;
                }
            }
        }
    }
    say("heal.done", Vec::new())
}

/// `/effect give`: an effect for 30 seconds (or `infinite`) at level 1 unless said; `/effect clear`: all of them,
/// or the one named. Short names do when only one mod has that effect.
fn effect(s: &mut Server, x: &Ctx) -> Vec<Msg> {
    let c = x.c;
    let named = x.a.text("effect");
    let names = c.game.catalog.ids(ek::ENTITY_EFFECT);
    let found = named.map(|n| {
        names.get(n).copied().or_else(|| {
            let mut short = names
                .iter()
                .filter(|(k, _)| k.rsplit(':').next() == Some(n));
            match (short.next(), short.next()) {
                (Some((_, &id)), None) => Some(id),
                _ => None,
            }
        })
    });
    if let (Some(n), Some(None)) = (named, found) {
        return say("effect.unknown", vec![text(n)]);
    }
    let one = found.flatten();
    let give = x.a.get("give").is_some();
    // A day of seconds and level 255 at most, as vanilla's amplifier.
    let ticks = match x.a.text("seconds") {
        Some(_) => weft_abi::INFINITE_TICKS,
        None => x.a.int("seconds").map_or(30, |t| t.clamp(0, 1_000_000)) as u32 * crate::world::TPS,
    };
    let level = x.a.int("level").map_or(1, |l| l.clamp(1, 255)) as u32;
    let comp = c.game.fields.effect;
    for (d, id) in x.targets(s, "who") {
        let Some(r) = s.dims[d as usize].entity_region(id) else { continue };
        match (give, one) {
            (true, Some(e)) => r.give_effect(0, c, id, e, level, ticks),
            (false, _) => {
                let on: Vec<u32> = crate::world::effects_on(r.entities.comps.get(&(id, comp)).map(|b| &b[..]), r.time)
                    .map(|f| f.id)
                    .filter(|&f| one.is_none_or(|o| o == f))
                    .collect();
                for e in on {
                    r.give_effect(0, c, id, e, 1, 0);
                }
            }
            _ => {}
        }
    }
    say(if give { "effect.given" } else { "effect.cleared" }, Vec::new())
}

/// Vanilla's `/tick`: the world's speed, frozen with steps, or a sprint through many ticks as fast
/// as they run (for tests that need hours of world time).
fn tick(s: &mut Server, x: &Ctx) -> Vec<Msg> {
    let a = x.a;
    if let Some(tps) = a.int("tps") {
        s.tick_rate = tps.clamp(1, 1000) as u32;
        return say("tick.rate", vec![int(s.tick_rate)]);
    }
    if a.get("freeze").is_some() {
        s.frozen = true;
        return say("tick.frozen", Vec::new());
    }
    if a.get("unfreeze").is_some() {
        (s.frozen, s.steps) = (false, 0);
        return say("tick.runs", Vec::new());
    }
    if a.get("step").is_some() {
        if !s.frozen {
            return say("tick.not_frozen", Vec::new());
        }
        let n = a.int("ticks").unwrap_or(1).clamp(1, 1 << 20) as u32;
        s.steps += n;
        return say("tick.stepping", vec![int(n)]);
    }
    if a.get("sprint").is_some() {
        let n = a.int("ticks").unwrap_or(1).clamp(1, 1 << 24) as u32;
        s.sprint = Some((n, n, std::time::Instant::now()));
        return say("tick.sprinting", vec![int(n)]);
    }
    say(if s.frozen { "tick.query_frozen" } else { "tick.rate" }, vec![int(s.tick_rate)])
}

fn regions(s: &mut Server, x: &Ctx) -> Vec<Msg> {
    let c = x.c;
    let parts: Vec<String> = s
        .dims
        .iter()
        .filter(|d| !d.regions.is_empty())
        .map(|d| {
            let sizes: Vec<String> = d
                .regions
                .iter()
                .map(|r| format!("{}/{}", r.space.cubes.len(), r.entities.list.len()))
                .collect();
            format!("{}: {} ({})", c.dims[d.id as usize].name, d.regions.len(), sizes.join(" "))
        })
        .collect();
    say("regions.done", vec![text(&parts.join(", "))])
}

/// The world's settings (`config_scope::WORLD`), like vanilla's game rules.
fn rule(_s: &mut Server, x: &Ctx) -> Vec<Msg> {
    let (c, a) = (x.c, x.a);
    let rules: Vec<(u32, &crate::config::ConfigDef)> = c
        .game
        .configs
        .iter()
        .enumerate()
        .filter(|(_, d)| d.scope == weft_abi::config_scope::WORLD)
        .map(|(i, d)| (i as u32, d))
        .collect();
    let value = |id: u32, d: &crate::config::ConfigDef| say("rule.value", vec![text(&d.name), text(&d.show(crate::config::get(id)))]);
    let Some(name) = a.text("name") else {
        return rules.iter().flat_map(|&(id, d)| value(id, d)).collect();
    };
    let Some(&(id, d)) = rules
        .iter()
        .find(|r| r.1.name == name || r.1.name.rsplit(':').next() == Some(name))
    else {
        return say("rule.unknown", vec![text(name)]);
    };
    if let Some(v) = a.float("value") {
        // A world made with its rules locked keeps them.
        if crate::config::get(c.game.rules_locked) != 0.0 {
            return say("rule.locked", Vec::new());
        }
        crate::config::set(id, v);
    }
    value(id, d)
}
