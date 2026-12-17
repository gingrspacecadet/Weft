//! UI building for HUD parts and menu screens. Nodes are sent to the engine as they are created;
//! bound values are callbacks the engine polls every frame and redraws only on change.

use crate::abi::{self, ItemStack, Slice, Str, ui_kind as k};
use crate::component::{Component, Value};
use crate::{callback, host};

/// Read-only client state for bindings.
#[derive(Clone, Copy)]
#[repr(transparent)]
pub struct ClientView {
    raw: *mut abi::ClientCtx,
}

static GAME_MODE: Component<u32> = Component::named(abi::comp::GAME_MODE);
static PERMISSION: Component<u32> = Component::named(abi::comp::PERMISSION);

impl ClientView {
    pub(crate) fn from_raw(raw: *mut abi::ClientCtx) -> ClientView {
        ClientView { raw }
    }
    /// The client's actions (`menu_open`, `world_open`, `quit`..), for a button's callback:
    /// a button may drive the client, a binding that only shows a value may not.
    pub fn client(&self) -> crate::Client {
        crate::Client::from_raw(self.raw)
    }
    pub fn player(&self) -> u64 {
        unsafe { (host().client_player)(self.raw) }
    }
    /// The block or entity under the crosshair, as the client uses it for interactions.
    pub fn target(&self) -> Option<abi::Target> {
        let mut target = abi::Target::default();
        (unsafe { (host().client_target)(self.raw, &mut target) } != 0).then_some(target)
    }
    /// Own player's attribute, as the server says. Mods' attributes come too. Unlike
    /// `World::attribute` it takes no entity: the client only has its own player's.
    pub fn attribute(&self, a: &crate::Attribute) -> f64 {
        unsafe { (host().client_attribute)(self.raw, abi::Str::new(a.name())) }
    }
    /// The level of `effect` on the local player, 0 without it (poisoned hearts).
    pub fn effect_level(&self, effect: &crate::EntityEffect) -> u32 {
        unsafe { (host().client_effect_level)(self.raw, effect.id()) }
    }
    /// How charged the next swing is, 0..1: for a bar of your own.
    pub fn swing_strength(&self) -> f32 {
        unsafe { (host().client_swing_strength)(self.raw) }
    }
    /// Ticks left of the item being used.
    pub fn use_ticks_left(&self) -> Option<f32> {
        let left = unsafe { (host().client_use_ticks_left)(self.raw) };
        (left >= 0.0).then_some(left)
    }
    pub fn day_time(&self) -> u64 {
        unsafe { (host().client_day_time)(self.raw) }
    }
    /// The weather's id at the camera (`weathers::RAIN.id()`).
    pub fn weather(&self) -> u32 {
        unsafe { (host().client_weather)(self.raw) }
    }
    /// The player's permission level (`abi::permission`).
    pub fn permission(&self) -> u32 {
        self.component(&PERMISSION).unwrap_or(0)
    }
    /// Own player's synced component. Unlike `World::component` it takes no entity: another
    /// one's is `component_of`.
    pub fn component<T: Value>(&self, c: &Component<T>) -> Option<T> {
        let p = unsafe { (host().client_component)(self.raw, 0, c.id()) };
        (!p.is_null()).then(|| unsafe { std::ptr::read_unaligned(p as *const T) })
    }
    pub fn player_state(&self) -> Option<abi::EntityState> {
        let mut s = abi::EntityState::default();
        (unsafe { (host().client_entity)(self.raw, 0, &mut s) } != 0).then_some(s)
    }
    /// Own inventory slot by index (the engine lays the inventory out from its groups; with the
    /// base game the hotbar comes first).
    pub fn inventory_slot(&self, slot: u32) -> ItemStack {
        unsafe { (host().client_slot)(self.raw, abi::slot_container::INVENTORY, slot) }
    }
    /// The stacks of a group of the own inventory (`hotbar`, `core:equipment`...).
    pub fn inventory_group(&self, name: &str) -> Vec<ItemStack> {
        let mut out = abi::SlotGroup::default();
        if unsafe { (host().player_inventory_group)(Str::new(name), &mut out) } == 0 {
            return Vec::new();
        }
        (out.start..out.start + out.len)
            .map(|i| self.inventory_slot(i))
            .collect()
    }
    /// The local player is in creative mode.
    pub fn creative(&self) -> bool {
        self.game_mode() == abi::game_mode::CREATIVE
    }
    /// The local player's mode spares it damage and hunger: no bars to show.
    pub fn outside_survival(&self) -> bool {
        self.attribute(&crate::attribute::INVULNERABLE) >= 1.0
    }
    /// `abi::game_mode`.
    pub fn game_mode(&self) -> u32 {
        self.component(&GAME_MODE)
            .unwrap_or(abi::game_mode::SURVIVAL)
    }
    /// A block or entity component the server shares with this client (`SYNC_WATCHERS`, or
    /// `SYNC_MENU` while its menu is open).
    pub fn component_of<T: Value>(&self, entity: u64, c: &Component<T>) -> Option<T> {
        if entity == 0 {
            return None;
        }
        let p = unsafe { (host().client_component)(self.raw, entity, c.id()) };
        (!p.is_null()).then(|| unsafe { std::ptr::read_unaligned(p as *const T) })
    }
    /// The instance ID the menu is open on, if any.
    pub fn menu_owner(&self) -> Option<u64> {
        let o = unsafe { (host().client_menu_owner)(self.raw) };
        (o != 0).then_some(o)
    }
    /// A component of what the open menu is on, synced with `SYNC_MENU`, for screens to bind to.
    pub fn menu_component<T: Value>(&self, c: &Component<T>) -> Option<T> {
        self.component_of(self.menu_owner()?, c)
    }
}

/// Text argument for translation templates.
pub enum Arg<'a> {
    /// Shown as it is: never read as a translation or formatting.
    Text(&'a str),
    /// An inline template with rich-text formatting.
    Template(&'a str),
    Key(&'a str),
    Int(i64),
    /// A number with this many decimals.
    Float(f64, u32),
    Item(u32),
    /// A display name, as `{name:..}` writes it: `"item:base:coal"`, `"mod:base"`,
    /// `"block:base:furnace"`, `"key:core:jump"`, `"recipe:base:smelting"`.
    Name(&'a str),
}

/// A stack's tooltip, after the game has assembled its title and description lines.
pub struct Tooltip<'a>(&'a mut abi::TooltipArgs);

impl Tooltip<'_> {
    pub fn stack(&self) -> ItemStack {
        self.0.stack
    }

    pub fn len(&self) -> u32 {
        self.0.lines
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    /// Replace `count` entries starting at `first` with a localized line. Entry 0 is the title.
    /// A blank key removes the selected entries. Zero `count` inserts at `first`.
    pub fn replace(&mut self, first: u32, count: u32, key: &str, args: &[Arg]) {
        let args = raw_args(args);
        self.0.lines = unsafe { (host().tooltip_edit)(self.0.tooltip, first, count, Str::new(key), abi::Slice::new(&args)) };
    }

    pub fn add(&mut self, key: &str, args: &[Arg]) {
        self.replace(self.len(), 0, key, args);
    }

    /// Check the current language and its English fallback without logging missing keys.
    pub fn has_translation(&self, key: &str) -> bool {
        unsafe { (host().tooltip_has_translation)(self.0.tooltip, Str::new(key)) != 0 }
    }

    /// Translate with the language currently drawing this tooltip.
    pub fn translate(&self, key: &str, args: &[Arg]) -> String {
        let args = raw_args(args);
        unsafe {
            (host().tooltip_translate)(self.0.tooltip, Str::new(key), Slice::new(&args))
                .as_str()
                .to_string()
        }
    }

    pub fn clear(&mut self) {
        self.replace(0, self.len(), "", &[]);
    }
}

impl crate::Registry {
    /// Edits item tooltips in menus and the recipe viewer, in mod load order.
    pub fn tooltip(&mut self, f: impl Fn(&mut Tooltip<'_>) + Send + Sync + 'static) {
        let cb = crate::callback(move |args: &mut abi::TooltipArgs| f(&mut Tooltip(args)));
        unsafe { (host().reg_tooltip)(self.raw, cb) }
    }
}

pub(crate) fn raw_args<'a>(args: &'a [Arg<'a>]) -> Vec<abi::UiArg> {
    args.iter()
        .map(|a| match a {
            Arg::Text(s) => abi::UiArg { kind: abi::ui_arg::TEXT, text: Str::new(s), ..abi::UiArg::DEFAULT },
            Arg::Template(s) => abi::UiArg { kind: abi::ui_arg::TEMPLATE, text: Str::new(s), ..abi::UiArg::DEFAULT },
            Arg::Key(s) => abi::UiArg { kind: abi::ui_arg::KEY, text: Str::new(s), ..abi::UiArg::DEFAULT },
            Arg::Int(v) => abi::UiArg { kind: abi::ui_arg::INT, num: *v as f64, ..abi::UiArg::DEFAULT },
            Arg::Float(v, digits) => abi::UiArg { kind: abi::ui_arg::FLOAT, num: *v, digits: *digits, ..abi::UiArg::DEFAULT },
            Arg::Item(v) => abi::UiArg { kind: abi::ui_arg::ITEM, num: *v as f64, ..abi::UiArg::DEFAULT },
            Arg::Name(s) => abi::UiArg { kind: abi::ui_arg::NAME, text: Str::new(s), ..abi::UiArg::DEFAULT },
        })
        .collect()
}

/// How a part is laid out and shown: the same properties the engine's own screens use. Sizes are
/// GUI pixels; `None` = fit content.
#[derive(Clone)]
pub struct S {
    pub width: Option<f32>,
    pub height: Option<f32>,
    /// Percent of the parent instead of pixels.
    pub width_pct: Option<f32>,
    pub height_pct: Option<f32>,
    pub min: [f32; 2],
    pub max_width: f32,
    pub grow: f32,
    pub gap: f32,
    pub pad: f32,
    pub row: bool,
    pub align: u32,
    pub justify: u32,
    /// This part's own `ui_align` in its parent.
    pub self_align: Option<u32>,
    /// `abi::ui_flags`.
    pub flags: u32,
    /// Text size, 1 = normal.
    pub scale: f32,
    /// Style class (`title`, `dim`, `button`, `chat`...), empty for the kind's own.
    pub class: &'static str,
    /// Translation shown while the mouse is over the part, empty for none.
    pub tooltip: String,
    tooltip_args: Vec<ArgBuf>,
}

/// An argument kept until the node is sent.
#[derive(Clone)]
enum ArgBuf {
    Text(String, u32),
    Num(f64, u32, u32),
}

impl Default for S {
    fn default() -> Self {
        S {
            width: None,
            height: None,
            width_pct: None,
            height_pct: None,
            min: [0.0; 2],
            max_width: f32::INFINITY,
            grow: 0.0,
            gap: 0.0,
            pad: 0.0,
            row: false,
            align: abi::ui_align::START,
            justify: abi::ui_justify::START,
            self_align: None,
            flags: 0,
            scale: 1.0,
            class: "",
            tooltip: String::new(),
            tooltip_args: Vec::new(),
        }
    }
}

impl S {
    pub fn row() -> S {
        S { row: true, align: abi::ui_align::CENTER, ..S::default() }
    }
    pub fn column() -> S {
        S::default()
    }
    /// A tooltip over the part (a translation key, with all of rich text).
    pub fn tooltip(self, key: &str) -> S {
        self.tooltip_args(key, &[])
    }
    pub fn tooltip_args(mut self, key: &str, args: &[Arg]) -> S {
        self.tooltip = key.to_string();
        self.tooltip_args = raw_args(args)
            .iter()
            .zip(args)
            .map(|(r, a)| match a {
                Arg::Text(t) | Arg::Template(t) | Arg::Key(t) | Arg::Name(t) => ArgBuf::Text(t.to_string(), r.kind),
                _ => ArgBuf::Num(r.num, r.digits, r.kind),
            })
            .collect();
        self
    }
    pub fn class(mut self, class: &'static str) -> S {
        self.class = class;
        self
    }
    pub fn h(mut self, h: f32) -> S {
        self.height = Some(h);
        self
    }
    pub fn w_pct(mut self, p: f32) -> S {
        self.width_pct = Some(p);
        self
    }
    pub fn h_pct(mut self, p: f32) -> S {
        self.height_pct = Some(p);
        self
    }
    pub fn min_w(mut self, w: f32) -> S {
        self.min[0] = w;
        self
    }
    pub fn min_h(mut self, h: f32) -> S {
        self.min[1] = h;
        self
    }
    pub fn max_w(mut self, w: f32) -> S {
        self.max_width = w;
        self
    }
    /// Its own place across its parent (`abi::ui_align`).
    pub fn self_align(mut self, a: u32) -> S {
        self.self_align = Some(a);
        self
    }
    /// Children scroll (mouse wheel) and are clipped to the part, with a bar when longer.
    pub fn scroll(mut self) -> S {
        self.flags |= abi::ui_flags::SCROLL;
        self
    }
    /// Children scroll, with a narrow bar for a compact panel.
    pub fn scroll_thin(mut self) -> S {
        self.flags |= abi::ui_flags::SCROLL | abi::ui_flags::THIN_SCROLLBAR;
        self
    }
    /// Text on one line.
    pub fn no_wrap(mut self) -> S {
        self.flags |= abi::ui_flags::NO_WRAP;
        self
    }
    /// Text with every glyph in a digit-wide cell, so changing numbers don't move what follows
    /// (`{mono}..{/mono}` does it for a part of a text).
    pub fn mono(mut self) -> S {
        self.flags |= abi::ui_flags::MONO;
        self
    }
    /// Text size (2 for a screen's title).
    pub fn scale(mut self, s: f32) -> S {
        self.scale = s;
        self
    }
    /// A button or slider that can't be used now.
    pub fn disabled(mut self, yes: bool) -> S {
        if yes {
            self.flags |= abi::ui_flags::DISABLED;
        }
        self
    }
    /// A button shown as the chosen one (the open tab).
    pub fn selected(mut self, yes: bool) -> S {
        if yes {
            self.flags |= abi::ui_flags::SELECTED;
        }
        self
    }
    pub fn gap(mut self, g: f32) -> S {
        self.gap = g;
        self
    }
    pub fn pad(mut self, p: f32) -> S {
        self.pad = p;
        self
    }
    pub fn size(mut self, w: f32, h: f32) -> S {
        self.width = Some(w);
        self.height = Some(h);
        self
    }
    pub fn w(mut self, w: f32) -> S {
        self.width = Some(w);
        self
    }
    pub fn grow(mut self) -> S {
        self.grow = 1.0;
        self
    }
    pub fn center(mut self) -> S {
        self.align = abi::ui_align::CENTER;
        self.justify = abi::ui_justify::CENTER;
        self
    }
    /// Children fill the cross axis (rows as wide as the column), so `spacer()`s can center.
    pub fn stretch(mut self) -> S {
        self.align = abi::ui_align::STRETCH;
        self
    }
    pub fn end(mut self) -> S {
        self.justify = abi::ui_justify::END;
        self
    }
}

pub struct Ui {
    raw: *mut abi::UiCtx,
    client: ClientView,
}

impl Ui {
    pub(crate) fn from_raw(ui: *mut abi::UiCtx, client: *mut abi::ClientCtx) -> Ui {
        Ui { raw: ui, client: ClientView { raw: client } }
    }

    /// The recipe currently being built, in a recipe layout or an `entry` part of the viewer.
    pub fn recipe(&self) -> Option<crate::RecipeView> {
        let (mut kind, mut recipe) = (Str::new(""), 0);
        unsafe { ((host().ui_recipe)(self.raw, &mut kind, &mut recipe) != 0).then(|| crate::RecipeView::at(kind.as_str(), recipe)) }
    }
}

pub(crate) fn ui_cb(f: impl Fn(&mut Ui) + Send + Sync + 'static) -> abi::Callback {
    callback(move |a: &mut abi::UiArgs| {
        let mut ui = Ui { raw: a.ui, client: ClientView { raw: a.client } };
        f(&mut ui)
    })
}

/// A node with what it points at, alive until it is sent.
struct Node {
    raw: abi::UiNode,
    _s: S,
    _tip: Vec<abi::UiArg>,
}

impl std::ops::Deref for Node {
    type Target = abi::UiNode;
    fn deref(&self) -> &abi::UiNode {
        &self.raw
    }
}

impl std::ops::DerefMut for Node {
    fn deref_mut(&mut self) -> &mut abi::UiNode {
        &mut self.raw
    }
}

fn node(kind: u32, s: S) -> Node {
    let tip: Vec<abi::UiArg> = s
        .tooltip_args
        .iter()
        .map(|a| match a {
            ArgBuf::Text(t, kind) => abi::UiArg { kind: *kind, text: Str::new(t), ..abi::UiArg::DEFAULT },
            ArgBuf::Num(v, digits, kind) => abi::UiArg { kind: *kind, num: *v, digits: *digits, ..abi::UiArg::DEFAULT },
        })
        .collect();
    let raw = abi::UiNode {
        kind,
        class: Str::new(s.class),
        width: s.width.unwrap_or(f32::NAN),
        height: s.height.unwrap_or(f32::NAN),
        width_pct: s.width_pct.unwrap_or(f32::NAN),
        height_pct: s.height_pct.unwrap_or(f32::NAN),
        min: s.min,
        max_width: s.max_width,
        self_align: s.self_align.unwrap_or(u32::MAX),
        flags: s.flags,
        scale: s.scale,
        grow: s.grow,
        gap: s.gap,
        pad: [s.pad; 4],
        row: s.row as u32,
        align: s.align,
        justify: s.justify,
        data: 0,
        tooltip: Str::new(&s.tooltip),
        tooltip_args: Slice::new(&tip),
        ..abi::UiNode::DEFAULT
    };
    Node { raw, _s: s, _tip: tip }
}

impl Ui {
    pub fn view(&self) -> ClientView {
        self.client
    }

    fn open(&mut self, n: &Node) {
        unsafe { (host().ui_open)(self.raw, &n.raw) }
    }

    fn close(&mut self) {
        unsafe { (host().ui_close)(self.raw) }
    }

    fn with(&mut self, n: Node, f: impl FnOnce(&mut Ui)) {
        self.open(&n);
        f(self);
        self.close();
    }

    fn leaf(&mut self, n: Node) {
        self.open(&n);
        self.close();
    }

    pub fn column(&mut self, s: S, f: impl FnOnce(&mut Ui)) {
        self.with(node(k::CONTAINER, s), f)
    }

    pub fn row(&mut self, s: S, f: impl FnOnce(&mut Ui)) {
        self.with(node(k::CONTAINER, S { row: true, ..s }), f)
    }

    /// A background of class `class` (`gui/<class>.png`, e.g. "panel").
    pub fn panel(&mut self, class: &str, s: S, f: impl FnOnce(&mut Ui)) {
        let mut n = node(k::PANEL, s);
        n.class = Str::new(class);
        self.with(n, f)
    }

    /// Translated text.
    pub fn text(&mut self, key: &str) {
        self.text_args(key, &[])
    }

    pub fn text_args(&mut self, key: &str, args: &[Arg]) {
        self.text_styled(S::default(), key, args)
    }

    /// Text with a class, size, one line, `mono`...: `ui.text_styled(S::column().class("title").scale(2.0), "mymod.title", &[])`.
    pub fn text_styled(&mut self, s: S, key: &str, args: &[Arg]) {
        let a = raw_args(args);
        let mut n = node(k::TEXT, s);
        n.text = Str::new(key);
        n.args = Slice::new(&a);
        self.leaf(n)
    }

    /// Text recomputed every frame; redrawn only when it changes.
    pub fn text_bind(&mut self, f: impl Fn(&ClientView, &mut TextOut) + Send + Sync + 'static) {
        self.text_bind_styled(S::default(), f)
    }

    pub fn text_bind_styled(&mut self, s: S, f: impl Fn(&ClientView, &mut TextOut) + Send + Sync + 'static) {
        let mut n = node(k::TEXT, s);
        n.bind = callback(move |a: &mut abi::UiBindArgs| {
            let view = ClientView { raw: a.client };
            let mut out = TextOut { raw: a.text };
            f(&view, &mut out);
        });
        self.leaf(n)
    }

    /// What mods add to place `area` of a screen or HUD element (`Registry::screen_part`). A screen of your own
    /// that replaces an engine one (`core:title`) keeps other mods' buttons by building its places.
    pub fn screen_parts(&mut self, screen: &str, area: &str) {
        let mut n = node(k::SCREEN_PARTS, S::default());
        n.class = Str::new(screen);
        n.text = Str::new(area);
        self.leaf(n)
    }

    /// In a recipe kind's `display`: the recipe's inputs as the kind's grid.
    pub fn recipe_inputs(&mut self) {
        self.recipe_slot_raw(0, u32::MAX)
    }
    pub fn recipe_outputs(&mut self) {
        self.recipe_slot_raw(1, u32::MAX)
    }
    /// Only input `i`, for layouts that place them apart.
    pub fn recipe_input(&mut self, i: u32) {
        self.recipe_slot_raw(0, i)
    }
    pub fn recipe_output(&mut self, i: u32) {
        self.recipe_slot_raw(1, i)
    }

    fn recipe_slot_raw(&mut self, outputs: u32, i: u32) {
        let mut n = node(k::RECIPE_SLOT, S::default());
        n.data = outputs;
        n.slot = i;
        self.leaf(n)
    }

    /// Every slot of the menu's group `name` (`MenuBuilder::group`), laid out as its grid.
    pub fn group(&mut self, name: &str) {
        self.group_slots(name, 0, u32::MAX)
    }

    /// Only slot `i` of group `name`, for layouts that place a group's slots apart.
    pub fn group_slot(&mut self, name: &str, i: u32) {
        self.group_slots(name, i, 1)
    }

    /// Up to `count` slots of a menu group from `first`, laid out as a grid.
    pub fn group_slots(&mut self, name: &str, first: u32, count: u32) {
        let mut n = node(k::SLOT, S::default());
        n.class = Str::new(name);
        n.slot = first;
        n.count = count;
        self.leaf(n)
    }

    /// The player's inventory and hotbar (`MenuBuilder::player_inventory`), spaced like vanilla,
    /// under the title "Inventory" when `title`.
    pub fn player_inventory(&mut self, title: bool) {
        self.column(S::column().gap(2.0), |ui| {
            if title {
                ui.text("menu.inventory");
            }
            ui.column(S::column().gap(4.0), |ui| {
                ui.group(crate::game::INVENTORY_GROUP);
                ui.group(crate::game::HOTBAR_GROUP);
            });
        });
    }

    /// The open menu's title: what a player named the furnace or chest, else the name of the
    /// block it was opened on, else the translation `menu.<ns>.<name>`.
    pub fn title(&mut self) {
        self.leaf(node(k::TITLE, S::default()))
    }

    /// The player's equipment slots of a menu with `.equipment()`, in a column.
    pub fn equipment(&mut self) {
        self.equipment_slots(0, u32::MAX)
    }

    /// Up to `count` equipment slots from `first`, in a column.
    pub fn equipment_slots(&mut self, first: u32, count: u32) {
        let mut n = node(k::EQUIPMENT, S::default());
        n.slot = first;
        n.count = count;
        self.leaf(n)
    }

    /// The arrow of a menu that makes recipes (`.recipes(..)` on the menu): clicking
    /// it opens them in the recipe viewer. Empty, for a crafting grid.
    pub fn recipe_arrow(&mut self) {
        self.leaf(node(k::RECIPE_ARROW, S::default()))
    }

    /// `recipe_arrow` showing progress (a furnace's cooking).
    pub fn recipe_arrow_bind(&mut self, f: impl Fn(&ClientView) -> f32 + Send + Sync + 'static) {
        let mut n = node(k::RECIPE_ARROW, S::default());
        n.bind = bind_cb(f);
        self.leaf(n)
    }

    /// Progress from any value 0..1; a negative one hides it, like `icons`.
    pub fn progress_bind(&mut self, class: &str, s: S, f: impl Fn(&ClientView) -> f32 + Send + Sync + 'static) {
        self.progress_bind_dir(class, s, abi::ui_dir::RIGHT, f)
    }

    /// Like `progress_bind`, filling in direction `dir` (`abi::ui_dir`).
    pub fn progress_bind_dir(&mut self, class: &str, s: S, dir: u32, f: impl Fn(&ClientView) -> f32 + Send + Sync + 'static) {
        let mut n = node(k::PROGRESS, s);
        n.class = Str::new(class);
        n.bind = bind_cb(f);
        n.dir = dir;
        self.leaf(n)
    }

    /// `count` icons showing a value in half-icon steps (hearts, hunger); a negative value hides
    /// them.
    pub fn icons(&mut self, class: &str, count: u32, f: impl Fn(&ClientView) -> f32 + Send + Sync + 'static) -> Icons<'_> {
        let mut n = node(k::ICONS, S::default());
        n.class = Str::new(class);
        n.count = count;
        n.bind = bind_cb(f);
        Icons { ui: self, node: Some(n), effects: Vec::new() }
    }

    pub fn image(&mut self, texture: &str, w: f32, h: f32) {
        let mut n = node(k::IMAGE, S::default().size(w, h));
        n.text = Str::new(texture);
        self.leaf(n)
    }

    /// The local player's model with what it wears.
    pub fn player_model(&mut self, w: f32, h: f32) {
        self.leaf(node(k::PLAYER_MODEL, S::default().size(w, h)))
    }

    pub fn spacer(&mut self) {
        self.leaf(node(k::SPACER, S::default().grow()))
    }

    pub fn button(&mut self, key: &str, s: S, f: impl Fn(&ClientView) + Send + Sync + 'static) {
        self.button_args(key, &[], s, f)
    }

    /// A button that does something more when clicked twice in a row (a world in a list: once
    /// selects, twice plays).
    pub fn button_double(
        &mut self,
        key: &str,
        s: S,
        f: impl Fn(&ClientView) + Send + Sync + 'static,
        double: impl Fn(&ClientView) + Send + Sync + 'static,
    ) {
        let mut n = node(k::BUTTON, s);
        n.on_click = callback(move |a: &mut abi::UiArgs| f(&ClientView { raw: a.client }));
        n.on_double_click = callback(move |a: &mut abi::UiArgs| double(&ClientView { raw: a.client }));
        if n.class.len == 0 {
            n.class = Str::new("button");
        }
        self.with(n, |ui| ui.text_styled(S::column().class("button").no_wrap(), key, &[]));
    }

    /// A button showing a picture (a texture like `image`'s, `"mymod:gui/sort"`, `w` by `h` GUI
    /// pixels) and nothing else: what it does goes in its tooltip (`S::tooltip`).
    pub fn icon_button(&mut self, texture: &str, w: f32, h: f32, s: S, f: impl Fn(&ClientView) + Send + Sync + 'static) {
        let mut n = node(k::BUTTON, s.size(w + 2.0, h + 2.0).pad(1.0));
        n.on_click = callback(move |a: &mut abi::UiArgs| f(&ClientView { raw: a.client }));
        if n.class.len == 0 {
            n.class = Str::new("button");
        }
        self.with(n, |ui| ui.image(texture, w, h));
    }

    /// A button whose label has arguments (`settings.gui_scale` with the scale).
    pub fn button_args(&mut self, key: &str, args: &[Arg], s: S, f: impl Fn(&ClientView) + Send + Sync + 'static) {
        self.button_data(key, args, s, 0, move |c, _| f(c));
    }

    /// A button with an index or other small value passed to its callback.
    pub fn button_data(&mut self, key: &str, args: &[Arg], s: S, data: u32, f: impl Fn(&ClientView, u32) + Send + Sync + 'static) {
        self.button_content(s, data, f, |ui| ui.text_styled(S::column().class("button").no_wrap(), key, args));
    }

    /// A button with custom content and a small value passed to its callback.
    pub fn button_content(&mut self, s: S, data: u32, f: impl Fn(&ClientView, u32) + Send + Sync + 'static, content: impl FnOnce(&mut Ui)) {
        let mut n = node(k::BUTTON, s);
        n.data = data;
        n.on_click = callback(move |a: &mut abi::UiArgs| f(&ClientView { raw: a.client }, a.data));
        if n.class.len == 0 {
            n.class = Str::new("button");
        }
        self.with(n, content);
    }

    /// A one-line text field starting with `value` (at most `max` characters, 0 for any);
    /// `on_change` gets the text after every edit.
    pub fn input(&mut self, value: &str, max: u32, s: S, on_change: impl Fn(&ClientView, &str) + Send + Sync + 'static) {
        let mut n = node(k::INPUT, s);
        n.text = Str::new(value);
        n.count = max;
        n.on_change = callback(move |a: &mut abi::UiChangeArgs| on_change(&ClientView { raw: a.client }, unsafe { a.text.as_str() }));
        self.leaf(n)
    }

    /// A slider at `value` (0..1, read every frame); `on_change` gets where the player drags it.
    pub fn slider(
        &mut self,
        s: S,
        value: impl Fn(&ClientView) -> f32 + Send + Sync + 'static,
        on_change: impl Fn(&ClientView, f32) + Send + Sync + 'static,
    ) {
        self.make_slider(s, value, on_change, false);
    }

    /// A slider whose bound value is committed once when the pointer is released.
    pub fn slider_on_release(
        &mut self,
        s: S,
        value: impl Fn(&ClientView) -> f32 + Send + Sync + 'static,
        on_release: impl Fn(&ClientView, f32) + Send + Sync + 'static,
    ) {
        self.make_slider(s, value, on_release, true);
    }

    fn make_slider(
        &mut self,
        s: S,
        value: impl Fn(&ClientView) -> f32 + Send + Sync + 'static,
        on_change: impl Fn(&ClientView, f32) + Send + Sync + 'static,
        release: bool,
    ) {
        self.slider_track(
            s,
            &[0.0],
            SliderOptions { release, ..SliderOptions::default() },
            move |c, values| values[0] = value(c),
            move |c, _, v| on_change(c, v),
        );
    }

    /// A range with two ordered handles. The edit reports the endpoint index and its new 0..1 value.
    pub fn range_slider(
        &mut self,
        s: S,
        value: impl Fn(&ClientView) -> [f32; 2] + Send + Sync + 'static,
        on_change: impl Fn(&ClientView, usize, f32) + Send + Sync + 'static,
    ) {
        self.slider_track(
            s,
            &[0.0, 1.0],
            SliderOptions { ordered: true, fill: Some([0, 1]), ..SliderOptions::default() },
            move |c, values| values.copy_from_slice(&value(c)),
            on_change,
        );
    }

    /// A slider track with any number of handles. `values` defines the starting positions and
    /// handle order. `bind` can update all positions at once; an edit names the modified index.
    pub fn slider_track(
        &mut self,
        s: S,
        values: &[f32],
        options: SliderOptions,
        bind: impl Fn(&ClientView, &mut [f32]) + Send + Sync + 'static,
        change: impl Fn(&ClientView, usize, f32) + Send + Sync + 'static,
    ) {
        if values.is_empty() {
            return;
        }
        let mut n = node(k::SLIDER, s);
        n.slider_values = abi::Slice::new(values);
        n.slider_fill = options.fill.unwrap_or([u32::MAX; 2]);
        n.count = options.steps;
        if options.release {
            n.flags |= abi::ui_flags::SLIDER_RELEASE;
        }
        if options.ordered {
            n.flags |= abi::ui_flags::SLIDER_ORDERED;
        }
        if options.snap {
            n.flags |= abi::ui_flags::SLIDER_SNAP;
        }
        n.bind = callback(move |a: &mut abi::UiSliderBindArgs| {
            let values = unsafe { std::slice::from_raw_parts_mut(a.values, a.len) };
            bind(&ClientView { raw: a.client }, values);
        });
        n.on_change = callback(move |a: &mut abi::UiChangeArgs| change(&ClientView { raw: a.client }, a.handle as usize, a.value));
        self.leaf(n);
    }

    /// An item's icon, with `count` under it when above 1.
    pub fn item(&mut self, item: u32, count: u32, s: S) {
        let mut n = node(k::ITEM, s);
        n.data = item;
        n.count = count;
        self.leaf(n)
    }
}

#[derive(Clone, Copy, Debug, Default)]
pub struct SliderOptions {
    /// Steps across the track for arrow keys. Zero uses the default of 100.
    pub steps: u32,
    pub snap: bool,
    pub ordered: bool,
    pub release: bool,
    /// Indices of the two handles marking a highlighted span.
    pub fill: Option<[u32; 2]>,
}

fn bind_cb(f: impl Fn(&ClientView) -> f32 + Send + Sync + 'static) -> abi::Callback {
    callback(move |a: &mut abi::UiBindArgs| {
        a.value = f(&ClientView { raw: a.client });
    })
}

pub struct TextOut {
    raw: *mut abi::UiCtx,
}

impl TextOut {
    pub fn set(&mut self, key: &str, args: &[Arg]) {
        let a = raw_args(args);
        unsafe { (host().ui_text)(self.raw, Str::new(key), Slice::new(&a)) }
    }

    /// Ready text, shown as it is (not a translation).
    pub fn text(&mut self, text: &str) {
        self.set("", &[Arg::Text(text)])
    }
}

/// A row of icons in the making (`Ui::icons`); it goes in as this goes.
pub struct Icons<'a> {
    ui: &'a mut Ui,
    node: Option<Node>,
    effects: Vec<abi::IconEffect>,
}

impl Icons<'_> {
    /// Filling from the right (hunger).
    pub fn from_right(self) -> Self {
        self.dir(abi::ui_dir::LEFT)
    }
    /// Filling in direction `dir` (`abi::ui_dir`).
    pub fn dir(mut self, dir: u32) -> Self {
        if let Some(n) = &mut self.node {
            n.dir = dir;
        }
        self
    }
    /// Jumping about at 4 or less (hearts near the end).
    pub fn shaking(self) -> Self {
        self.shaking_below(4.0)
    }
    /// Jumping about at `value` or less.
    pub fn shaking_below(mut self, value: f32) -> Self {
        if let Some(n) = &mut self.node {
            n.data = value.max(f32::MIN_POSITIVE).to_bits();
        }
        self
    }
    /// Jumping about as much as `f` says (0 still, 1 a pixel, 2 two...): food with no
    /// saturation left, harder when nearly empty.
    pub fn shaking_by(self, f: impl Fn(&ClientView) -> f32 + Send + Sync + 'static) -> Self {
        self.effect(abi::icon_effect::SHAKE, 1.0, Some(Box::new(f)))
    }
    /// What it gains blinks for `secs`, and `<class>_flash` lights it where there is one
    /// (hearts healing).
    pub fn flash_on_gain(self, secs: f32) -> Self {
        self.effect(abi::icon_effect::FLASH_GAIN, secs, None)
    }
    /// What it loses blinks for `secs` (hearts hurt).
    pub fn flash_on_loss(self, secs: f32) -> Self {
        self.effect(abi::icon_effect::FLASH_LOSS, secs, None)
    }
    /// What the row would be at `f`'s value, fading in and out every `secs` (what the held food
    /// would fill, as AppleSkin shows it).
    pub fn preview(self, secs: f32, f: impl Fn(&ClientView) -> f32 + Send + Sync + 'static) -> Self {
        self.effect(abi::icon_effect::PREVIEW, secs, Some(Box::new(f)))
    }
    /// A second row at `f`'s value in `<class>_overlay` icons over this one (saturation).
    pub fn overlay(self, f: impl Fn(&ClientView) -> f32 + Send + Sync + 'static) -> Self {
        self.effect(abi::icon_effect::OVERLAY, 0.0, Some(Box::new(f)))
    }
    /// While `f` is above 0 a wave runs along the row, `pixels` high (hearts regenerating).
    pub fn wave_while(self, pixels: f32, f: impl Fn(&ClientView) -> f32 + Send + Sync + 'static) -> Self {
        self.effect(abi::icon_effect::WAVE, pixels, Some(Box::new(f)))
    }
    /// The halves the row holds, `f`'s value (none: twice the count): past the count more rows
    /// go on above, closer the more there are (hearts past twenty health).
    pub fn max_by(self, f: impl Fn(&ClientView) -> f32 + Send + Sync + 'static) -> Self {
        self.effect(abi::icon_effect::MAX, 0.0, Some(Box::new(f)))
    }
    /// Any `abi::icon_effect` by `f`'s value (none: 1).
    pub fn effect(mut self, kind: u32, amount: f32, f: Option<Box<dyn Fn(&ClientView) -> f32 + Send + Sync>>) -> Self {
        let bind = f.map_or(abi::Callback::NONE, |f| bind_cb(move |c| f(c)));
        self.effects
            .push(abi::IconEffect { kind, bind, amount, class: Str::EMPTY });
        self
    }
    /// Drawn in `class`'s icons instead while `f` is above 0 (food turned green by hunger).
    pub fn look_while(mut self, class: &'static str, f: impl Fn(&ClientView) -> f32 + Send + Sync + 'static) -> Self {
        self.effects
            .push(abi::IconEffect { kind: abi::icon_effect::LOOK, bind: bind_cb(f), amount: 0.0, class: Str::new(class) });
        self
    }
}

impl Drop for Icons<'_> {
    fn drop(&mut self) {
        if let Some(mut n) = self.node.take().filter(|_| !std::thread::panicking()) {
            // The engine copies the effects while this call lasts.
            n.effects = Slice::new(&self.effects);
            self.ui.leaf(n);
        }
    }
}
