//! In-game screens: container menus (built by the mod that registered the menu), death, chat.

use std::cell::RefCell;
use std::rc::Rc;

use winit::keyboard::KeyCode;

use crate::app::{Ctx, Request};
use crate::client::modui;
use crate::content::content;
use crate::input::Key;
use crate::screens::{BuildCx, Screen, back_button, button, label};
use crate::ui::text::{self, Span};
use crate::ui::{Kind, Style, Ui};

pub struct MenuScreen {
    pub kind: u32,
    sign: Rc<RefCell<crate::sign_text::Draft>>,
    /// The status effects (effect, level) its list was built with.
    effects: Vec<(u32, u32)>,
    /// Creative inventory filter and open tab.
    search: Rc<RefCell<String>>,
    tab: Rc<std::cell::Cell<usize>>,
}

impl MenuScreen {
    pub fn new(kind: u32) -> MenuScreen {
        MenuScreen { kind, sign: Default::default(), effects: Vec::new(), search: Default::default(), tab: Default::default() }
    }
}

fn tab_title(cx: &BuildCx, name: &str) -> Vec<Span> {
    text::Name::Tab(name.to_string()).spans(cx.lang, Some(cx.input))
}

fn item_matches(cx: &BuildCx, i: u32, filter: &str) -> bool {
    filter.is_empty()
        || content().items[i as usize]
            .name
            .to_lowercase()
            .contains(filter)
        || text::Name::Item(i)
            .text(cx.lang)
            .to_lowercase()
            .contains(filter)
}

fn search_box(ui: &mut Ui, search: &Rc<RefCell<String>>, id: &str, width: f32, max: usize) {
    let s = search.clone();
    let input = ui.add(
        Kind::Input {
            value: search.borrow().clone(),
            caret: search.borrow().chars().count(),
            max,
            area: None,
            on_change: Some(Rc::new(move |ctx: &mut Ctx, v: &str| {
                *s.borrow_mut() = v.to_string();
                ctx.requests.push(Request::Rebuild);
            })),
        },
        Style::default().h(14.0).w(width),
    );
    ui.set_id(input, id);
}

/// Tab row, search field and the items of the open tab (or of every tab matching the search) as
/// a scrolling grid of creative entries.
fn creative_panel(ui: &mut Ui, cx: &BuildCx, search: &Rc<RefCell<String>>, tab: &Rc<std::cell::Cell<usize>>) {
    let c = content();
    let filter = search.borrow().to_lowercase();
    let open = tab.get().min(c.creative_tabs.len().saturating_sub(1));
    let items: Vec<u32> = if filter.is_empty() {
        c.creative_tabs
            .get(open)
            .map_or(Vec::new(), |t| t.items.clone())
    } else {
        c.creative_tabs
            .iter()
            .flat_map(|t| t.items.iter().copied())
            .filter(|&i| item_matches(cx, i, &filter))
            .collect()
    };
    let grid_w = 9.0 * 18.0 + crate::ui::Scrollbar::ROOM;
    let tabs_per_row = ((grid_w + 1.0) / 21.0) as usize;
    ui.panel("panel", Style::default().pad(7.0).gap(4.0), |ui| {
        ui.container(Style::default().w(grid_w).gap(1.0), |ui| {
            for (row_index, row) in c.creative_tabs.chunks(tabs_per_row).enumerate() {
                ui.container(Style::row().gap(1.0), |ui| {
                    for (column, t) in row.iter().enumerate() {
                        let i = row_index * tabs_per_row + column;
                        let tab = tab.clone();
                        let b = ui.button(
                            "button",
                            Style::default().size(20.0, 20.0).center(),
                            Rc::new(move |ctx: &mut Ctx| {
                                tab.set(i);
                                ctx.requests.push(Request::Rebuild);
                            }),
                            |ui| {
                                use crate::content::CreativeTabIcon;
                                let icon = match &t.icon {
                                    CreativeTabIcon::Item(item) => Kind::Custom { tag: modui::TAG_ICON, data: *item as u64 },
                                    CreativeTabIcon::Texture(texture) => Kind::Image { texture: texture.clone(), color: 0xFFFFFFFF },
                                };
                                ui.add(icon, Style::default().size(16.0, 16.0));
                            },
                        );
                        if let Kind::Button { selected, .. } = &mut ui.nodes[b].kind {
                            *selected = i == open && filter.is_empty();
                        }
                        ui.nodes[b].tooltip = Some(tab_title(cx, &t.name));
                        ui.set_id(b, &format!("creative_tab:{}", t.name));
                    }
                });
            }
        });
        if let Some(t) = c.creative_tabs.get(open).filter(|_| filter.is_empty()) {
            ui.text(tab_title(cx, &t.name), "default");
        }
        search_box(ui, search, "creative_search", 162.0, 32);
        let grid = ui.container(Style::default().h(18.0 * 8.0).scroll(), |ui| {
            for row in items.chunks(9) {
                ui.container(Style::row(), |ui| {
                    for &i in row {
                        ui.add(Kind::Custom { tag: modui::TAG_CREATIVE, data: i as u64 }, Style::default().size(18.0, 18.0));
                    }
                });
            }
        });
        ui.set_id(grid, "creative_grid");
    });
}

/// The place name shared by every menu screen.
pub const MENUS: &str = "core:menus";

const RECIPES: &str = "core:recipes";

/// Whether mods add anything to these places (screen, area).
fn has_parts(places: &[(&str, &str)]) -> bool {
    let c = content();
    places.iter().any(|(s, a)| {
        c.game
            .screen_parts
            .iter()
            .any(|p| p.screen == *s && p.area == *a)
    })
}

fn side_parts(ui: &mut Ui, cx: &BuildCx, places: &[(&str, &str)]) {
    if has_parts(places) {
        ui.container(Style::default().gap(4.0), |ui| {
            for &(screen, area) in places {
                crate::screens::parts(ui, cx, screen, area);
            }
        });
    }
}

/// The status effects shown and their levels.
fn effects_now(client: &crate::client::Client) -> Vec<(u32, u32)> {
    crate::hud::shown_effects(client)
        .iter()
        .map(|f| (f.0, f.1))
        .collect()
}

/// The player's status effects beside its inventory: icons with the time left under them, four
/// a column, the name and level in a tooltip.
fn effects_panel(ui: &mut Ui, cx: &BuildCx) {
    let Some(client) = cx.client else { return };
    let all = crate::hud::shown_effects(client);
    if all.is_empty() {
        return;
    }
    ui.panel(
        "panel",
        Style::row()
            .pad(4.0)
            .gap(3.0)
            .align(crate::ui::Align::Start),
        |ui| {
            for column in all.chunks(4) {
                ui.container(Style::default().gap(3.0), |ui| {
                    for &(effect, level, _) in column {
                        let name = crate::hud::effect_name(cx.lang, effect, level);
                        let cell = ui.container(Style::default().gap(1.0).align(crate::ui::Align::Center), |ui| {
                            let icon = crate::hud::effect_icon(ui, effect);
                            ui.nodes[icon].tooltip = Some(name.clone());
                            // Counted down as it shows, without building the screen again.
                            ui.text_bound(
                                "label",
                                Box::new(move |c: &Ctx| {
                                    let left = c
                                        .client
                                        .as_deref()
                                        .and_then(|cl| {
                                            crate::hud::shown_effects(cl)
                                                .into_iter()
                                                .find(|f| f.0 == effect)
                                        })
                                        .map_or(0, |f| f.2);
                                    ("effect.time".into(), vec![crate::hud::effect_time(left)])
                                }),
                            );
                        });
                        ui.nodes[cell].tooltip = Some(name);
                    }
                });
            }
        },
    );
}

impl Screen for MenuScreen {
    fn name(&self) -> &str {
        "core:menu"
    }

    /// Built again when an effect comes, goes or changes level while it is open.
    fn pointer(&mut self, _cursor: glam::Vec2, _ui: &mut Ui, ctx: &mut Ctx, _hud: &mut crate::hud::Hud) -> bool {
        let c = content();
        let shows = c.game.player_menu == Some(self.kind)
            && !ctx
                .client
                .as_deref()
                .is_some_and(|cl| cl.mode.has(crate::tag_bits::game_mode::CREATIVE_INVENTORY));
        if shows && ctx.client.as_deref().map_or(Vec::new(), effects_now) != self.effects {
            ctx.requests.push(Request::Rebuild);
        }
        false
    }

    fn shows_menu(&self) -> bool {
        true
    }

    fn build(&mut self, ui: &mut Ui, cx: &BuildCx) {
        let c = content();
        ui.root_style(Style::default().stretch());
        if let Some(menu) = cx.client.and_then(|cl| cl.menu.as_ref())
            && let Some(comp) = c.components.id(weft_abi::comp::SIGN_TEXT)
            && c.states
                .get(menu.block as usize)
                .and_then(|state| c.game.block_data.get(&state.block))
                .is_some_and(|def| def.watched.contains(&comp))
        {
            crate::sign_text::editor(ui, cx, menu, &self.sign);
            return;
        }
        let creative = cx
            .client
            .is_some_and(|cl| cl.mode.has(crate::tag_bits::game_mode::CREATIVE_INVENTORY))
            && c.game.player_menu == Some(self.kind);
        ui.panel("overlay", Style::default().grow().center(), |ui| {
            ui.container(Style::row().gap(4.0).align(crate::ui::Align::Start), |ui| {
                if creative {
                    creative_panel(ui, cx, &self.search, &self.tab);
                } else if c.game.player_menu == Some(self.kind) {
                    self.effects = cx.client.map_or(Vec::new(), effects_now);
                    effects_panel(ui, cx);
                }
                if let Some(def) = c.game.menus.get(self.kind as usize) {
                    side_parts(ui, cx, &[(def.name.as_str(), "left"), (MENUS, "left")]);
                    if let Some((by, cb)) = def.screen {
                        let first = ui.nodes.len();
                        modui::build(ui, cx.lang, Some(cx.input), by, cb, cx.client);
                        // What mods add in the top right corner inside the menu's panel: this
                        // menu's place, then every menu's, then the X closing it.
                        let corner = [(def.name.as_str(), "corner"), (MENUS, "corner")];
                        if first < ui.nodes.len() {
                            ui.open_existing(first);
                            ui.container(
                                Style::row()
                                    .gap(1.0)
                                    .at_from([1.0, 0.0], 0.0, 0.0, [1.0, 0.0]),
                                |ui| {
                                    for (screen, area) in corner {
                                        crate::client::modui::parts(ui, cx.lang, Some(cx.input), cx.client, screen, area);
                                    }
                                    crate::screens::close_button(ui, 8.0);
                                },
                            );
                            ui.close();
                        }
                        // The arrows of a menu that makes recipes open them.
                        if !def.recipes.is_empty() {
                            let tip = cx.t("recipes.show", &[]);
                            for n in &mut ui.nodes[first..] {
                                if n.recipes {
                                    n.tooltip = Some(tip.clone());
                                }
                            }
                        }
                    }
                    side_parts(ui, cx, &[(def.name.as_str(), "side"), (MENUS, "side")]);
                }
            });
        });
    }
}

pub struct Death;

impl Screen for Death {
    fn name(&self) -> &str {
        "core:death"
    }

    fn escape_closes(&self) -> bool {
        false
    }

    fn closes_on_respawn(&self) -> bool {
        true
    }

    fn build(&mut self, ui: &mut Ui, cx: &BuildCx) {
        use crate::screens::{button, title};
        ui.root_style(Style::default().stretch());
        ui.panel("death", Style::default().grow().center().gap(12.0), |ui| {
            title(ui, cx, "death.title");
            button(ui, cx, "death.respawn", &[], 200.0, |c| c.requests.push(Request::Respawn));
            button(ui, cx, "menu.save_quit", &[], 200.0, |c| c.requests.push(Request::LeaveWorld));
        });
    }
}

/// The chat's messages: the last 20 in the open chat, otherwise the last 10 of those under ten
/// seconds old (the HUD).
pub fn chat_lines(ui: &mut Ui, client: &crate::client::Client, lang: &crate::ui::lang::Lang, input: &crate::input::Input, open: bool) {
    let now = std::time::Instant::now();
    let look = crate::settings::chat_look();
    let said: Vec<_> = client
        .chat
        .iter()
        .filter(|(s, at)| open || s.alpha(now.duration_since(*at).as_secs_f32()) > 0.0)
        .collect();
    // Over the game, only what fits; a line is about this tall.
    let room = if open { usize::MAX } else { (look.closed_height / 11.0).max(1.0) as usize };
    let fill = (look.dim > 0 && !said.is_empty()).then_some(look.dim as u32);
    let shown = Style {
        fill,
        ..Style::default()
            .gap(1.0)
            .pad(2.0)
            .align(crate::ui::Align::Start)
            .w(look.width)
    };
    // Open it is all there, what doesn't fit going up out of sight for the wheel to bring back.
    // What is below it never moves.
    let style = if open {
        // Room for its bar, for the text to wrap before it.
        let pad = [2.0, 2.0, 2.0 + crate::ui::Scrollbar::ROOM, 2.0];
        Style {
            max_h: look.open_height,
            pad,
            ..shown
                .scroll()
                .justify(crate::ui::Justify::End)
                .self_align(crate::ui::Align::Start)
        }
    } else {
        shown.self_align(crate::ui::Align::Start)
    };
    let lines = ui.container(style, |ui| {
        for (line, at) in said.iter().rev().take(room).rev() {
            // Open it is the history, what is over included.
            let alpha = if open { 1.0 } else { line.alpha(now.duration_since(*at).as_secs_f32()) };
            crate::hud::shown_text(ui, line, alpha, lang, Some(input));
        }
    });
    ui.set_id(lines, "chat_lines");
}

/// Chat input with the recent messages above it and, for commands, completions of the word being
/// typed. Tab takes the highlighted one and further presses go on through the same list; the arrows
/// browse sent lines, or the list once Tab started.
pub struct Chat {
    state: Rc<RefCell<ChatState>>,
}

#[derive(Default)]
struct ChatState {
    text: String,
    completion: Option<crate::commands::Completion>,
    selected: usize,
    /// Position in the sent-lines history while browsing it with the arrows.
    history: Option<usize>,
    /// The text as typed before Tab: further presses go on through its suggestions.
    stem: Option<String>,
}

impl Chat {
    /// Opened with `/` the command list shows at once.
    pub fn new(text: &str, client: Option<&crate::client::Client>) -> Chat {
        let mut st = ChatState::default();
        st.update(text, client);
        Chat { state: Rc::new(RefCell::new(st)) }
    }
}

impl ChatState {
    fn update(&mut self, text: &str, client: Option<&crate::client::Client>) {
        self.text = text.to_string();
        self.selected = 0;
        self.stem = None;
        self.completion = client.and_then(|c| {
            if let Some(line) = text.strip_prefix('/') {
                let mut comp =
                    crate::commands::complete(content(), &c.server_commands, line, &c.players, c.permission, c.player.pos, c.target);
                comp.from += 1;
                return Some(comp);
            }
            let word = text.rsplit(char::is_whitespace).next()?;
            let prefix = word.strip_prefix('@')?.to_lowercase();
            let from = text.len() - word.len();
            let mut suggestions: Vec<_> = c
                .players
                .iter()
                .filter(|p| p.to_lowercase().starts_with(&prefix))
                .map(|p| crate::commands::Suggestion { value: format!("@{p}"), label: None })
                .collect();
            suggestions.sort_by(|a, b| a.value.cmp(&b.value));
            suggestions.dedup();
            Some(crate::commands::Completion { suggestions, from, hint: String::new() })
        });
    }
}

impl Screen for Chat {
    fn name(&self) -> &str {
        "core:chat"
    }

    fn shows_chat(&self) -> bool {
        true
    }

    fn keys_first(&self) -> bool {
        true
    }

    fn build(&mut self, ui: &mut Ui, cx: &BuildCx) {
        let st = self.state.borrow();
        ui.root_style(Style::default().stretch());
        ui.container(
            // The screen's height, however much is in it: what doesn't fit gives way above the line.
            Style { h: crate::ui::Len::Pct(100.0), ..Style::default() }
                .pad(4.0)
                .gap(1.0)
                .justify(crate::ui::Justify::End)
                .stretch(),
            |ui| {
                if let Some(client) = cx.client {
                    chat_lines(ui, client, cx.lang, cx.input, true);
                }
                if let Some(comp) = &st.completion {
                    if !comp.suggestions.is_empty() {
                        // A window of ten around the highlighted suggestion.
                        let first = st.selected.saturating_sub(9);
                        ui.panel(
                            "suggest",
                            Style::default()
                                .pad(2.0)
                                .self_align(crate::ui::Align::Start),
                            |ui| {
                                for (i, s) in comp.suggestions.iter().enumerate().skip(first).take(10) {
                                    let color = cx
                                        .lang
                                        .color(if i == st.selected { "color.suggest" } else { "color.suggest_dim" })
                                        .map(|c| c >> 8);
                                    let display = s
                                        .label
                                        .map_or_else(|| s.value.clone(), |key| format!("{} {}", s.value, cx.lang.get(key)));
                                    ui.text(vec![Span::text(display, color)], "chat");
                                }
                            },
                        );
                    } else if !comp.hint.is_empty() {
                        ui.container(
                            Style::default()
                                .pad(2.0)
                                .self_align(crate::ui::Align::Start),
                            |ui| {
                                ui.text(vec![Span::text(comp.hint.clone(), cx.lang.color("color.suggest_hint").map(|c| c >> 8))], "chat");
                            },
                        );
                    }
                }
                let state = self.state.clone();
                let input = ui.add(
                    Kind::Input {
                        value: st.text.clone(),
                        caret: st.text.chars().count(),
                        max: 256,
                        area: None,
                        on_change: Some(Rc::new(move |ctx: &mut Ctx, v: &str| {
                            let mut s = state.borrow_mut();
                            s.update(v, ctx.client.as_deref());
                            s.history = None;
                            ctx.requests.push(Request::Rebuild);
                        })),
                    },
                    Style::default().h(14.0),
                );
                ui.set_id(input, "chat");
                ui.focused = Some(input);
            },
        );
    }

    fn key(&mut self, key: Key, ctx: &mut Ctx) -> bool {
        let sent = ctx
            .client
            .as_ref()
            .map(|c| c.sent.clone())
            .unwrap_or_default();
        let mut st = self.state.borrow_mut();
        let n = st.completion.as_ref().map_or(0, |c| c.suggestions.len());
        let set = |st: &mut ChatState, text: String, ctx: &mut Ctx| {
            st.update(&text, ctx.client.as_deref());
            ctx.set_input("chat", text);
            ctx.requests.push(Request::Rebuild);
        };
        // Puts the highlighted suggestion of the stem's list into the input, keeping the list.
        let take = |st: &mut ChatState, ctx: &mut Ctx| {
            let stem = st.stem.get_or_insert_with(|| st.text.clone()).clone();
            let comp = st.completion.as_ref().unwrap();
            let text = format!("{}{}", &stem[..comp.from.min(stem.len())], comp.suggestions[st.selected.min(n - 1)].value);
            if n == 1 && text != stem {
                set(st, text, ctx);
                return;
            }
            st.text = text.clone();
            ctx.set_input("chat", text);
            ctx.requests.push(Request::Rebuild);
        };
        match key {
            // Shift+Tab goes back through the list.
            Key::Code(KeyCode::Tab) if n > 0 => {
                let back = ctx.input.mods() & crate::input::SHIFT != 0;
                if st.stem.is_some() {
                    st.selected = if back { (st.selected + n - 1) % n } else { (st.selected + 1) % n };
                } else if back {
                    st.selected = n - 1;
                }
                take(&mut st, ctx);
                true
            }
            Key::Code(KeyCode::ArrowUp | KeyCode::ArrowDown) if n > 0 && st.stem.is_some() => {
                let up = key == Key::Code(KeyCode::ArrowUp);
                st.selected = if up { (st.selected + n - 1) % n } else { (st.selected + 1) % n };
                take(&mut st, ctx);
                true
            }
            Key::Code(KeyCode::ArrowUp | KeyCode::ArrowDown) if !sent.is_empty() => {
                let up = key == Key::Code(KeyCode::ArrowUp);
                // Not in the history yet: down keeps what is being typed.
                if st.history.is_none() && !up {
                    return true;
                }
                let at = match (st.history, up) {
                    (None, true) => Some(sent.len() - 1),
                    (None, false) => None,
                    (Some(i), true) => Some(i.saturating_sub(1)),
                    (Some(i), false) => (i + 1 < sent.len()).then_some(i + 1),
                };
                let text = at.map_or(String::new(), |i| sent[i].clone());
                set(&mut st, text, ctx);
                st.history = at;
                true
            }
            _ => false,
        }
    }
}

/// Which recipes the viewer shows.
#[derive(Clone, Debug, PartialEq)]
pub enum RecipeQuery {
    /// Recipes making the item.
    MadeBy(u32),
    /// Recipes using it.
    UsedIn(u32),
    /// Every recipe of these kinds (a machine's arrow).
    Kinds(Vec<String>),
}

/// Recipes making an item, using it, or of a machine's kinds (NEI style): one tab per kind of
/// recipe, pages of recipes in each. Opened with the recipe/uses keys over any item in a screen
/// or by clicking a machine's arrow; clicking an item in it shows that item's recipes, a tag
/// ingredient the items with the tag.
pub struct RecipeView {
    pub query: RecipeQuery,
    /// (tab, page), kept while the screen rebuilds.
    state: Rc<std::cell::Cell<(usize, usize)>>,
    pages: usize,
}

impl RecipeView {
    pub fn new(query: RecipeQuery) -> RecipeView {
        RecipeView { query, state: Rc::new(std::cell::Cell::new((0, 0))), pages: 1 }
    }

    pub fn item(item: u32, uses: bool) -> RecipeView {
        RecipeView::new(if uses { RecipeQuery::UsedIn(item) } else { RecipeQuery::MadeBy(item) })
    }

    fn turn(state: &std::cell::Cell<(usize, usize)>, pages: usize, by: isize, ctx: &mut Ctx) {
        let (tab, page) = state.get();
        state.set((tab, (page as isize + by).rem_euclid(pages as isize) as usize));
        ctx.requests.push(Request::Rebuild);
    }
}

/// What the cursor points at in a screen: a slot, a creative entry, or an icon (also inside a
/// button, like the recipe viewer's).
pub fn hovered_item(ui: &Ui, client: Option<&crate::client::Client>) -> Option<u32> {
    let h = ui.hovered?;
    let item = |n: usize| match ui.nodes[n].kind {
        Kind::Custom { tag: modui::TAG_SLOT, data } => client
            .and_then(|c| c.menu.as_ref())
            .and_then(|m| m.slots.get(data as usize))
            .map(|s| s.item),
        Kind::Custom { tag: modui::TAG_CREATIVE | modui::TAG_ICON, data } => Some(data as u32),
        Kind::Custom { tag: crate::hud::TAG_HOTBAR, data } => client
            .and_then(|c| c.inventory.get(data as usize))
            .map(|s| s.item),
        Kind::Item { last, .. } => Some(last.0),
        _ => None,
    };
    item(h)
        .or_else(|| ui.nodes[h].children.iter().find_map(|&c| item(c)))
        .filter(|&i| i != 0)
}

/// Recipe numbers per kind the query finds, kinds by name, hidden recipes left out.
fn found_recipes(q: &RecipeQuery) -> Vec<(&'static str, Vec<usize>)> {
    let c = content();
    let (item, flags) = match q {
        RecipeQuery::MadeBy(item) => (*item, weft_abi::recipe_query::OUTPUT),
        RecipeQuery::UsedIn(item) => (*item, weft_abi::recipe_query::INPUT),
        RecipeQuery::Kinds(_) => (0, 0),
    };
    let mut out: Vec<_> = c
        .game
        .recipes
        .iter()
        .filter(|(kind, _)| !matches!(q, RecipeQuery::Kinds(kinds) if !kinds.contains(kind)))
        .filter_map(|(kind, recipes)| {
            let list: Vec<_> = crate::registry::recipe_indices(recipes, &c.components, item, flags).collect();
            (!list.is_empty()).then_some((kind.as_str(), list))
        })
        .collect();
    out.sort_by_key(|(kind, _)| *kind);
    out
}

fn kind_title(cx: &BuildCx, kind: &str) -> Vec<text::Span> {
    text::Name::Recipe(kind.to_string()).spans(cx.lang, Some(cx.input))
}

/// Item standing for a kind on its tab: its first station, or what its first recipe makes.
fn kind_icon(kind: &str) -> u32 {
    let c = content();
    c.game
        .recipe_stations
        .get(kind)
        .and_then(|v| v.first().copied())
        .unwrap_or_else(|| {
            c.game
                .recipes
                .get(kind)
                .and_then(|l| l.first())
                .map_or(0, |r| r.result().item)
        })
}

impl Screen for RecipeView {
    fn name(&self) -> &str {
        RECIPES
    }

    fn pointer(&mut self, cursor: glam::Vec2, ui: &mut Ui, ctx: &mut Ctx, _hud: &mut crate::hud::Hud) -> bool {
        let scroll = ctx.input.scroll();
        if scroll == 0.0 {
            return false;
        }
        if ui.scroll_at(cursor, scroll) {
            return true;
        }
        let steps = scroll.abs().round().max(1.0) as isize;
        Self::turn(&self.state, self.pages, -scroll.signum() as isize * steps, ctx);
        true
    }

    fn build(&mut self, ui: &mut Ui, cx: &BuildCx) {
        let found = found_recipes(&self.query);
        let (mut tab, mut page) = self.state.get();
        tab = tab.min(found.len().saturating_sub(1));
        let (title, args) = match &self.query {
            RecipeQuery::MadeBy(i) => ("recipes.made_by", vec![text::Arg::Name(text::Name::Item(*i))]),
            RecipeQuery::UsedIn(i) => ("recipes.uses", vec![text::Arg::Name(text::Name::Item(*i))]),
            RecipeQuery::Kinds(_) => ("recipes.all", Vec::new()),
        };
        // As many recipes on a page as fit the window.
        let tall = found.get(tab).map_or(1.0, |(kind, _)| recipe_height(kind));
        let room = (cx.size.y - 110.0).max(60.0);
        let per_page = ((room / (tall + 10.0)) as usize).clamp(1, 8);
        let pages = found
            .get(tab)
            .map_or(1, |(_, l)| l.len().div_ceil(per_page))
            .max(1);
        page = page.min(pages - 1);
        self.pages = pages;
        self.state.set((tab, page));
        ui.root_style(Style::default().stretch());
        let body = |ui: &mut Ui| {
            label(ui, cx, title, &args, "title");
            if found.is_empty() {
                label(ui, cx, "recipes.none", &[], "dim");
            }
            ui.container(Style::row().gap(2.0), |ui| {
                for (i, (kind, _)) in found.iter().enumerate() {
                    let state = self.state.clone();
                    let b = ui.button(
                        "button",
                        Style::default().size(22.0, 22.0).center(),
                        Rc::new(move |c: &mut Ctx| {
                            state.set((i, 0));
                            c.requests.push(Request::Rebuild);
                        }),
                        |ui| {
                            ui.add(Kind::Custom { tag: modui::TAG_ICON, data: kind_icon(kind) as u64 }, Style::default().size(16.0, 16.0));
                        },
                    );
                    if let Kind::Button { selected, .. } = &mut ui.nodes[b].kind {
                        *selected = i == tab;
                    }
                    ui.nodes[b].tooltip = Some(kind_title(cx, kind));
                    ui.set_id(b, &format!("tab:{kind}"));
                }
            });
            if let Some((kind, list)) = found.get(tab) {
                let mut style = Style::default().pad(7.0).gap(10.0).min_w(220.0);
                if has_parts(&[(RECIPES, "entry")]) {
                    style = Style { max_h: room, ..style.scroll() };
                }
                let p = ui.panel("panel", style, |ui| {
                    ui.container(Style::row().gap(4.0), |ui| {
                        for &station in content()
                            .game
                            .recipe_stations
                            .get(*kind)
                            .map_or(&[][..], |v| v.as_slice())
                        {
                            ui.add(Kind::Custom { tag: modui::TAG_ICON, data: station as u64 }, Style::default().size(12.0, 12.0));
                        }
                        ui.text(kind_title(cx, kind), "default");
                    });
                    for &r in list.iter().skip(page * per_page).take(per_page) {
                        recipe_entry(ui, cx, kind, r);
                    }
                });
                ui.set_id(p, "recipes");
            }
            ui.container(Style::row().gap(4.0).center(), |ui| {
                let turn = |d: isize| {
                    let state = self.state.clone();
                    Rc::new(move |c: &mut Ctx| {
                        Self::turn(&state, pages, d, c);
                    }) as crate::ui::Action
                };
                let prev = ui.button("button", Style::default().size(20.0, 20.0).center(), turn(-1), |ui| {
                    ui.text(text::plain("<"), "button");
                });
                ui.set_id(prev, "page_prev");
                label(ui, cx, "recipes.page", &[text::Arg::Int(page as i64 + 1), text::Arg::Int(pages as i64)], "default");
                let next = ui.button("button", Style::default().size(20.0, 20.0).center(), turn(1), |ui| {
                    ui.text(text::plain(">"), "button");
                });
                ui.set_id(next, "page_next");
                ui.add(Kind::Container { class: None }, Style::default().w(12.0));
                button(ui, cx, "recipes.items", &[], 70.0, |c| {
                    c.requests
                        .push(Request::Open(Box::new(ItemList::default())))
                });
                button(ui, cx, "recipes.tags", &[], 70.0, |c| c.requests.push(Request::Open(Box::new(TagList::default()))));
                modui::parts(ui, cx.lang, Some(cx.input), cx.client, RECIPES, "buttons");
                back_button(ui, cx, "menu.back", &[], 70.0, |c| c.requests.push(Request::Close));
            });
        };
        ui.panel("overlay", Style::default().grow().center().pad(10.0).gap(6.0), |ui| {
            if has_parts(&[(RECIPES, "left"), (RECIPES, "side")]) {
                ui.container(Style::row().gap(4.0).align(crate::ui::Align::Start), |ui| {
                    side_parts(ui, cx, &[(RECIPES, "left")]);
                    ui.container(Style::default().center().gap(6.0), body);
                    side_parts(ui, cx, &[(RECIPES, "side")]);
                });
            } else {
                body(ui);
            }
        });
    }
}

/// Grid size of a kind's inputs or outputs for recipe `r`: the kind's own, or as many as it has.
fn grid_size(kind: &str, r: &crate::registry::Recipe, outputs: bool) -> (u32, u32) {
    let def = content().game.recipe_kind_defs.get(kind);
    let fixed = def.map_or([0; 2], |d| if outputs { d.output_grid } else { d.input_grid });
    if fixed[0] > 0 && fixed[1] > 0 {
        return (fixed[0], fixed[1]);
    }
    if outputs {
        return (r.outputs.len().max(1) as u32, 1);
    }
    match &r.shaped {
        Some((w, h, _)) => (*w, *h),
        None => {
            let w = (r.inputs.len() as f32).sqrt().ceil().max(1.0) as u32;
            (w, (r.inputs.len() as u32).div_ceil(w).max(1))
        }
    }
}

/// Rough height of one recipe of `kind` in GUI pixels, for sizing pages.
fn recipe_height(kind: &str) -> f32 {
    let c = content();
    let def = c.game.recipe_kind_defs.get(kind);
    let rows = def.map_or(1, |d| d.input_grid[1].max(d.output_grid[1]).max(1));
    let first = c.game.recipes.get(kind).and_then(|l| l.first());
    let rows = first.map_or(rows, |r| {
        rows.max(grid_size(kind, r, false).1)
            .max(grid_size(kind, r, true).1)
    });
    let info = def.is_some_and(|d| d.info.is_some()) as u32 as f32 * 12.0;
    rows as f32 * 18.0 + info + 12.0
}

/// One recipe: the kind's own `display`, or inputs, an arrow and outputs as the kind's grids,
/// with its info line under them.
fn recipe_entry(ui: &mut Ui, cx: &BuildCx, kind: &str, index: usize) {
    let c = content();
    let Some(r) = c.game.recipes.get(kind).and_then(|l| l.get(index)) else { return };
    let def = c.game.recipe_kind_defs.get(kind);
    if let Some((owner, cb)) = def.and_then(|d| d.display.map(|cb| (d.owner, cb))) {
        ui.container(Style::default().gap(2.0), |ui| {
            modui::build_recipe(ui, cx.lang, Some(cx.input), owner, cb, cx.client, kind, index as u32);
            recipe_parts(ui, cx, kind, index);
        });
        return;
    }
    ui.container(Style::default().gap(2.0), |ui| {
        ui.container(Style::row().gap(6.0), |ui| {
            recipe_grid(ui, cx.lang, cx.input, kind, r, false);
            ui.container(Style::default().gap(1.0).center(), |ui| {
                let [w, h] = crate::ui::RECIPE_ARROW;
                ui.add(
                    Kind::Progress { class: "arrow".into(), bind: Box::new(|_: &Ctx| 0.0), value: 0.0, dir: weft_abi::ui_dir::RIGHT },
                    Style::default().size(w, h),
                );
                ui.container(
                    Style::default()
                        .gap(1.0)
                        .center()
                        .at_from([0.5, 1.0], 0.0, 1.0, [0.5, 0.0]),
                    |ui| {
                        if r.shaped.is_none() && grid_size(kind, r, false).0 * grid_size(kind, r, false).1 > 1 {
                            let marker = ui.add(
                                Kind::Image { texture: "core:gui/icon_shapeless".into(), color: 0x808080FF },
                                Style::default().size(9.0, 9.0),
                            );
                            ui.nodes[marker].tooltip = Some(cx.t("recipes.shapeless", &[]));
                        }
                        if r.time > 0 && def.is_none_or(|d| d.info.is_none()) {
                            label(ui, cx, "recipes.time", &[text::Arg::Float(r.time as f64 / crate::world::TPS as f64, 1)], "dim");
                        }
                    },
                );
            });
            recipe_grid(ui, cx.lang, cx.input, kind, r, true);
        });
        if let Some(d) = def.filter(|d| d.info.is_some()) {
            let args = info_args(d, r);
            label(ui, cx, d.info.as_deref().unwrap_or(""), &args, "dim");
        }
        recipe_parts(ui, cx, kind, index);
    });
}

fn recipe_parts(ui: &mut Ui, cx: &BuildCx, kind: &str, index: usize) {
    modui::parts_with_recipe(ui, cx.lang, Some(cx.input), cx.client, RECIPES, "entry", Some((kind, index as u32)));
}

/// The values a kind's info line asks for, from one recipe.
fn info_args(def: &crate::registry::RecipeKindDef, r: &crate::registry::Recipe) -> Vec<text::Arg> {
    let c = content();
    def.info_values
        .iter()
        .map(|name| {
            if name == "time" {
                return text::Arg::Float(r.time as f64 / crate::world::TPS as f64, 1);
            }
            let Some(id) = c.components.id(name) else { return text::Arg::Text(String::new()) };
            let schema = c
                .components
                .schemas
                .get(id as usize)
                .map_or("", String::as_str);
            let b = c
                .components
                .bytes(weft_abi::entry_kind::RECIPE as usize, r.entry, id)
                .unwrap_or(&[]);
            let num = |n: usize| b.get(..n).map(|s| s.to_vec());
            match schema {
                "u32" => num(4).map_or(text::Arg::Int(0), |v| text::Arg::Int(u32::from_le_bytes(v.try_into().unwrap()) as i64)),
                "i32" => num(4).map_or(text::Arg::Int(0), |v| text::Arg::Int(i32::from_le_bytes(v.try_into().unwrap()) as i64)),
                "u64" | "i64" => num(8).map_or(text::Arg::Int(0), |v| text::Arg::Int(i64::from_le_bytes(v.try_into().unwrap()))),
                "f32" => num(4).map_or(text::Arg::Float(0.0, 1), |v| text::Arg::Float(f32::from_le_bytes(v.try_into().unwrap()) as f64, 1)),
                "f64" => num(8).map_or(text::Arg::Float(0.0, 1), |v| text::Arg::Float(f64::from_le_bytes(v.try_into().unwrap()), 1)),
                _ => text::Arg::Text(String::new()),
            }
        })
        .collect()
}

/// A recipe's inputs or outputs as the kind's grid (a 1 x 2 recipe in a crafting table's 3 x 3).
pub fn recipe_grid(
    ui: &mut Ui,
    lang: &crate::ui::lang::Lang,
    input: &crate::input::Input,
    kind: &str,
    r: &crate::registry::Recipe,
    outputs: bool,
) {
    use crate::registry::Ingredient;
    let (cols, rows) = grid_size(kind, r, outputs);
    let cell = |x: u32, y: u32| -> Option<(Ingredient, u32, f32)> {
        if outputs {
            let o = r.outputs.get((y * cols + x) as usize)?;
            return Some((o.what.clone(), o.count, o.chance));
        }
        match &r.shaped {
            Some((w, h, cells)) if x < *w && y < *h => Some((cells[(y * w + x) as usize].clone(), 1, 1.0)),
            Some(_) => None,
            None => {
                let i = (y * cols + x) as usize;
                Some((r.inputs.get(i)?.clone(), r.input_counts.get(i).copied().unwrap_or(1), 1.0))
            }
        }
    };
    ui.container(Style::default().gap(1.0), |ui| {
        for y in 0..rows {
            ui.container(Style::row().gap(1.0), |ui| {
                for x in 0..cols {
                    match cell(x, y) {
                        Some((ing, n, chance)) => recipe_slot(ui, lang, input, &ing, n, chance),
                        None => recipe_slot(ui, lang, input, &Ingredient::Empty, 0, 1.0),
                    }
                }
            });
        }
    });
}

/// An ingredient or result: a slot showing the item (cycling a tag's items) or a fluid; clicking
/// shows the item's recipes, or a tag's items.
pub fn recipe_slot(
    ui: &mut Ui,
    lang: &crate::ui::lang::Lang,
    input: &crate::input::Input,
    ing: &crate::registry::Ingredient,
    count: u32,
    chance: f32,
) {
    use crate::registry::Ingredient;
    let c = content();
    let fmt = |key: &str, args: &[text::Arg]| {
        let tcx = text::Ctx::new(lang, Some(input));
        let mut out = Vec::new();
        text::format(lang.get(key), args, &tcx, &mut out);
        out
    };
    let size = Style::default().size(18.0, 18.0);
    let mut tip: Vec<text::Span>;
    let b = match ing {
        Ingredient::Empty => {
            ui.add(Kind::Container { class: Some("recipe_slot".into()) }, size);
            return;
        }
        Ingredient::Item(_) | Ingredient::Tag(_) | Ingredient::Any(_) => {
            let items: Vec<u32> = match ing {
                Ingredient::Item(i) => vec![*i],
                Ingredient::Any(list) => list.clone(),
                Ingredient::Tag(t) => (1..c.items.len() as u32)
                    .filter(|&i| c.components.has(crate::components::ITEM, i, *t))
                    .collect(),
                _ => Vec::new(),
            };
            if items.is_empty() {
                ui.add(Kind::Container { class: Some("recipe_slot".into()) }, size);
                return;
            }
            let shown = items.clone();
            // A tag only one item has goes straight to that item.
            let tag = if let Ingredient::Tag(t) = ing { Some(*t).filter(|_| items.len() > 1) } else { None };
            let b = ui.button(
                "recipe_slot",
                size,
                Rc::new(move |ctx: &mut Ctx| match tag {
                    Some(t) => ctx
                        .requests
                        .push(Request::Open(Box::new(ItemList { tag: Some(t), ..Default::default() }))),
                    None => {
                        let i = shown[(std::time::UNIX_EPOCH.elapsed().map_or(0, |d| d.as_secs()) as usize) % shown.len()];
                        ctx.requests
                            .push(Request::Open(Box::new(RecipeView::item(i, false))));
                    }
                }),
                |ui| {
                    let list = items.clone();
                    ui.add(
                        Kind::Item {
                            bind: Box::new(move |_: &Ctx| {
                                (list[(std::time::UNIX_EPOCH.elapsed().map_or(0, |d| d.as_secs()) as usize) % list.len()], count)
                            }),
                            last: (items[0], count),
                        },
                        Style::default().size(16.0, 16.0),
                    );
                },
            );
            tip = match tag {
                Some(t) => fmt("recipes.tag", &[text::Arg::Text(c.components.names[t as usize].clone())]),
                None => crate::hud::item_tooltip(lang, input, weft_abi::ItemStack::new(items[0], count.max(1))),
            };
            b
        }
    };
    if chance < 1.0 {
        tip.push(text::Span::text("\n", None));
        tip.extend(fmt("recipes.chance", &[text::Arg::Float(chance as f64 * 100.0, 0)]));
    }
    ui.nodes[b].tooltip = Some(tip);
}

/// Every item tag, with how many items carry it; clicking one lists them.
#[derive(Default)]
pub struct TagList {
    filter: Rc<RefCell<String>>,
}

impl Screen for TagList {
    fn name(&self) -> &str {
        "core:tags"
    }

    fn build(&mut self, ui: &mut Ui, cx: &BuildCx) {
        let c = content();
        let mut tags: Vec<(u32, usize)> = (0..c.components.names.len() as u32)
            .filter(|&t| c.components.is_tag(t))
            .map(|t| {
                (
                    t,
                    (1..c.items.len() as u32)
                        .filter(|&i| c.components.has(crate::components::ITEM, i, t))
                        .count(),
                )
            })
            .filter(|t| t.1 > 0)
            .collect();
        tags.sort_by(|a, b| c.components.names[a.0 as usize].cmp(&c.components.names[b.0 as usize]));
        let filter = self.filter.borrow().to_lowercase();
        tags.retain(|t| {
            c.components.names[t.0 as usize]
                .to_lowercase()
                .contains(&filter)
        });
        ui.root_style(Style::default().stretch());
        ui.panel("overlay", Style::default().grow().center().pad(10.0).gap(6.0), |ui| {
            label(ui, cx, "recipes.tags", &[], "title");
            search_box(ui, &self.filter, "tag_search", 240.0, 48);
            let list = ui.panel(
                "panel",
                Style::default()
                    .pad(7.0)
                    .gap(2.0)
                    .w(240.0)
                    .h(0.0)
                    .grow()
                    .min_h(60.0)
                    .scroll()
                    .stretch(),
                |ui| {
                    for (t, n) in tags {
                        let b = ui.button(
                            "button",
                            Style::row().min_h(20.0).pad_xy(6.0, 4.0).stretch(),
                            Rc::new(move |c: &mut Ctx| {
                                c.requests
                                    .push(Request::Open(Box::new(ItemList { tag: Some(t), ..Default::default() })))
                            }),
                            |ui| {
                                ui.text(text::plain(&format!("#{}", c.components.names[t as usize])), "button");
                                ui.spacer();
                                ui.text(text::plain(&n.to_string()), "button");
                            },
                        );
                        ui.set_id(b, &format!("tag:{}", c.components.names[t as usize]));
                    }
                },
            );
            ui.set_id(list, "tags");
            back_button(ui, cx, "menu.back", &[], 160.0, |c| c.requests.push(Request::Close));
        });
    }
}

/// The items carrying one tag; clicking one shows its recipes.
#[derive(Default)]
pub(crate) struct ItemList {
    tag: Option<u32>,
    filter: Rc<RefCell<String>>,
}

impl Screen for ItemList {
    fn name(&self) -> &str {
        if self.tag.is_some() { "core:tag" } else { "core:items" }
    }

    fn build(&mut self, ui: &mut Ui, cx: &BuildCx) {
        use crate::registry::Ingredient;
        let c = content();
        let filter = self.filter.borrow().to_lowercase();
        let items: Vec<u32> = (1..c.items.len() as u32)
            .filter(|&i| {
                self.tag
                    .is_none_or(|tag| c.components.has(crate::components::ITEM, i, tag))
                    && item_matches(cx, i, &filter)
            })
            .collect();
        ui.root_style(Style::default().stretch());
        ui.panel("overlay", Style::default().grow().center().pad(10.0).gap(6.0), |ui| {
            if let Some(tag) = self.tag {
                ui.text(text::plain(&format!("#{}", c.components.names[tag as usize])), "title");
            } else {
                label(ui, cx, "recipes.items", &[], "title");
            }
            search_box(ui, &self.filter, "item_search", 176.0, 48);
            ui.panel(
                "panel",
                Style::default()
                    .pad(7.0)
                    .gap(1.0)
                    .w(200.0)
                    .h(0.0)
                    .grow()
                    .scroll(),
                |ui| {
                    for row in items.chunks(9) {
                        ui.container(Style::row().gap(1.0), |ui| {
                            for &i in row {
                                recipe_slot(ui, cx.lang, cx.input, &Ingredient::Item(i), 1, 1.0);
                            }
                        });
                    }
                },
            );
            back_button(ui, cx, "menu.back", &[], 160.0, |c| c.requests.push(Request::Close));
        });
    }
}
