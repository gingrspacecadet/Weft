//! In-game overlay: crosshair, hotbar, debug lines, chat, and HUD parts registered by mods.
//! Rebuilt only when what it shows changes; mod parts update through their bindings.

use weft_abi::ItemStack;
use weft_abi::entry_kind as ek;

use crate::app::Ctx;
use crate::client::modui::{self, TAG_ENTITY, TAG_SLOT};
use crate::client::textures::GameTextures;
use crate::client::{Client, DragPreview};
use crate::content::content;
use crate::ui::lang::Lang;
use crate::ui::look::Look;
use crate::ui::render::UiRenderer;
use crate::ui::text::{self, Arg};
use crate::ui::{Align, Justify, Kind, Rect, Style, Ui};

pub const TAG_HOTBAR: u32 = 1;

/// One element of the HUD: everything drawn over the world is one, the engine's and mods', and
/// goes through the same placing, so a player can arrange all of it (`hud_editor`).
#[derive(Clone, Copy)]
enum Part {
    Hotbar,
    Effects,
    HeldName,
    HelmKeys,
    Crosshair,
    PlacementMode,
    PlayerList,
    Chat,
    /// Text in `PLACES[i]`.
    Place(usize),
    /// `DEBUG_GROUPS[i]`.
    DebugGroup(usize),
    /// `mod_debug_groups()[i]`.
    DebugMod(usize),
    DebugHelp,
    Mod(weft_abi::ModId, weft_abi::Callback),
    /// `touch::buttons()[i]`.
    Touch(usize),
    /// Where a finger steers from (`touch::STICK`).
    Stick,
}
pub const TAG_CROSSHAIR: u32 = 2;
/// A status effect's icon in its frame (`data` the effect), fading its last ten seconds.
pub const TAG_EFFECT: u32 = 3;
const TAG_EDIT_GRID: u32 = 4;
const TAG_OFFHAND: u32 = 5;
const TAG_PLAYER_FACE: u32 = 6;
const TAG_PLAYER_SIGNAL: u32 = 7;

/// The status effects the local player has now, beneficial ones first: effect, level, ticks left
/// (`u64::MAX` for good).
pub fn shown_effects(client: &Client) -> Vec<(u32, u32, u64)> {
    let c = content();
    let now = client.ticks();
    let mut v: Vec<(u32, u32, u64)> = client
        .me
        .effects
        .iter()
        .filter(|f| {
            f.until > now
                && c.game
                    .entity_effects
                    .get(f.id as usize)
                    .is_some_and(|d| d.shown())
        })
        .map(|f| (f.id, f.level, if f.until == crate::world::FOREVER { u64::MAX } else { f.until - now }))
        .collect();
    v.sort_by_key(|f| (c.game.entity_effects[f.0 as usize].kind == crate::registry::effect_kind::HARMFUL, f.0));
    v
}

/// Effect `effect`'s icon in its frame, 24 GUI pixels square.
pub fn effect_icon(ui: &mut Ui, effect: u32) -> crate::ui::NodeId {
    let n = ui.add(Kind::Custom { tag: TAG_EFFECT, data: effect as u64 }, Style::default().size(24.0, 24.0));
    ui.nodes[n].icon = content()
        .game
        .entity_effects
        .get(effect as usize)
        .map(|d| d.icon.clone());
    n
}

/// `effect.base.speed II`: its name in lang and its level past the first in roman numerals.
pub fn effect_name(lang: &Lang, effect: u32, level: u32) -> Vec<text::Span> {
    let c = content();
    let name = c
        .game
        .entity_effects
        .get(effect as usize)
        .map_or("", |d| d.name.as_str());
    let key = format!("effect.{}", name.replace(':', "."));
    let roman = ["", "", " II", " III", " IV", " V", " VI", " VII", " VIII", " IX", " X"];
    let level = roman
        .get(level as usize)
        .map_or_else(|| format!(" {level}"), |s| s.to_string());
    text::rich(&format!("{}{level}", text::escape(lang.get(&key))), lang, None)
}

/// Ticks as `m:ss`, `**:**` past 99:59 and `∞` for good (`INFINITE_TICKS` and up) as vanilla's.
pub fn effect_time(ticks: u64) -> text::Arg {
    let secs = ticks / crate::world::TPS as u64;
    if ticks >= weft_abi::INFINITE_TICKS as u64 {
        Arg::Key("effect.infinite".into())
    } else if secs > 99 * 60 + 59 {
        Arg::Text("**:**".into())
    } else {
        Arg::Text(format!("{}:{:02}", secs / 60, secs % 60))
    }
}

/// A player's say on one element (`config/hud.txt`): its place in an anchor's flow or a free spot,
/// and whether it shows.
#[derive(Clone, Default)]
pub struct Placement {
    flow: Option<(String, i32)>,
    /// `[ax, ay, x, y]`: this point of the element (fractions of its size) lies at the same point
    /// of the window, moved by (x, y) GUI pixels.
    at: Option<[f32; 4]>,
    hidden: bool,
}

impl Placement {
    /// `base:food = top_right 2`, `core:hotbar = at 0.5 1 0 -4`, either or neither followed by
    /// `hidden`.
    fn parse(value: &str) -> Placement {
        let mut words: Vec<&str> = value.split_whitespace().collect();
        let hidden = words.last() == Some(&"hidden");
        if hidden {
            words.pop();
        }
        let mut p = Placement { hidden, ..Default::default() };
        match words.as_slice() {
            ["at", rest @ ..] => {
                let n: Vec<f32> = rest.iter().filter_map(|v| v.parse().ok()).collect();
                if let [ax, ay, x, y] = n[..] {
                    p.at = Some([ax, ay, x, y]);
                }
            }
            [anchor, rest @ ..] => p.flow = Some((anchor.to_string(), rest.first().and_then(|o| o.parse().ok()).unwrap_or(0))),
            [] => {}
        }
        p
    }

    fn value(&self) -> String {
        let place = match (&self.at, &self.flow) {
            (Some([ax, ay, x, y]), _) => format!("at {ax} {ay} {x} {y}"),
            (None, Some((anchor, order))) => format!("{anchor} {order}"),
            (None, None) => String::new(),
        };
        if self.hidden { format!("{place} hidden").trim().to_string() } else { place }
    }
}

/// What the HUD editor wants shown, while it is open.
#[derive(Clone, Default, PartialEq)]
pub struct Edit {
    pub selected: Option<String>,
    pub grid: bool,
}

/// When a line of the F3 overlay shows.
#[derive(Clone, Copy, Default, PartialEq, Eq)]
pub enum LineState {
    #[default]
    WithF3,
    Always,
    Never,
}

impl LineState {
    pub fn next(self) -> LineState {
        match self {
            LineState::WithF3 => LineState::Always,
            LineState::Always => LineState::Never,
            LineState::Never => LineState::WithF3,
        }
    }

    /// Its name on the debug options screen.
    pub fn key(self) -> &'static str {
        match self {
            LineState::WithF3 => "hud.options.with_debug",
            LineState::Always => "hud.options.always",
            LineState::Never => "hud.options.never",
        }
    }
}

const DEBUG_LINES: &str = "core:debug_lines";

/// The lines not at their default (`core:debug_lines`: `fps=always,cube=never`).
pub fn debug_lines() -> rustc_hash::FxHashMap<String, LineState> {
    let text = crate::config::by_name(DEBUG_LINES).map_or(String::new(), crate::config::text);
    text.split(',')
        .filter_map(|e| {
            let (id, state) = e.split_once('=')?;
            Some((
                id.to_string(),
                match state {
                    "always" => LineState::Always,
                    "never" => LineState::Never,
                    _ => return None,
                },
            ))
        })
        .collect()
}

pub fn set_debug_line(id: &str, state: LineState) {
    let mut lines = debug_lines();
    lines.remove(id);
    if state != LineState::WithF3 {
        lines.insert(id.to_string(), state);
    }
    let mut parts: Vec<String> = lines
        .iter()
        .map(|(id, s)| format!("{id}={}", if *s == LineState::Always { "always" } else { "never" }))
        .collect();
    parts.sort();
    if let Some(cfg) = crate::config::by_name(DEBUG_LINES) {
        crate::config::set_text(cfg, &parts.join(","));
    }
}

pub fn reset_debug_lines() {
    if let Some(cfg) = crate::config::by_name(DEBUG_LINES) {
        crate::config::set_text(cfg, "");
    }
}

/// A line's id: its translation key without the common part.
pub fn line_id(key: &str) -> &str {
    if key.is_empty() { "mods" } else { key.strip_prefix("hud.debug.").unwrap_or(key) }
}

/// What the editor calls element `name`: `hud.element.<ns>.<name>`, else the name itself.
pub fn element_title(lang: &Lang, name: &str) -> Vec<text::Span> {
    if let Some(action) = crate::touch::action_of(name) {
        return text::Msg::new("hud.element.touch", vec![crate::touch::action_name(action)]).spans(lang, None);
    }
    let key = text::lang_key("hud.element", name);
    if let Some(m) = mod_debug_groups().iter().find(|m| m.3 == name) {
        return text::rich(lang.get(m.0), lang, None);
    }
    if lang.has(&key) { text::rich(lang.get(&key), lang, None) } else { text::plain(name) }
}

/// One element of this build: where it goes and what draws it.
struct Placed {
    name: String,
    anchor: String,
    order: i32,
    part: Part,
    at: Option<[f32; 4]>,
    hidden: bool,
}

#[derive(Default)]
pub struct Hud {
    pub ui: Ui,
    revisions: Vec<u64>,
    key: Option<(bool, usize, [u32; 3], (bool, u64), bool, u32, u8, (i32, i32), (u32, u32, u8, bool), u64, (bool, [i32; 2], u64))>,
    helm_held: u64,
    by_face_placement: bool,
    /// Player overrides from `config/hud.txt` by element name.
    layout: rustc_hash::FxHashMap<String, Placement>,
    file: std::path::PathBuf,
    edit: Option<Edit>,
    /// The elements of the current tree.
    names: Vec<String>,
    /// Where the joystick's knob is from its middle (`touch::Touches::knob`).
    pub knob: glam::Vec2,
}

impl Hud {
    /// Reads the player's arrangement. An automated run keeps its own beside it, so that what a
    /// test sees never depends on it.
    pub fn load_layout(&mut self, run_dir: &std::path::Path) {
        let dir = if crate::config::automated() { run_dir.join("test-config") } else { crate::paths::config(run_dir) };
        self.file = dir.join("hud.txt");
        self.layout.clear();
        let src = std::fs::read_to_string(&self.file).unwrap_or_default();
        for (_, name, v) in crate::kv::pairs(&src) {
            self.layout.insert(name.to_string(), Placement::parse(v));
        }
        self.key = None;
    }

    /// Writes the arrangement back.
    pub fn save(&self) {
        let mut lines: Vec<String> = self
            .layout
            .iter()
            .map(|(name, p)| (name, p.value()))
            .filter(|(_, v)| !v.is_empty())
            .map(|(name, v)| format!("{name} = {v}\n"))
            .collect();
        lines.sort();
        let _ = self.file.parent().map(std::fs::create_dir_all);
        if let Err(e) = std::fs::write(&self.file, lines.concat()) {
            log::error!("saving {}: {e}", self.file.display());
        }
    }

    pub fn invalidate(&mut self) {
        self.key = None;
    }

    pub fn editing(&self) -> bool {
        self.edit.is_some()
    }

    pub fn set_edit(&mut self, edit: Option<Edit>) {
        if self.edit != edit {
            self.edit = edit;
            self.key = None;
        }
    }

    pub(crate) fn element_node(&self, name: &str) -> Option<crate::ui::NodeId> {
        self.ui.find(&format!("hud:{name}"))
    }

    /// Apply the player list's occlusion after layout so custom HUD positions are honored.
    pub fn hide_covered_elements(&mut self) {
        if self.editing() {
            return;
        }
        let list = self.element_node("core:player_list");
        let cover = list
            .and_then(|id| self.ui.nodes[id].children.first())
            .map(|&id| self.ui.nodes[id].rect);
        for name in &self.names {
            if let Some(id) = self.element_node(name) {
                self.ui.nodes[id].hidden = Some(id) != list
                    && cover.is_some_and(|cover| {
                        let overlap = self.ui.nodes[id].rect.intersect(cover);
                        overlap.w > 0.0 && overlap.h > 0.0
                    });
            }
        }
    }

    pub fn element_rect(&self, name: &str) -> Option<Rect> {
        self.element_node(name).map(|n| self.ui.nodes[n].rect)
    }

    /// The smallest element under a point, so one lying inside another can be reached.
    pub fn element_at(&self, p: glam::Vec2) -> Option<String> {
        let area = |r: &Rect| r.w * r.h;
        self.names
            .iter()
            .filter_map(|n| {
                self.element_rect(n)
                    .filter(|r| r.contains(p))
                    .map(|r| (n, r))
            })
            .min_by(|a, b| area(&a.1).total_cmp(&area(&b.1)))
            .map(|f| f.0.clone())
    }

    pub fn place(&mut self, name: &str, at: [f32; 4]) {
        self.layout.entry(name.to_string()).or_default().at = Some(at);
        self.key = None;
    }

    pub fn toggle_hidden(&mut self, name: &str) {
        let p = self.layout.entry(name.to_string()).or_default();
        p.hidden = !p.hidden;
        self.key = None;
        self.save();
    }

    /// Back to where its mod or the engine put it.
    pub fn reset(&mut self, name: &str) {
        self.layout.remove(name);
        self.key = None;
        self.save();
    }

    pub fn reset_all(&mut self) {
        self.layout.clear();
        self.key = None;
        self.save();
    }

    /// Returns true if the tree was rebuilt.
    /// `chat_open`: the chat screen shows the messages itself.
    /// `groups`: bit per `DEBUG_GROUPS` entry shown with the debug overlay.
    pub fn update(
        &mut self,
        client: Option<&Client>,
        debug: bool,
        groups: u32,
        chat_open: bool,
        lang: &Lang,
        input: &crate::input::Input,
    ) -> bool {
        let huds = &content().game.huds;
        self.revisions.resize(huds.len(), 0);
        if client.is_some() {
            let mut view = modui::ClientView::new(client);
            for (h, previous) in huds.iter().zip(&mut self.revisions) {
                if let Some((owner, cb)) = h.rebuild {
                    let mut args = weft_abi::UiRevisionArgs { client: view.raw(), revision: 0 };
                    crate::host::invoke(owner, cb, &mut args);
                    if *previous != args.revision {
                        *previous = args.revision;
                        self.key = None;
                    }
                }
            }
        }
        let now = std::time::Instant::now();
        let chat_client = client.filter(|_| !chat_open);
        let chat_visible = chat_client.map_or(0, |client| {
            client
                .chat
                .iter()
                .filter(|(s, t)| s.alpha(now.duration_since(*t).as_secs_f32()) > 0.0)
                .count()
        });
        // The held item's name shows for two seconds after a change, fading for the last half.
        let (held, since) = client.map_or((ItemStack::default(), now), |cl| cl.held_name);
        let blocked = client.is_some_and(|cl| cl.blocked_hand_slot(cl.selected));
        let fade = if blocked {
            16
        } else if held.is_empty() {
            0
        } else {
            ((2.0 - since.elapsed().as_secs_f32()) / 0.5 * 16.0).clamp(0.0, 16.0) as u8
        };
        // Text on the screen: what is up now, with how far it faded, in 16 steps like the held
        // name's. Rounded up: step 0 has to mean gone, or the last rebuild leaves it there faint.
        let up = |place: Option<usize>| -> Vec<(&crate::net::Shown, f32)> {
            client
                .into_iter()
                .flat_map(|cl| &cl.shown)
                .filter(|(s, _)| place.map_or(s.at.is_some(), |p| s.place as usize == p && s.at.is_none()))
                .map(|(s, t)| (s, s.alpha(now.duration_since(*t).as_secs_f32())))
                .filter(|(_, alpha)| *alpha > 0.0)
                .collect()
        };
        let shown_steps = client
            .into_iter()
            .flat_map(|cl| cl.chat.iter().chain(&cl.shown))
            .fold(client.map_or(0, |cl| cl.shown_changes as u64), |h, (s, t)| {
                h.wrapping_mul(17)
                    .wrapping_add((s.alpha(now.duration_since(*t).as_secs_f32()) * 16.0).ceil() as u64)
            });
        // Free elements are placed from the window's size; narrow screens stack the debug panels.
        let size = (self.ui.size.x as i32, self.ui.size.y as i32);
        // Tab, and only over the game: in the chat it completes.
        let list_shown = input.captured && input.held("core:player_list");
        let chat = crate::settings::chat_look();
        // Which status effects show, at what level, in the same number as the texts.
        let effects = client.map_or_else(Vec::new, shown_effects);
        let shown_steps = effects.iter().fold(shown_steps, |h, f| {
            h.wrapping_mul(31)
                .wrapping_add((f.0 as u64) << 8 | f.1 as u64)
        });
        let (touch, knob) = (crate::settings::touch_controls(), self.knob);
        let touch_buttons = if touch { crate::touch::buttons() } else { Vec::new() };
        let key = (
            debug,
            chat_visible,
            [chat.width as u32, chat.closed_height as u32, chat.dim as u32],
            (
                list_shown,
                client
                    .filter(|_| list_shown || self.editing())
                    .map_or(0, |cl| cl.player_list_revision),
            ),
            client.is_some_and(|cl| cl.dead),
            groups,
            client.map_or(0, |cl| cl.mode.0 as u8),
            size,
            (held.item, held.data, fade, blocked),
            shown_steps,
            (touch, knob.round().as_ivec2().to_array(), crate::touch::generation()),
        );
        let pilot = client.and_then(Client::active_helm_pilot);
        let helm_held = pilot.map_or(0, |p| p.held);
        let by_face = client.is_some_and(|cl| cl.by_face_placement);
        if self.key == Some(key) && self.helm_held == helm_held && self.by_face_placement == by_face {
            return false;
        }
        self.key = Some(key);
        self.helm_held = helm_held;
        self.by_face_placement = by_face;
        let c = content();
        use weft_abi::hud_anchor as a;
        let mods_debug = mod_debug_groups();
        let edit = self.edit.clone();
        let editing = edit.is_some();
        // Lines by their state: F3 panels show with F3 and their group on, or in the editor.
        let lines = debug_lines();
        let line_shown = |id: &str, group: Option<usize>| match lines.get(id).copied().unwrap_or_default() {
            LineState::Always => true,
            LineState::Never => false,
            LineState::WithF3 => debug && (editing || group.is_none_or(|g| groups & (1 << g) != 0)),
        };
        let shown = |part: Part| match part {
            Part::DebugGroup(i) => DEBUG_GROUPS[i]
                .2
                .iter()
                .any(|p| p.1.iter().any(|l| line_shown(line_id(l.0), Some(i)))),
            Part::DebugMod(i) => line_shown(mods_debug[i].3, Some(DEBUG_GROUPS.len() + i)),
            Part::DebugHelp => line_shown("help", None),
            _ => true,
        };
        // Everything on the overlay, the engine's elements placed like the mods'.
        let mut all: Vec<(String, String, i32, Part)> = vec![
            ("core:hotbar".into(), a::HOTBAR.into(), 0, Part::Hotbar),
            ("core:effects".into(), a::TOP_RIGHT.into(), 0, Part::Effects),
            ("core:helm_keys".into(), a::TOP_RIGHT.into(), 1, Part::HelmKeys),
            ("core:held_name".into(), a::ABOVE_HOTBAR.into(), 0, Part::HeldName),
            ("core:crosshair".into(), CENTER.into(), 0, Part::Crosshair),
            ("core:placement_mode".into(), a::UNDER_CROSSHAIR.into(), 0, Part::PlacementMode),
            ("core:player_list".into(), CENTER.into(), 2, Part::PlayerList),
            ("core:chat".into(), CHAT.into(), 0, Part::Chat),
            ("core:debug.help".into(), a::DEBUG_LEFT.into(), i32::MAX, Part::DebugHelp),
        ];
        if touch {
            all.push((crate::touch::STICK.into(), a::BOTTOM_LEFT.into(), 0, Part::Stick));
            for (i, b) in touch_buttons.iter().enumerate() {
                let (anchor, order) = crate::touch::place(&b.action, i);
                all.push((crate::touch::element(&b.action), anchor.into(), order, Part::Touch(i)));
            }
        }
        for (i, p) in places()
            .iter()
            .enumerate()
            .filter(|(_, p)| !p.element.is_empty())
        {
            all.push((p.element.clone(), p.anchor.clone(), p.order, Part::Place(i)));
        }
        for (i, g) in DEBUG_GROUPS.iter().enumerate() {
            let side = if g.1 { a::DEBUG_RIGHT } else { a::DEBUG_LEFT };
            all.push((
                format!("core:debug.{}", g.0.rsplit('.').next().unwrap_or("")),
                side.into(),
                i32::MIN + i as i32,
                Part::DebugGroup(i),
            ));
        }
        for (i, m) in mods_debug.iter().enumerate() {
            all.push((
                m.3.to_string(),
                if m.1 { a::DEBUG_RIGHT } else { a::DEBUG_LEFT }.into(),
                i32::MIN / 2 + i as i32,
                Part::DebugMod(i),
            ));
        }
        all.extend(
            c.game
                .huds
                .iter()
                .filter(|h| h.anchor != a::DEBUG_LEFT && h.anchor != a::DEBUG_RIGHT)
                .map(|h| (h.name.clone(), h.anchor.clone(), h.order, Part::Mod(h.owner, h.cb))),
        );
        let mut placed: Vec<Placed> = all
            .into_iter()
            .filter(|e| shown(e.3))
            .map(|(name, anchor, order, part)| {
                let p = self.layout.get(&name).cloned().unwrap_or_default();
                let at = match part {
                    Part::Place(i) if p.flow.is_none() => p.at.or(places()[i].at),
                    Part::PlayerList if p.flow.is_none() => p.at.or(Some([0.5, 0.0, 0.0, 12.0])),
                    _ => p.at,
                };
                let (anchor, order) = p.flow.unwrap_or((anchor, order));
                Placed { name, anchor, order, part, at, hidden: p.hidden }
            })
            .filter(|e| editing || !e.hidden)
            .collect();
        placed.sort_by_key(|p| p.order);
        self.names = placed.iter().map(|p| p.name.clone()).collect();
        let at = |anchor: &str, upwards: bool| -> Vec<&Placed> {
            let mut v: Vec<_> = placed
                .iter()
                .filter(|p| p.at.is_none() && p.anchor == anchor)
                .collect();
            if upwards {
                v.reverse();
            }
            v
        };
        let draw = |ui: &mut Ui, part: Part, align: Align| match part {
            Part::Mod(owner, cb) => modui::build(ui, lang, Some(input), owner, cb, client),
            Part::HeldName if fade > 0 => {
                let id = ui.text(stack_name(lang, Some(input), held), "label");
                if let Kind::Text(t) = &mut ui.nodes[id].kind {
                    t.wrap = false;
                    t.color = Some(0xFFFFFF00 | (fade as u32 * 255 / 16));
                }
                if blocked {
                    ui.text(text::rich(lang.get("tooltip.both_hands"), lang, Some(input)), "warning");
                }
            }
            Part::HeldName if editing => drop(ui.text(text::rich(lang.get("hud.edit.sample_name"), lang, None), "label")),
            Part::HeldName => {}
            Part::HelmKeys if helm_held != 0 => {
                let pilot = pilot.unwrap();
                ui.container(Style::default().align(align).gap(2.0), |ui| {
                    for (face, slots) in pilot
                        .profile
                        .output
                        .chunks_exact(crate::controller::BINDS_PER_FACE)
                        .enumerate()
                    {
                        let keys = slots
                            .iter()
                            .enumerate()
                            .filter_map(|(i, bind)| {
                                let bit = 1 << (face * crate::controller::BINDS_PER_FACE + i);
                                bind.filter(|_| pilot.held & bit != 0)
                                    .map(|bind| format!("{} {}", crate::input::key_name(bind.key), bind.level))
                            })
                            .collect::<Vec<_>>();
                        if !keys.is_empty() {
                            let face = lang.get(crate::controller::FACE_LABELS[face]);
                            let row = ui.text(text::rich(&format!("{face} · {}", keys.join("  ")), lang, None), "label");
                            if let Some(text) = ui.text_mut(row) {
                                text.wrap = false;
                            }
                        }
                    }
                });
            }
            Part::HelmKeys => {}
            Part::Hotbar if !editing && client.is_some_and(|cl| cl.mode.has(crate::tag_bits::game_mode::NO_HUD)) => {}
            Part::Hotbar => {
                ui.container(Style::row().gap(0.0), |ui| {
                    ui.add(Kind::Custom { tag: TAG_OFFHAND, data: 0 }, Style::default().size(20.0, 20.0).at(-4.0, 0.0, [1.0, 0.0]));
                    for i in 0..content().game.player_layout.hotbar as u64 {
                        ui.add(Kind::Custom { tag: TAG_HOTBAR, data: i }, Style::default().size(20.0, 20.0));
                    }
                });
            }
            Part::Crosshair => drop(ui.add(Kind::Custom { tag: TAG_CROSSHAIR, data: 0 }, Style::default().size(9.0, 9.0))),
            Part::PlacementMode if by_face || editing => {
                ui.text(text::plain(lang.get("hud.placement.gridless")), "label");
            }
            Part::PlacementMode => {}
            Part::Effects => {
                // Beneficial ones in a row, harmful ones in the row under it, as vanilla's.
                ui.container(Style::default().gap(1.0).align(align), |ui| {
                    for harmful in [false, true] {
                        let row: Vec<_> = effects
                            .iter()
                            .filter(|f| {
                                (content().game.entity_effects[f.0 as usize].kind == crate::registry::effect_kind::HARMFUL) == harmful
                            })
                            .collect();
                        if row.is_empty() {
                            continue;
                        }
                        ui.container(Style::row().gap(1.0), |ui| {
                            for f in row {
                                effect_icon(ui, f.0);
                            }
                        });
                    }
                });
            }
            Part::PlayerList if list_shown || editing => {
                let width = (ui.size.x - 12.0).clamp(96.0, 176.0);
                let mut panel = Style::default()
                    .pad(5.0)
                    .gap(2.0)
                    .align(Align::Stretch)
                    .w(width);
                panel.fill = Some(0x1B1E26DC);
                ui.panel("panel", panel, |ui| {
                    for (i, player) in client
                        .into_iter()
                        .flat_map(|cl| &cl.player_list)
                        .enumerate()
                    {
                        if i > 0 {
                            let mut line = Style::default().h(0.5);
                            line.fill = Some(0xFFFFFF28);
                            ui.container(line, |_| {});
                        }
                        ui.container(Style::row().gap(4.0).align(Align::Center), |ui| {
                            ui.add(Kind::Custom { tag: TAG_PLAYER_FACE, data: player.entity }, Style::default().size(8.0, 8.0));
                            let name = player
                                .display
                                .as_deref()
                                .map_or_else(|| text::plain(&player.name), |s| text::rich(s, lang, None));
                            ui.container(Style::default().w(width - 92.0), |ui| {
                                let id = ui.text(name, "label");
                                if player.operator && player.display.is_none() {
                                    ui.text_mut(id).unwrap().color = Some(0xFFFF55FF);
                                }
                            });
                            ui.spacer();
                            let ping = player.ping_ms.map_or_else(
                                || "—".into(),
                                |ms| {
                                    if ms > 9999 { "9999+ ms".into() } else { format!("{ms} ms") }
                                },
                            );
                            let id = ui.text(text::plain(&ping), "label");
                            let t = ui.text_mut(id).unwrap();
                            t.wrap = false;
                            t.color = Some(0xD4DBE1FF);
                            ui.add(
                                Kind::Custom { tag: TAG_PLAYER_SIGNAL, data: player.ping_ms.map_or(u64::MAX, u64::from) },
                                Style::default().size(9.0, 8.0),
                            );
                        });
                    }
                });
            }
            Part::PlayerList => {}
            Part::Chat => {
                if let Some(cl) = chat_client.filter(|_| chat_visible > 0) {
                    crate::game_screens::chat_lines(ui, cl, lang, input, false);
                } else if editing {
                    ui.text(text::rich(lang.get("hud.edit.sample_chat"), lang, None), "chat");
                }
            }
            Part::Place(i) => {
                let lines = up(Some(i));
                for (s, alpha) in &lines {
                    shown_text(ui, s, *alpha, lang, Some(input));
                }
                if lines.is_empty() && editing {
                    let place = &places()[i];
                    let id = ui.text(text::rich(lang.get(&place.sample), lang, None), &place.class);
                    if let Some(t) = ui.text_mut(id) {
                        t.scale = place.scale;
                        t.wrap = place.wrap;
                    }
                }
            }
            Part::DebugGroup(i) => debug_group(ui, i, align, &|id| line_shown(id, Some(i))),
            Part::DebugMod(i) => debug_mod_panel(ui, mods_debug[i].0, mods_debug[i].2, align, &|ui, (o, cb)| {
                if client.is_some() {
                    modui::build(ui, lang, Some(input), o, cb, client);
                }
            }),
            Part::DebugHelp => debug_help(ui, groups, align, &mods_debug),
            Part::Touch(i) => {
                let b = &touch_buttons[i];
                ui.panel("touch_button", Style::default().size(b.size, b.size).center(), |ui| {
                    let placement = b.action == crate::input::PLACEMENT_MODE;
                    let label = if placement {
                        crate::touch::Label::Text(
                            lang.get(if by_face { "hud.placement.gridless" } else { "hud.placement.grid" })
                                .into(),
                        )
                    } else {
                        crate::touch::label(input, &b.action)
                    };
                    match label {
                        crate::touch::Label::Icon(icon) => {
                            let side = (b.size * 0.6).round();
                            ui.add(
                                Kind::Image { texture: format!("core:gui/{icon}"), color: 0xFFFFFFC0 },
                                Style::default().size(side, side),
                            );
                        }
                        crate::touch::Label::Text(name) => {
                            let t = ui.text(text::plain(&name), "label");
                            // As big as fits: the font's cells are 6 by 8 pixels.
                            let fit = (b.size * 0.8 / (6.0 * name.chars().count().max(1) as f32)).min(b.size * 0.5 / 8.0);
                            if let Some(t) = ui.text_mut(t) {
                                t.wrap = false;
                                t.scale = if placement { fit.min(fit.floor().max(1.0)) } else { fit.floor().max(1.0) };
                            }
                        }
                    }
                });
            }
            Part::Stick => {
                let side = crate::touch::stick_size();
                ui.panel("touch_stick", Style::default().size(side, side), |ui| {
                    let knob_side = side * (1.0 - 2.0 * crate::touch::KNOB_REACH);
                    let at = Style::default()
                        .size(knob_side, knob_side)
                        .at_from([0.5, 0.5], knob.x, knob.y, [0.5, 0.5]);
                    ui.add(Kind::Container { class: Some("touch_knob".into()) }, at);
                });
            }
        };
        let selected = edit.as_ref().and_then(|e| e.selected.clone());
        // An element's own node, which carries its place: empty ones leave no gap in the flow,
        // and in the editor have a size to take hold of.
        let emit = |ui: &mut Ui, e: &Placed, style: Style, align: Align| {
            let class = editing.then(|| {
                if selected.as_deref() == Some(e.name.as_str()) {
                    "hud_frame_selected"
                } else if e.hidden {
                    "hud_frame_hidden"
                } else {
                    "hud_frame"
                }
                .to_string()
            });
            let id = ui.open(Kind::Container { class }, style.align(align));
            draw(ui, e.part, align);
            if editing && ui.nodes[id].children.is_empty() {
                ui.nodes[id].style.min = [40.0, 9.0];
            }
            // Touch controls are sized by their corner (`HudEditor`), which this shows.
            if editing && crate::touch::is_touch(&e.name) {
                let handle = Style::default()
                    .size(HANDLE, HANDLE)
                    .at_from([1.0, 0.0], 0.0, 0.0, [0.5, 0.5]);
                ui.add(Kind::Container { class: Some("touch_handle".into()) }, handle);
            }
            if editing {
                ui.nodes[id].tooltip = Some(element_title(lang, &e.name));
            }
            ui.close();
            ui.set_id(id, &format!("hud:{}", e.name));
            if !editing {
                ui.unlink_if_empty(id);
            }
        };
        let window = self.ui.size;
        let ui = &mut self.ui;
        ui.clear();
        ui.root_style(Style::default().stretch());
        if edit.as_ref().is_some_and(|e| e.grid) {
            ui.add(
                Kind::Custom { tag: TAG_EDIT_GRID, data: 0 },
                Style::default()
                    .size(window.x, window.y)
                    .at(0.0, 0.0, [0.0, 0.0]),
            );
        }
        // The elements of an anchor stacked in a column of `style`, from the bottom when `upwards`.
        let stack = |ui: &mut Ui, anchors: &[&str], upwards: bool, style: Style, align: Align| {
            ui.container(style.gap(1.0).align(align), |ui| {
                for e in anchors.iter().flat_map(|a| at(a, upwards)) {
                    emit(ui, e, Style::default(), align);
                }
            });
        };
        // Both halves start at zero height and split the rest evenly, so the crosshair sits at the
        // exact screen center whatever they contain.
        ui.container(Style::row().h(0.0).grow().pad(4.0).align(Align::Start), |ui| {
            // Half the screen each, so wide text on one side never pushes the other off screen
            // (the two may overlap on narrow screens, like vanilla's).
            stack(ui, &[a::DEBUG_LEFT, a::TOP_LEFT], false, Style::default().w(0.0).grow(), Align::Start);
            stack(ui, &[a::DEBUG_RIGHT, a::TOP_RIGHT], false, Style::default().w(0.0).grow(), Align::End);
        });
        stack(ui, &[a::TOP_CENTER], false, Style::default().at(window.x / 2.0, 4.0, [0.5, 0.0]), Align::Center);
        for e in at(CENTER, false) {
            emit(ui, e, Style::default().self_align(Align::Center), Align::Start);
        }
        // No height of its own, so what is under the crosshair doesn't move it off the center.
        ui.container(
            Style::default()
                .h(0.0)
                .gap(1.0)
                .self_align(Align::Center)
                .align(Align::Center),
            |ui| {
                ui.container(Style::default().h(3.0), |_| {});
                stack(ui, &[a::UNDER_CROSSHAIR], false, Style::default(), Align::Center);
            },
        );
        ui.container(
            Style::default()
                .h(0.0)
                .grow()
                .justify(Justify::End)
                .align(Align::Stretch)
                .pad(2.0)
                .gap(1.0),
            |ui| {
                for e in at(CHAT, false) {
                    emit(ui, e, Style::default().self_align(Align::Start), Align::Start);
                }
                ui.container(Style::row().align(Align::End), |ui| {
                    stack(ui, &[a::BOTTOM_LEFT], true, Style::default().w(0.0), Align::Start);
                    ui.container(Style::default().grow(), |_| {});
                    ui.container(Style::default().gap(1.0).align(Align::Center), |ui| {
                        for e in at(a::ABOVE_HOTBAR, true) {
                            emit(ui, e, Style::default(), Align::Center);
                        }
                        ui.container(Style::row().w(182.0).gap(2.0).align(Align::End), |ui| {
                            stack(ui, &[a::HOTBAR_LEFT], true, Style::default(), Align::Start);
                            ui.container(Style::default().grow(), |_| {});
                            stack(ui, &[a::HOTBAR_RIGHT], true, Style::default(), Align::End);
                        });
                        for e in at(a::HOTBAR, true) {
                            emit(ui, e, Style::default(), Align::Center);
                        }
                    });
                    ui.container(Style::default().grow(), |_| {});
                    stack(ui, &[a::BOTTOM_RIGHT], true, Style::default().w(0.0), Align::End);
                });
            },
        );
        for e in placed.iter().filter(|p| p.at.is_some()) {
            let [ax, ay, x, y] = e.at.unwrap_or_default();
            emit(ui, e, Style::default().at(ax * window.x + x, ay * window.y + y, [ax, ay]), Align::Start);
        }
        for (s, alpha) in up(None) {
            let [ax, ay] = s.at.unwrap_or_default();
            ui.container(Style::default().at(ax * window.x, ay * window.y, [ax, ay]), |ui| {
                shown_text(ui, s, alpha, lang, Some(input));
            });
        }
        true
    }
}

/// GUI pixels: the side of the corner a touch control is sized by in the editor.
pub const HANDLE: f32 = 8.0;

/// The engine's own anchors, which mods have no use for.
const CENTER: &str = "core:center";
const CHAT: &str = "core:chat";

/// A place for text on the screen (`abi::show_place` and mods' own): what text there looks like
/// unless it says otherwise, and the HUD element it is.
#[derive(Clone, Debug)]
pub struct Place {
    pub name: String,
    pub scale: f32,
    /// Fading in, staying, fading out.
    pub times: [f32; 3],
    /// More text without an id adds to what is there instead of replacing it.
    pub stacks: bool,
    pub class: String,
    pub wrap: bool,
    /// Where text stands if no one says, instead of joining an element.
    pub own_at: Option<[f32; 2]>,
    /// The element of the HUD it joins and where that goes by default: `anchor` and `order`, or
    /// a free spot `at` (`Placement::at`). Empty for what is no element (free text, the chat).
    pub element: String,
    pub anchor: String,
    pub order: i32,
    pub at: Option<[f32; 4]>,
    /// What the HUD editor shows of it.
    pub sample: String,
}

impl Place {
    fn plain(name: &str) -> Place {
        Place {
            name: name.into(),
            scale: 1.0,
            times: [0.0, 2.5, 0.5],
            stacks: true,
            class: "label".into(),
            wrap: false,
            own_at: None,
            element: String::new(),
            anchor: String::new(),
            order: 0,
            at: None,
            sample: String::new(),
        }
    }

    /// A place from its entry: plain text where it says nothing.
    pub fn bake(e: &crate::entries::Entry) -> Place {
        use weft_abi::comp::text_place as t;
        let anchor = e.text(t::ANCHOR).unwrap_or_default().to_string();
        let class = e.text(t::CLASS).unwrap_or("label").to_string();
        Place {
            element: if e.has(t::NO_ELEMENT) { String::new() } else { e.name.clone() },
            at: (anchor.is_empty() && !e.has(t::OWN_AT)).then(|| e.or(t::AT, [0.5, 0.5, 0.0, 0.0])),
            own_at: e.get(t::OWN_AT),
            anchor,
            order: e.or(t::ORDER, 0),
            scale: e.get::<f32>(t::SCALE).filter(|s| *s > 0.0).unwrap_or(1.0),
            times: e.or(t::TIMES, [0.0f32, 2.5, 0.5]).map(|v| v.max(0.0)),
            stacks: e.has(t::STACKS),
            wrap: e.has(t::WRAP),
            class,
            sample: e.text(t::SAMPLE).unwrap_or_default().to_string(),
            ..Place::plain(&e.name)
        }
    }
}

/// The engine's places, by `abi::show_place`: vanilla's numbers, with the crosshair between a
/// title and its subtitle.
pub fn engine_places() -> Vec<crate::entries::RawEntry> {
    use weft_abi::comp::text_place as t;
    let n = weft_abi::show_place::NAMES;
    let e = |name: &str| crate::entries::RawEntry::engine(ek::TEXT_PLACE, name);
    let title = |name: &str, scale: f32, dy: f32, sample: &str| {
        e(name)
            .set(t::SCALE, scale)
            .set(t::TIMES, [0.5f32, 3.5, 1.0])
            .set(t::AT, [0.5f32, 0.5, 0.0, dy])
            .set(t::SAMPLE, sample.to_string())
    };
    vec![
        e(n[0])
            .set(t::OWN_AT, [0.5f32, 0.5])
            .tag(t::STACKS)
            .tag(t::NO_ELEMENT),
        e(n[1])
            .set(t::TIMES, [0.0f32, 10.0, 0.0])
            .set(t::CLASS, "chat".to_string())
            .tag(t::WRAP)
            .tag(t::STACKS)
            .tag(t::NO_ELEMENT),
        e(n[2])
            .set(t::ANCHOR, weft_abi::hud_anchor::ABOVE_HOTBAR.to_string())
            .set(t::ORDER, 1i32)
            .set(t::SAMPLE, "hud.edit.sample_hint".to_string()),
        title(n[3], 4.0, -24.0, "hud.edit.sample_title"),
        title(n[4], 2.0, 18.0, "hud.edit.sample_subtitle"),
    ]
}

/// Every place, the engine's first.
pub fn places() -> &'static [Place] {
    &crate::content::content().game.text_places
}

/// One text on the screen, whichever way it got there.
pub fn shown_text(ui: &mut Ui, s: &crate::net::Shown, alpha: f32, lang: &Lang, input: Option<&crate::input::Input>) -> crate::ui::NodeId {
    let look = s.look();
    let id = ui.text(s.msg.spans(lang, input), &look.class);
    // Its class's color spelled out, for the alpha to go with it and not jump at the end of a fade.
    let color = s.color.unwrap_or_else(|| {
        let class = lang
            .color(&format!("color.{}", look.class))
            .or_else(|| lang.color("color.default"));
        class.map_or(0xFFFFFF, |c| c >> 8)
    });
    if let Some(t) = ui.text_mut(id) {
        t.wrap = look.wrap && s.at.is_none();
        t.scale = s.scale;
        t.color = Some(color << 8 | (alpha * 255.0) as u32);
    }
    id
}

type DebugLine = (&'static str, fn(&Ctx) -> Vec<Arg>);

type Panels = &'static [(&'static str, &'static [DebugLine])];

/// Debug overlay groups in F3+number order: title key (for the help), right side, and its
/// panels (title, lines), side by side.
pub const DEBUG_GROUPS: &[(&str, bool, Panels)] = &[
    ("hud.debug.group.performance", true, &[("hud.debug.group.cpu", CPU), ("hud.debug.group.gpu", GPU)]),
    ("hud.debug.group.position", false, &[("hud.debug.group.position", POSITION)]),
    ("hud.debug.group.world", false, &[("hud.debug.group.world", WORLD)]),
    ("hud.debug.group.mods", true, &[("hud.debug.group.mods", MODS)]),
    ("hud.debug.group.system", true, &[("hud.debug.group.system", SYSTEM)]),
];

fn cpu(c: &Ctx) -> Vec<Arg> {
    c.stats
        .cpu
        .iter()
        .map(|v| Arg::Float(*v as f64, 2))
        .collect()
}

fn gpu(c: &Ctx) -> Vec<Arg> {
    let g = &c.stats.gpu;
    let at = |i: usize| Arg::Float(g.get(i).copied().unwrap_or(0.0) as f64, 2);
    vec![Arg::Float(g.iter().sum::<f32>() as f64, 2), at(1), at(2), at(3)]
}

// Short lines: the two panels stand side by side, also at GUI scale 3 in Russian.
const CPU: &[DebugLine] = &[
    ("hud.debug.fps", |c| vec![Arg::Int(c.stats.fps.round() as i64), Arg::Float(c.stats.frame_ms as f64, 2)]),
    ("hud.debug.cpu", cpu),
    ("hud.debug.cpu_submit", cpu),
    ("hud.debug.server", |c| vec![Arg::Float(c.stats.server_ms as f64, 2), Arg::Int(c.stats.regions as i64)]),
    ("hud.debug.phases", |c| {
        let p = c.stats.phases;
        vec![Arg::Float(p[0] as f64, 2), Arg::Float(p[2] as f64, 2), Arg::Float((p[3] + p[4]) as f64, 2)]
    }),
];

const GPU: &[DebugLine] = &[("hud.debug.gpu", gpu), ("hud.debug.gpu_world", gpu), ("hud.debug.gpu_ui", gpu)];

const POSITION: &[DebugLine] = &[
    ("hud.debug.pos", |c| {
        let p = c
            .client
            .as_ref()
            .map_or(glam::DVec3::ZERO, |cl| cl.player.pos);
        vec![Arg::Float(p.x, 3), Arg::Float(p.y, 3), Arg::Float(p.z, 3)]
    }),
    ("hud.debug.block", |c| {
        let p = c
            .client
            .as_ref()
            .map_or(glam::IVec3::ZERO, |cl| cl.player.pos.floor().as_ivec3());
        vec![Arg::Int(p.x as i64), Arg::Int(p.y as i64), Arg::Int(p.z as i64)]
    }),
    ("hud.debug.cube", |c| {
        let p = c
            .client
            .as_ref()
            .map_or(glam::IVec3::ZERO, |cl| cl.player.pos.floor().as_ivec3() >> 4i32);
        vec![Arg::Int(p.x as i64), Arg::Int(p.y as i64), Arg::Int(p.z as i64)]
    }),
    ("hud.debug.facing", |c| {
        let (yaw, pitch) = c
            .client
            .as_ref()
            .map_or((0.0, 0.0), |cl| (cl.player.yaw, cl.player.pitch));
        // Yaw 0 looks along -Z (north); turning right goes to east (+X).
        let deg = (-yaw.to_degrees()).rem_euclid(360.0);
        let dir = ["north", "east", "south", "west"][(((deg + 45.0) / 90.0) as usize) % 4];
        vec![Arg::Key(format!("hud.debug.dir.{dir}")), Arg::Float(deg as f64, 1), Arg::Float(pitch.to_degrees() as f64, 1)]
    }),
    ("hud.debug.biome", |c| {
        let Some(cl) = c.client.as_ref() else { return vec![Arg::Text("-".into())] };
        let p = cl.player.pos.floor().as_ivec3();
        let id = cl
            .world
            .cube(p >> 4i32)
            .map_or(0, |cube| cube.biome((p.x & 15) as usize, (p.z & 15) as usize));
        vec![Arg::Text(
            content()
                .biomes
                .get(id as usize)
                .map_or("-".into(), |b| b.name.clone()),
        )]
    }),
    ("hud.debug.dimension", |c| {
        let d = c.client.as_ref().map_or(0, |cl| cl.world.dim);
        vec![Arg::Text(content().dims[d as usize].name.clone())]
    }),
    ("hud.debug.light", |c| {
        let l = c.client.as_ref().map_or(0, |cl| {
            cl.world
                .light((cl.player.pos + glam::DVec3::Y * 0.5).floor().as_ivec3())
        });
        let ch = |s: u32| Arg::Int(((l >> s) & 255) as i64);
        vec![ch(0), ch(8), ch(16), ch(24)]
    }),
    ("hud.debug.looking", |c| {
        let name = c
            .client
            .as_ref()
            .and_then(|cl| cl.target)
            .map(|h| content().state_name(h.state))
            .unwrap_or_else(|| "-".into());
        vec![Arg::Text(name)]
    }),
];

const WORLD: &[DebugLine] = &[
    ("hud.debug.world", |c| {
        c.client
            .as_ref()
            .map_or_else(|| vec![Arg::Int(0); 2], |cl| vec![Arg::Int(cl.world.len() as i64), Arg::Int(cl.pending_meshes() as i64)])
    }),
    ("hud.debug.draws", |c| {
        c.client.as_ref().map_or_else(
            || vec![Arg::Int(0); 2],
            |cl| vec![Arg::Int(cl.render.drawn as i64), Arg::Int((cl.render.faces_drawn / 1000) as i64)],
        )
    }),
    ("hud.debug.lod", |c| {
        let (shown, made, quads, pending) = c.client.as_ref().map_or((0, 0, 0, 0), |cl| cl.lod_stats());
        vec![Arg::Int(shown as i64), Arg::Int(made as i64), Arg::Int((quads / 1000) as i64), Arg::Int(pending as i64)]
    }),
    ("hud.debug.entities", |c| {
        vec![
            Arg::Int(c.client.as_ref().map_or(0, |cl| cl.entities.len()) as i64),
            Arg::Int(c.client.as_ref().map_or(0, |cl| cl.particles.len()) as i64),
        ]
    }),
    ("hud.debug.load", |c| vec![Arg::Int(c.stats.load.0 as i64), Arg::Int(c.stats.load.1 as i64)]),
];

const MODS: &[DebugLine] = &[("", |_| vec![Arg::Text(mod_profile())])];

const SYSTEM: &[DebugLine] = &[
    ("hud.debug.gpu_name", |c| vec![Arg::Text(c.stats.gpu_name.clone())]),
    ("hud.debug.cpu_name", |c| vec![Arg::Text(c.stats.cpu_name.clone()), Arg::Int(c.stats.threads as i64)]),
    ("hud.debug.memory", |c| vec![Arg::Text(crate::diag::size(crate::diag::memory())), Arg::Text(crate::diag::size(c.stats.memory_total))]),
    ("hud.debug.window", |c| {
        vec![Arg::Int(c.stats.window.0 as i64), Arg::Int(c.stats.window.1 as i64), Arg::Float(c.stats.gui_scale as f64, 1)]
    }),
];

/// Milliseconds per server tick and calls per tick for each mod, averaged over the last second.
fn mod_profile() -> String {
    use std::sync::Mutex;
    static LAST: Mutex<Option<(std::time::Instant, String, crate::diag::ModWindow)>> = Mutex::new(None);
    let mut last = LAST.lock().unwrap();
    let (at, text, window) =
        last.get_or_insert_with(|| (std::time::Instant::now() - std::time::Duration::from_secs(2), String::new(), Default::default()));
    if at.elapsed().as_secs_f32() < 1.0 {
        return text.clone();
    }
    let (mods, secs) = window.take();
    let ticks = (secs * crate::world::TPS as f64).max(1.0);
    let lines: Vec<String> = mods
        .iter()
        .map(|(id, ns, calls)| format!("{id}: {:.2} ms, {:.0} calls", *ns as f64 / 1e6 / ticks, *calls as f64 / ticks))
        .collect();
    *text = lines.join(
        "
",
    );
    *at = std::time::Instant::now();
    text.clone()
}

/// Engine-drawn nodes: crosshair, hotbar slots, menu slots.
#[allow(clippy::too_many_arguments)]
pub fn draw_custom(
    ren: &mut UiRenderer,
    look: &Look,
    textures: &GameTextures,
    client: Option<&Client>,
    tag: u32,
    data: u64,
    r: Rect,
    hovered: bool,
    icon: Option<u32>,
    scale: f32,
    drag: Option<&DragPreview>,
) {
    match tag {
        TAG_PLAYER_FACE => {
            if let Some((tex, [w, h])) = client.and_then(|cl| cl.entity_render.player_skin(data)) {
                for x in [8, 40] {
                    let (w, h) = (w as f32, h as f32);
                    ren.image(r, tex, [x as f32 / w, 8.0 / h, (x + 8) as f32 / w, 16.0 / h], 0xFFFFFFFF);
                }
            }
        }
        TAG_PLAYER_SIGNAL => {
            let bars = match data {
                0..=50 => 4,
                51..=120 => 3,
                121..=220 => 2,
                221..=500 => 1,
                _ => 0,
            };
            for i in 0..4 {
                let h = (i + 1) as f32 * 2.0 * scale;
                ren.rect(
                    Rect { x: r.x + i as f32 * 2.0 * scale, y: r.y + r.h - h, w: scale, h },
                    if i < bars { 0x9CC663FF } else { 0xFFFFFF35 },
                );
            }
        }
        TAG_CROSSHAIR => loaded(ren, look, "crosshair", r, scale),
        TAG_EDIT_GRID => {
            let step = crate::hud_editor::GRID * scale;
            let line = |i: u32| if i % 4 == 0 { 0xB4D4FF16 } else { 0xB4D4FF09 };
            for i in 1..(r.w / step).ceil() as u32 {
                ren.rect(Rect { x: r.x + i as f32 * step, y: r.y, w: 1.0, h: r.h }, line(i));
            }
            for i in 1..(r.h / step).ceil() as u32 {
                ren.rect(Rect { x: r.x, y: r.y + i as f32 * step, w: r.w, h: 1.0 }, line(i));
            }
            ren.rect(Rect { x: r.x + (r.w / 2.0).floor(), y: r.y, w: 1.0, h: r.h }, 0xB4D4FF33);
            ren.rect(Rect { x: r.x, y: r.y + (r.h / 2.0).floor(), w: r.w, h: 1.0 }, 0xB4D4FF33);
        }
        TAG_EFFECT => {
            loaded(ren, look, "effect", r, scale);
            let left = client
                .and_then(|cl| shown_effects(cl).into_iter().find(|f| f.0 as u64 == data))
                .map_or(0, |f| f.2);
            // Its last ten seconds it fades in and out, faster as it ends.
            let alpha = if left > 200 {
                1.0
            } else {
                let t = left as f32 / crate::world::TPS as f32;
                0.6 + 0.4 * (t * std::f32::consts::PI * (1.0 + (10.0 - t) / 3.0)).cos()
            };
            if let Some(t) = icon {
                let s = 18.0 * scale;
                let a = (alpha.clamp(0.0, 1.0) * 255.0) as u32;
                ren.image(Rect { x: r.x + (r.w - s) / 2.0, y: r.y + (r.h - s) / 2.0, w: s, h: s }, t, [0.0, 0.0, 1.0, 1.0], 0xFFFFFF00 | a);
            }
        }
        TAG_OFFHAND => {
            let Some(client) = client else { return };
            let stack = client.off_held();
            if !stack.is_empty() {
                slot_background(ren, look, "hotbar", r, false, scale);
                ren.defer_stack(r, stack);
                if content().game.entities[client.me.kind as usize]
                    .off
                    .is_some_and(|i| client.blocked_hand_slot(i as usize))
                {
                    blocked_slot(ren, look, r, scale);
                }
            }
        }
        TAG_HOTBAR => {
            let selected = client.is_some_and(|cl| cl.selected as u64 == data);
            slot_background(ren, look, "hotbar", r, selected, scale);
            let Some(client) = client else { return };
            let stack = client
                .inventory
                .get(data as usize)
                .copied()
                .unwrap_or_default();
            ren.defer_stack(r, stack);
            if client.blocked_hand_slot(data as usize) {
                blocked_slot(ren, look, r, scale);
            }
        }
        TAG_ENTITY => {
            // Inset frame; the model itself is drawn in a later pass.
            loaded(ren, look, "well", r, scale);
        }
        crate::editor::TAG_BLOCK => {
            if let Some(c) = crate::content::try_content() {
                crate::editor::draw_block(ren, c, textures, r, data);
            }
        }
        crate::editor::TAG_PICTURE => ren.picture_icon(textures, r, data as u32),
        crate::editor::TAG_PREVIEW => {
            if let Some(c) = crate::content::try_content() {
                crate::editor::draw_preview(ren, c, textures, look, r, data);
            }
        }
        modui::TAG_ICON => ren.defer_stack(r, ItemStack::new(data as u32, 1)),
        modui::TAG_CREATIVE => {
            slot_background(ren, look, "slot", r, false, scale);
            if hovered {
                slot_highlight(ren, look, r, scale);
            }
            ren.defer_stack(r, ItemStack::new(data as u32, 1));
        }
        TAG_SLOT => {
            let Some(client) = client else { return };
            slot_background(ren, look, "slot", r, false, scale);
            let preview = drag.and_then(|p| {
                let target = client.menu.as_ref()?.drag_targets.get(data as usize)?;
                p.slots.get(&target.slot).copied()
            });
            if hovered || preview.is_some() {
                slot_highlight(ren, look, r, scale);
            }
            let stack = preview
                .or_else(|| client.menu.as_ref()?.slots.get(data as usize).copied())
                .unwrap_or_default();
            if let (Some(t), true) = (icon, stack.is_empty()) {
                let s = 16.0 * scale;
                ren.image(Rect { x: r.x + (r.w - s) / 2.0, y: r.y + (r.h - s) / 2.0, w: s, h: s }, t, [0.0, 0.0, 1.0, 1.0], 0xFFFFFFFF);
            }
            ren.defer_stack(r, stack);
            let c = content();
            let blocked = client
                .menu
                .as_ref()
                .and_then(|m| c.game.menus.get(m.kind as usize))
                .and_then(|m| m.group_of(&c.game.player_layout, data as u32))
                .is_some_and(|(group, index)| {
                    matches!(
                        group.owner,
                        weft_abi::slot_owner::PLAYER | weft_abi::slot_owner::PLAYER_MAIN | weft_abi::slot_owner::PLAYER_HOTBAR
                    ) && client.blocked_hand_slot(group.index(&c.game.player_layout, index) as usize)
                });
            if blocked {
                blocked_slot(ren, look, r, scale);
            }
        }
        _ => {}
    }
}

fn blocked_slot(ren: &mut UiRenderer, look: &Look, r: Rect, scale: f32) {
    let side = 9.0 * scale;
    let rect = Rect { x: r.x + (r.w - side) / 2.0, y: r.y + (r.h - side) / 2.0, w: side, h: side };
    ren.defer_overlay(|ren| {
        if let Some(texture) = look.texture("close", "") {
            ren.draw_loaded(&texture, rect, scale, look.text("warning", ""));
        }
    });
}

/// A slot under the cursor or dragged over: lit inside its frame, behind what it holds.
fn slot_highlight(ren: &mut UiRenderer, look: &Look, r: Rect, scale: f32) {
    loaded(ren, look, "slot_highlight", Rect { x: r.x + scale, y: r.y + scale, w: r.w - 2.0 * scale, h: r.h - 2.0 * scale }, scale);
}

/// A stack in `r` (`UiRenderer::stack_icon`).
pub fn stack_icon(ren: &mut UiRenderer, textures: &GameTextures, r: Rect, stack: ItemStack, scale: f32, text_unit: f32) {
    ren.stack_icon(content(), textures, r, stack, scale, text_unit);
}

/// A slot of class `class` (`slot` in menus, `hotbar` on the HUD), with `hotbar_selected` around
/// it when selected.
pub fn slot_background(ren: &mut UiRenderer, look: &Look, class: &str, r: Rect, selected: bool, scale: f32) {
    loaded(ren, look, class, r, scale);
    if selected {
        ren.defer_overlay(|ren| {
            loaded(ren, look, "hotbar_selected", Rect { x: r.x - scale, y: r.y - scale, w: r.w + 2.0 * scale, h: r.h + 2.0 * scale }, scale)
        });
    }
}

/// A class's texture already loaded for engine-drawn nodes, else the missing-texture checkerboard.
fn loaded(ren: &mut UiRenderer, look: &Look, class: &str, r: Rect, scale: f32) {
    if !look
        .texture(class, "")
        .is_some_and(|t| ren.draw_loaded(&t, r, scale, 0xFFFFFFFF))
    {
        ren.checker(r, scale);
    }
}

/// What a stack is called: its own name, else its item's.
pub fn stack_name(lang: &Lang, input: Option<&crate::input::Input>, stack: weft_abi::ItemStack) -> Vec<text::Span> {
    match crate::stack::name(&stack) {
        Some(n) => text::rich(&text::escape(&n), lang, input),
        None => text::Name::Item(stack.item).spans(lang, input),
    }
}

struct Tooltip<'a> {
    lang: &'a Lang,
    input: &'a crate::input::Input,
    stack: weft_abi::ItemStack,
    gray: Option<u32>,
    lines: Vec<Vec<text::Span>>,
}

impl Tooltip<'_> {
    fn line(&self, template: &str, args: &[text::Arg], own: Option<u32>) -> Vec<text::Span> {
        let mut cx = text::Ctx::new(self.lang, Some(self.input));
        cx.subject = Some(text::Subject { stack: self.stack, own });
        let mut spans = Vec::new();
        text::format(template, args, &cx, &mut spans);
        for s in &mut spans {
            s.color = s.color.or(self.gray);
        }
        spans
    }

    fn spans(self) -> Vec<text::Span> {
        let mut out = Vec::new();
        for line in self.lines {
            let Some(first) = line.first() else { continue };
            if !out.is_empty() {
                let mut newline = text::Span::text("\n", None);
                newline.when.extend(
                    first
                        .when
                        .iter()
                        .filter(|c| line.iter().all(|s| s.when.contains(c)))
                        .cloned(),
                );
                out.push(newline);
            }
            out.extend(line);
        }
        out
    }
}

pub unsafe extern "C" fn tooltip_has_translation(ctx: *mut weft_abi::TooltipCtx, key: weft_abi::Str) -> u32 {
    u32::from(unsafe { (&*ctx.cast::<Tooltip<'_>>()).lang.has(key.as_str()) })
}

pub unsafe extern "C" fn tooltip_translate(
    tooltip: *mut weft_abi::TooltipCtx,
    key: weft_abi::Str,
    args: weft_abi::Slice<weft_abi::UiArg>,
) -> weft_abi::Str {
    let tooltip = unsafe { &*tooltip.cast::<Tooltip<'_>>() };
    let msg = text::Msg::new(unsafe { key.as_str() }, crate::client::modui::args(args));
    crate::app::api::text_out(&text::plain_text(&msg.spans(tooltip.lang, Some(tooltip.input))))
}

pub unsafe extern "C" fn tooltip_edit(
    tooltip: *mut weft_abi::TooltipCtx,
    first: u32,
    count: u32,
    key: weft_abi::Str,
    args: weft_abi::Slice<weft_abi::UiArg>,
) -> u32 {
    let tooltip = unsafe { &mut *tooltip.cast::<Tooltip<'_>>() };
    let key = unsafe { key.as_str() };
    let first = first.min(tooltip.lines.len() as u32) as usize;
    let end = first
        .saturating_add(count as usize)
        .min(tooltip.lines.len());
    let line = tooltip.line(tooltip.lang.get(key), &crate::client::modui::args(args), None);
    tooltip
        .lines
        .splice(first..end, (!line.is_empty()).then_some(line));
    tooltip.lines.len() as u32
}

/// A stack's name, descriptions, attributes and durability, formatted for the local player.
pub fn item_tooltip(lang: &Lang, input: &crate::input::Input, stack: weft_abi::ItemStack) -> Vec<text::Span> {
    let name = text::Name::Item(stack.item);
    let stack = crate::stack::for_client(stack);
    let mut tooltip = Tooltip { lang, input, stack, gray: lang.color("color.tooltip_dim").map(|c| c >> 8), lines: Vec::new() };
    let mut out = vec![stack_name(lang, Some(input), stack)];
    let line = |template: &str, args: &[text::Arg], own: Option<u32>, out: &mut Vec<Vec<text::Span>>| {
        let spans = tooltip.line(template, args, own);
        if !spans.is_empty() {
            out.push(spans);
        }
    };
    if !crate::content::fits_one_hand(content(), stack.item) {
        line(lang.get("tooltip.both_hands"), &[], None, &mut out);
    }
    // With additions by mods, one group per mod in load order: `<key>.<mod id>`.
    let mut mods: Vec<_> = content().mods.iter().collect();
    mods.sort_by_key(|m| m.order);
    let group = |key: &str, own: Option<u32>, out: &mut Vec<Vec<text::Span>>| {
        let mut defined = lang.has(key);
        if defined {
            line(lang.get(key), &[], own, out);
        }
        for m in &mods {
            let extra = format!("{key}.{}", m.id);
            if lang.has(&extra) {
                defined = true;
                line(lang.get(&extra), &[], own, out);
            }
        }
        defined
    };
    for key in name.keys().0 {
        if group(&format!("{key}.tooltip"), None, &mut out) {
            break;
        }
    }
    // What a tag or component says of every item with it, its numbers from this one.
    let c = content();
    let stack_values = (stack.data != 0).then(|| crate::stack::get(stack.data));
    let stored = stack_values
        .iter()
        .flat_map(|data| data.iter().map(|(comp, _)| *comp));
    let item_values = c.components.of(crate::components::ITEM, stack.item);
    for comp in item_values.chain(stored.filter(|&comp| !c.components.has(crate::components::ITEM, stack.item, comp))) {
        let key = text::lang_key("tagged", &c.components.names[comp as usize]);
        group(&key, Some(comp), &mut out);
    }
    // What it gives, worn or in hand, with each attribute's name (`attribute.<name>`).
    let mut adds = Vec::new();
    c.each_stack_modifier(&stack, |m, _| {
        if c.game.steps.defs[m.step as usize].name == weft_abi::step::ADD {
            adds.push(*m);
        }
    });
    for m in adds {
        let name = &c.game.attributes[m.attr as usize].name;
        let key = text::lang_key("attribute", name);
        let attr = if lang.has(&key) { text::Arg::Key(key) } else { text::Arg::Text(name.clone()) };
        let template = lang.get(if m.worn { "tooltip.modifier.worn" } else { "tooltip.modifier" });
        line(template, &[text::Arg::Text(format!("{:+}", m.amount)), attr], None, &mut out);
    }
    // The effects it gives (a potion's), with their level and how long, as vanilla's.
    let gifts = c
        .components
        .id(weft_abi::comp::GIVES_EFFECTS)
        .and_then(|id| c.components.bytes(crate::components::ITEM, stack.item, id))
        .and_then(weft_abi::data::from_bytes::<Vec<weft_abi::EffectGift>>)
        .unwrap_or_default();
    for g in gifts {
        let Some(d) = c
            .game
            .catalog
            .ids(ek::ENTITY_EFFECT)
            .get(&g.effect)
            .and_then(|&e| c.game.entity_effects.get(e as usize))
        else {
            continue;
        };
        let kind = match d.kind {
            crate::registry::effect_kind::BENEFICIAL => "beneficial",
            crate::registry::effect_kind::HARMFUL => "harmful",
            _ => "neutral",
        };
        let key = format!("tooltip.effect.{kind}{}", if d.instant { ".instant" } else { "" });
        let roman = ["", "", " II", " III", " IV", " V", " VI", " VII", " VIII", " IX", " X"];
        let level = roman
            .get(g.level as usize)
            .map_or_else(|| format!(" {}", g.level), |s| s.to_string());
        let name = text::Arg::Key(format!("effect.{}", d.name.replace(':', ".")));
        line(lang.get(&key), &[name, text::Arg::Text(level), effect_time(g.ticks as u64)], None, &mut out);
    }
    let max = c.durability(&stack);
    if max > 0 {
        let damage = crate::stack::damage(&stack);
        line(lang.get("tooltip.durability"), &[text::Arg::Int((max - damage.min(max)) as i64), text::Arg::Int(max as i64)], None, &mut out);
    }
    if crate::settings::advanced_tooltips() {
        let id = &c.items[stack.item as usize].name;
        line("{color:tooltip_dim}{0}{/}", &[text::Arg::Text(id.clone())], None, &mut out);
        if let Some((ns, _)) = id.split_once(':') {
            line("{#5555ff}{0}{/}", &[text::Arg::Name(text::Name::Mod(ns.to_string()))], None, &mut out);
        }
    }
    tooltip.lines = out;
    for &(owner, callback) in &c.game.tooltips {
        let lines = tooltip.lines.len() as u32;
        let mut args = weft_abi::TooltipArgs { tooltip: (&mut tooltip as *mut Tooltip<'_>).cast(), stack, lines };
        crate::host::invoke(owner, callback, &mut args);
    }
    tooltip.spans()
}

type ModPart = (weft_abi::ModId, weft_abi::Callback);

/// Mods' F3 panels in group order (after the engine's): title key, right side, part, element name.
pub fn mod_debug_groups() -> Vec<(&'static str, bool, ModPart, &'static str)> {
    use weft_abi::hud_anchor as a;
    let mut v: Vec<_> = content()
        .game
        .huds
        .iter()
        .filter(|h| h.anchor == a::DEBUG_LEFT || h.anchor == a::DEBUG_RIGHT)
        .collect();
    v.sort_by_key(|h| h.order);
    v.into_iter()
        .take(9 - DEBUG_GROUPS.len())
        .map(|h| (h.title.as_str(), h.anchor == a::DEBUG_RIGHT, (h.owner, h.cb), h.name.as_str()))
        .collect()
}

fn panel_title(ui: &mut Ui, key: String) {
    let t = ui.text_bound("debug_title", Box::new(move |_: &Ctx| (key.clone(), vec![])));
    if let Some(t) = ui.text_mut(t) {
        t.wrap = false;
    }
}

/// A debug overlay group's panels with the lines `shown` says, each panel dark with a title.
fn debug_group(ui: &mut Ui, i: usize, align: Align, shown: &dyn Fn(&str) -> bool) {
    let panels = DEBUG_GROUPS[i].2;
    // Side by side where they fit (GUI scale 3 in Russian does not), else stacked.
    let style = if ui.size.x >= 640.0 { Style::row().gap(2.0).align(Align::Start) } else { Style::default().gap(2.0).align(align) };
    ui.container(style, |ui| {
        for (title, lines) in panels.iter() {
            if !lines.iter().any(|l| shown(line_id(l.0))) {
                continue;
            }
            ui.container(Style::default().pad(2.0).gap(0.0).align(align), |ui| {
                ui.nodes.last_mut().unwrap().kind = Kind::Container { class: Some("debug_panel".into()) };
                panel_title(ui, title.to_string());
                for (key, f) in lines.iter().filter(|l| shown(line_id(l.0))) {
                    let key = key.to_string();
                    let n = ui.text_bound("debug", Box::new(move |c: &Ctx| (key.clone(), f(c))));
                    if let Some(t) = ui.text_mut(n) {
                        t.wrap = false;
                        t.mono = true;
                    }
                }
            });
        }
    });
}

/// A mod's F3 panel.
fn debug_mod_panel(ui: &mut Ui, title: &str, part: ModPart, align: Align, draw: &dyn Fn(&mut Ui, ModPart)) {
    ui.container(Style::default().pad(2.0).gap(0.0).align(align), |ui| {
        ui.nodes.last_mut().unwrap().kind = Kind::Container { class: Some("debug_panel".into()) };
        panel_title(ui, title.to_string());
        let first = ui.nodes.len();
        draw(ui, part);
        // The engine's panel style for every line: as wide as it needs, digits in cells.
        for n in &mut ui.nodes[first..] {
            if let Kind::Text(t) = &mut n.kind {
                t.wrap = false;
                t.mono = true;
            }
        }
    });
}

/// The help panel: the F3 combinations.
fn debug_help(ui: &mut Ui, groups: u32, align: Align, mods: &[(&'static str, bool, ModPart, &'static str)]) {
    ui.container(Style::default().pad(2.0).gap(0.0).align(align), |ui| {
        ui.nodes.last_mut().unwrap().kind = Kind::Container { class: Some("debug_panel".into()) };
        panel_title(ui, "hud.debug.group.help".into());
        let titles = DEBUG_GROUPS
            .iter()
            .map(|g| g.0)
            .chain(mods.iter().map(|m| m.0));
        for (i, title) in titles.enumerate() {
            let on = groups & (1 << i) != 0;
            let state = if on { "hud.debug.shown" } else { "hud.debug.hidden" };
            let n = ui.text_bound(
                "debug",
                Box::new(move |_: &Ctx| {
                    ("hud.debug.toggle".into(), vec![Arg::Int(i as i64 + 1), Arg::Key(title.to_string()), Arg::Key(state.into())])
                }),
            );
            if let Some(t) = ui.text_mut(n) {
                t.wrap = false;
            }
        }
        for key in ["hud.debug.options", "hud.debug.gamemode", "hud.debug.cubes", "hud.debug.hitboxes", "hud.debug.relight"] {
            let n = ui.text_bound("debug", Box::new(move |_: &Ctx| (key.into(), vec![])));
            if let Some(t) = ui.text_mut(n) {
                t.wrap = false;
            }
        }
    });
}
