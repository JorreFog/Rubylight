//! Home, with a compact Play or Resume row above recent games, favourites, library and PCs.

use super::design_tokens as t;
use super::*;

mod recent;
use recent::RecentCard;

/// Above a shelf's heading, and under the hero before the first one.
const SHELF_GAP: f32 = 16.0;

/// The game Home is about: running, else the last played, else the library's first.
#[derive(Clone, Debug, PartialEq)]
pub(super) struct Hero {
    pub host: u64,
    pub app: u32,
    pub title: String,
}

/// What Home shows, gathered once a frame: the chrome and the ambient need the hero before the page
/// is drawn.
pub(super) struct HomeData {
    /// The merged library: Home shows what of it is not hidden.
    pub library: std::rc::Rc<console::Merged>,
    pub slices: std::rc::Rc<console::HomeSlices>,
    pub hero: Option<Hero>,
}

impl HomeData {
    pub(super) fn gather(launcher: &Launcher, sources: &[Source<'_>]) -> Self {
        let library = launcher.library.get(sources, &launcher.hidden_games);
        let entries = library.shown();
        let slices = launcher.library.home_slices(
            sources,
            &launcher.recents,
            &launcher.favourites,
            &launcher.hidden_games,
            6,
        );
        let hero = slices
            .playing
            .first()
            .map(|p| Hero {
                host: p.host,
                app: p.app_id,
                title: p.title.clone(),
            })
            .or_else(|| {
                slices.recent.first().map(|r| Hero {
                    host: r.host,
                    app: r.app_id,
                    title: r.title.clone(),
                })
            })
            .or_else(|| {
                entries
                    .iter()
                    .find(|e| e.installed())
                    .or(entries.first())
                    .map(|e| {
                        let best = e.best();
                        Hero {
                            host: best.host,
                            app: best.app_id,
                            title: e.title.clone(),
                        }
                    })
            });
        Self {
            library,
            slices,
            hero,
        }
    }
}

/// Memoized Home shelf projection keyed on library generation, view settings, and recents.
struct CachedHomeRow {
    kind: console::RowKind,
    filter: console::LibraryFilter,
    key: String,
    /// Indices into `library.shown()`.
    game_indices: Vec<usize>,
}

struct HomeRowsCache {
    library_gen: u64,
    home_group: HomeGroup,
    home_sort: crate::config::HomeSort,
    home_order: HomeOrder,
    recents: Vec<crate::config::Recent>,
    shown_group: HomeGroup,
    rows: Vec<CachedHomeRow>,
}

fn cached_home_rows(
    ctx: &egui::Context,
    library: &console::Merged,
    sources: &[Source<'_>],
    settings: &Settings,
    recents: &[crate::config::Recent],
) -> std::sync::Arc<HomeRowsCache> {
    let cache_id = Id::unique("home-rows-cache");
    let lib_gen = library.generation();
    if let Some(hit) = ctx.data(|d| d.get_temp::<std::sync::Arc<HomeRowsCache>>(cache_id))
        && hit.library_gen == lib_gen
        && hit.home_group == settings.home_group
        && hit.home_sort == settings.home_sort
        && hit.home_order == settings.home_order
        && hit.recents.as_slice() == recents
    {
        return hit;
    }
    let entries = library.shown();
    let shown_group = console::shown_group(settings.home_group, entries);
    let played = console::Played { sources, recents };
    let built = console::home_rows(
        entries,
        shown_group,
        console::Sort::shown(settings, entries),
        played,
    );
    let rows = built
        .into_iter()
        .map(|row| {
            let key = row.key();
            let game_indices = row
                .games
                .iter()
                .map(|entry| entry_index_in(entries, entry))
                .collect();
            CachedHomeRow {
                kind: row.kind,
                filter: row.filter,
                key,
                game_indices,
            }
        })
        .collect();
    let fresh = std::sync::Arc::new(HomeRowsCache {
        library_gen: lib_gen,
        home_group: settings.home_group,
        home_sort: settings.home_sort,
        home_order: settings.home_order,
        recents: recents.to_vec(),
        shown_group,
        rows,
    });
    ctx.data_mut(|d| d.insert_temp(cache_id, std::sync::Arc::clone(&fresh)));
    fresh
}

impl Launcher {
    pub(super) fn home(
        &mut self,
        ui: &mut Ui,
        view: &View<'_>,
        sources: &[Source<'_>],
        data: HomeData,
        commands: &mut Vec<Command>,
    ) {
        let HomeData {
            library,
            slices,
            hero,
        } = &data;
        let (playing, recent, starred) = (&slices.playing, &slices.recent, &slices.starred);
        let entries = library.shown();
        let home_rows = cached_home_rows(ui.ctx(), library, sources, &self.settings, &self.recents);
        let group = home_rows.shown_group;
        let rows = &home_rows.rows;
        let loading = library_loading(view);
        // Keep the original PC for each recent, even if another PC has the same game.
        let entry_for = |host: u64, app: u32| library.shown_entry_for(host, app);
        let has_cover =
            |host: u64, app: u32| entry_for(host, app).is_some_and(|e| e.cover().is_some());
        let is_hero = |host: u64, app: u32| {
            hero.as_ref()
                .is_some_and(|h| h.host == host && h.app == app)
        };
        let mut recent_shelf = Vec::new();
        for item in playing.iter().filter(|p| !is_hero(p.host, p.app_id)) {
            recent_shelf.push(RecentCard {
                key: format!("continue:{}:{}", item.host, item.app_id),
                host: item.host,
                app: item.app_id,
                title: &item.title,
                entry: entry_for(item.host, item.app_id),
                playing: Some(item.playing),
            });
        }
        for item in recent.iter().filter(|r| !is_hero(r.host, r.app_id)) {
            recent_shelf.push(RecentCard {
                key: format!("recent:{}:{}", item.host, item.app_id),
                host: item.host,
                app: item.app_id,
                title: &item.title,
                entry: entry_for(item.host, item.app_id),
                playing: None,
            });
        }

        let to_top = self.chrome_to_top();
        let this = &mut *self;
        // The whole window scrolls, beneath the chrome; only the words and covers keep the margin.
        let scrolled = page_scroll(ui, "home", to_top, |ui| {
            ui.spacing_mut().item_spacing.y = 0.0;
            let mut first = true;
            // A failed read stays on screen beside the last good data.
            for host in &view.hosts.list {
                if let Some(error) = &host.native.error {
                    ui.label(
                        RichText::new(format!("{}: {}", host.display_name(), tr(error)))
                            .color(ERROR),
                    );
                    ui.add_space(space::XS);
                }
            }
            this.pairing_banner(ui, view);
            if this.setup_card(ui, view) {
                commands.push(Command::SaveSettings);
            }
            // iPhone Duo held sideways: the game at hand left of the fold, the library right of it.
            let columns_at = ui.cursor().top();
            let page = ui.available_rect_before_wrap();
            let gap = safe_area::duo_column_gap(ui.ctx(), ui.ctx().content_rect());
            if let Some(gap) = gap {
                ui.set_max_width(gap.min - page.left());
            }
            let width = ui.available_width();
            let card_w = card_grid_on(ui, CARD_GAP).1;
            this.hero_stage(ui, view, sources, &data, &mut first, commands);
            if hero.is_some() && gap.is_none() {
                ui.add_space(space::S);
                ui.painter().hline(
                    page.x_range(),
                    ui.cursor().top() + 2.0,
                    Stroke::new(1.0, OUTLINE_VARIANT.gamma_multiply(0.65)),
                );
            }
            let mut actions_shown = false;
            // The primary action may be to the right of a whole shelf. Down always
            // moves to its first item, including in List where geometry would skip it.
            if ui.memory(|m| m.has_focus(Id::unique("hero-play")))
                && ui.input(|i| i.key_pressed(Key::ArrowDown))
            {
                let next = recent_shelf
                    .first()
                    .map(|item| item.key.clone())
                    .or_else(|| starred.first().map(favourite_key))
                    .or_else(|| {
                        let row = rows.first()?;
                        let idx = row.game_indices.iter().copied().find(|idx| {
                            this.settings.home_layout != HomeLayout::Rows
                                || row.game_indices.len() == 1
                                || !entries[*idx]
                                    .copies
                                    .iter()
                                    .any(|c| is_hero(c.host, c.app_id))
                        })?;
                        if this.settings.home_layout == HomeLayout::Rows
                            && grid_up_to(width, this.cover_widest()).0 == 1
                        {
                            let whole = rows.len() == 1 && group == HomeGroup::Store;
                            let filtered_len = row
                                .game_indices
                                .iter()
                                .filter(|&&i| {
                                    !entries[i].copies.iter().any(|c| is_hero(c.host, c.app_id))
                                })
                                .count();
                            let effective_len = if row.game_indices.len() > 1 && filtered_len > 0 {
                                filtered_len
                            } else {
                                row.game_indices.len()
                            };
                            if !whole && console::fit_row(effective_len, 1).1 {
                                return Some(format!("all:{}", row.key));
                            }
                        }
                        Some(format!("{}:game:{}", row.key, entries[idx].key))
                    });
                if let Some(next) = next
                    && ui.input_mut(|i| i.consume_key(egui::Modifiers::NONE, Key::ArrowDown))
                {
                    ui.memory_mut(|m| m.move_focus(egui::FocusDirection::None));
                    this.restore_key = Some(next);
                }
            }
            if !recent_shelf.is_empty() {
                this.shelf_head(ui, tr("Recently played"), None, &mut actions_shown);
                // A Duo's screens are narrow enough for the cards to fill the row.
                let widest = if safe_area::duo(ui.ctx()).is_some() {
                    f32::INFINITY
                } else {
                    recent::WIDEST
                };
                let spacing = recent::gap(width);
                let width = recent::card_width(width, recent_shelf.len(), widest);
                ui.horizontal_wrapped(|ui| {
                    ui.spacing_mut().item_spacing = Vec2::splat(spacing);
                    for item in &recent_shelf {
                        if let Some(source) = sources.iter().find(|s| s.id == item.host) {
                            this.recent_card(
                                ui,
                                view,
                                source,
                                item,
                                width,
                                std::mem::take(&mut first),
                                commands,
                            );
                        }
                    }
                });
            }
            let mut beside = gap.map(|gap| {
                let column = Rect::from_min_max(egui::pos2(gap.max, columns_at), page.max);
                ui.new_child(
                    egui::UiBuilder::new()
                        .id_salt("duo-library")
                        .max_rect(column)
                        .layout(Layout::top_down(Align::Min)),
                )
            });
            let left_column = ui;
            let ui = beside.as_mut().unwrap_or(&mut *left_column);
            let width = ui.available_width();
            let (columns, cover_w) =
                grid_up_to(width, POSTER_MAX_W * this.settings.home_card_size.scale());
            if !starred.is_empty() {
                this.shelf_head(ui, tr("Favourites"), None, &mut actions_shown);
                ui.horizontal_wrapped(|ui| {
                    ui.spacing_mut().item_spacing = vec2(POSTER_GAP, GRID_ROW_GAP);
                    for (index, item) in starred.iter().enumerate() {
                        let covered = has_cover(item.host, item.app_id);
                        let art = shown_cover_art(view, item.host, item.app_id, covered);
                        let store_key = entry_for(item.host, item.app_id)
                            .and_then(|e| e.best().store.as_deref());
                        let response = poster_with_store(
                            ui,
                            Id::unique(("cover-in", item.host, item.app_id)),
                            &item.title,
                            art,
                            Badge::None,
                            store_key,
                            cover_w,
                        );
                        if covered {
                            request_cover(ui, view, item.host, item.app_id, &response, commands);
                        }
                        let key = favourite_key(item);
                        let game = entry_for(item.host, item.app_id)
                            .map_or(key.as_str(), |e| e.key.as_str());
                        this.focus_card(&response, &key, game, std::mem::take(&mut first));
                        if response.clicked() {
                            this.open(Screen::Game {
                                host: item.host,
                                app: item.app_id,
                            });
                        }
                        if response.has_focus() && unstar_pressed(ui) {
                            commands.push(Command::ToggleFavourite(item.favourite.clone()));
                            // The focus moves to the next favourite (else the previous), not back to the top.
                            match favourite_neighbour(starred, index) {
                                Some(near) => this.restore_key = Some(near),
                                None => this.focus_screen = true,
                            }
                        }
                        let dots = cover_dots(ui, &response, shelf_image(&response), Badge::None);
                        if let Some(anchor) = menu_request(ui, &response, dots.as_ref()) {
                            this.open_menu(
                                Dialog::GameMenu {
                                    host: item.host,
                                    game: GameTarget::Library {
                                        app: item.app_id,
                                        favourite: true,
                                    },
                                },
                                anchor,
                                key,
                            );
                        }
                    }
                });
            }
            if entries.is_empty() && (loading || hero.is_some()) {
                this.shelf_head(ui, tr("Library"), None, &mut actions_shown);
                if loading {
                    ui.add_space(space::S);
                    loading_covers(ui, tr("Loading the games…"), 1, true, this.cover_widest());
                } else {
                    ui.label(RichText::new(tr("No games to show yet. They appear here once a PC that shares its game library is online.")).color(ON_SURFACE_VARIANT));
                    this.empty_library_way(ui, view, commands);
                }
            }
            // One row per store (or one for the library), as many covers as fit and an All tile for
            // the rest. The Grid view shows each row whole, as does a library of one kind by store.
            let whole = this.settings.home_layout == HomeLayout::Grid
                || (rows.len() == 1 && group == HomeGroup::Store);
            for row in rows {
                let name = match &row.kind {
                    console::RowKind::Store { name, .. } => name.as_str(),
                    console::RowKind::Games => tr("Games"),
                    console::RowKind::Other => tr("Other apps"),
                    console::RowKind::Library => tr("Library"),
                    console::RowKind::Collection { name } => name.as_str(),
                    console::RowKind::NoCollection => tr("No collection"),
                    console::RowKind::Installed => tr("Installed"),
                    console::RowKind::NotInstalled => tr("Not installed"),
                };
                this.shelf_head(ui, name, Some(row), &mut actions_shown);
                // The List layout: every game of the row as a line, under each other.
                if this.settings.home_layout == HomeLayout::List {
                    let now = std::time::SystemTime::now()
                        .duration_since(std::time::UNIX_EPOCH)
                        .map_or(0, |d| d.as_secs());
                    let row_key = row.key.as_str();
                    let want_first = std::mem::take(&mut first);
                    let mut pinned = Vec::with_capacity(3);
                    if want_first
                        && this.focus_screen
                        && this.restore_key.is_none()
                        && !row.game_indices.is_empty()
                    {
                        push_pinned_row(&mut pinned, Some(0));
                    }
                    for wanted in [&this.restore_key, &this.focused_key].into_iter().flatten() {
                        if let Some(rest) = wanted.strip_prefix(row_key)
                            && let Some(game_key) = rest.strip_prefix(":game:")
                            && let Some(pos) = row
                                .game_indices
                                .iter()
                                .position(|&idx| entries[idx].key == game_key)
                        {
                            push_pinned_row(&mut pinned, Some(pos));
                        }
                    }
                    ui.push_id(row_key, |ui| {
                        draw_culled_rows(
                            ui,
                            row.game_indices.len(),
                            LIST_ROW_H + space::XS,
                            &pinned,
                            |ui, idx| {
                                let entry = &entries[row.game_indices[idx]];
                                let line = console::list_line(
                                    entry,
                                    console::last_played(entry, sources, &this.recents),
                                    now,
                                );
                                this.library_line(
                                    ui,
                                    view,
                                    row_key,
                                    entry,
                                    &line,
                                    width.min(LIST_MAX_W),
                                    want_first && idx == 0,
                                    commands,
                                );
                                ui.add_space(space::XS);
                            },
                        );
                    });
                    continue;
                }
                // The hero stands above its own shelf (unless Grid shows every game whole); the count and All still hold it.
                // A shelf that held only the hero keeps it, or it would stand empty under its count.
                let entries_in_row = || row.game_indices.iter().map(|&idx| &entries[idx]);
                let mut games: Vec<&console::Entry> = entries_in_row().collect();
                if this.settings.home_layout != HomeLayout::Grid && games.len() > 1 {
                    games.retain(|e| !e.copies.iter().any(|c| is_hero(c.host, c.app_id)));
                    if games.is_empty() {
                        games.extend(entries_in_row());
                    }
                }
                let (shown, more) = if whole {
                    (games.len(), false)
                } else {
                    console::fit_row(games.len(), columns)
                };
                // What a screen reader says for the tile: whose games it opens, and how many.
                let total_in_row = row.game_indices.len();
                let said = match &row.kind {
                    console::RowKind::Store { name, .. }
                    | console::RowKind::Collection { name } => {
                        trf("All {} games, {}", &[name, &total_in_row])
                    }
                    console::RowKind::Other => trf("All other apps, {}", &[&total_in_row]),
                    console::RowKind::Games
                    | console::RowKind::Library
                    | console::RowKind::NoCollection
                    | console::RowKind::Installed
                    | console::RowKind::NotInstalled => trf("All games, {}", &[&total_in_row]),
                };
                let games = &games[..shown];
                // At one column no cover fits beside the tile: the tile is the row.
                let lines: Vec<&[&console::Entry]> = if games.is_empty() && more {
                    vec![games]
                } else {
                    games.chunks(columns).collect()
                };
                let row_key = row.key.as_str();
                let want_first = std::mem::take(&mut first);
                let mut pinned = Vec::with_capacity(3);
                if want_first
                    && this.focus_screen
                    && this.restore_key.is_none()
                    && !lines.is_empty()
                {
                    push_pinned_row(&mut pinned, Some(0));
                }
                for wanted in [&this.restore_key, &this.focused_key].into_iter().flatten() {
                    if let Some(rest) = wanted.strip_prefix(row_key)
                        && let Some(game_key) = rest.strip_prefix(":game:")
                        && let Some(pos) = games.iter().position(|e| e.key == game_key)
                    {
                        push_pinned_row(&mut pinned, Some(pos / columns));
                    } else if wanted.strip_prefix("all:").is_some_and(|k| k == row_key)
                        && more
                        && !lines.is_empty()
                    {
                        push_pinned_row(&mut pinned, Some(lines.len() - 1));
                    }
                }
                ui.push_id(row_key, |ui| {
                    draw_culled_rows(
                        ui,
                        lines.len(),
                        cover_height(cover_w) + GRID_ROW_GAP,
                        &pinned,
                        |ui, line_idx| {
                            let line = lines[line_idx];
                            ui.horizontal(|ui| {
                                ui.spacing_mut().item_spacing.x = POSTER_GAP;
                                for (col_idx, entry) in line.iter().enumerate() {
                                    this.library_cover(
                                        ui,
                                        view,
                                        Some(row_key),
                                        entry,
                                        cover_w,
                                        want_first && line_idx == 0 && col_idx == 0,
                                        commands,
                                    );
                                }
                                if more && line.len() < columns {
                                    let tile = all_tile(ui, total_in_row, &said, cover_w);
                                    this.focus_item(
                                        &tile,
                                        &format!("all:{row_key}"),
                                        want_first && line_idx == 0 && line.is_empty(),
                                    );
                                    if tile.clicked() {
                                        this.library_filter = row.filter.clone();
                                        this.open(Screen::AllGames);
                                    }
                                }
                            });
                            ui.add_space(GRID_ROW_GAP);
                        },
                    );
                });
            }
            // In two columns the PCs go under the game at hand, where the left one has room: below
            // the library they would start under the screen's edge.
            this.shelf_head(left_column, tr("PCs"), None, &mut actions_shown);
            left_column.horizontal_wrapped(|ui| {
                ui.spacing_mut().item_spacing = Vec2::splat(CARD_GAP);
                for (host, source) in view.hosts.list.iter().zip(sources) {
                    // A PC to pair has no games to speak of yet: its state alone fits the card.
                    let line = if host.paired() {
                        console::host_line(source).text()
                    } else {
                        String::new()
                    };
                    let response = host_card(ui, host, &line, card_w);
                    let key = format!("host:{}", host.id);
                    this.focus_item(&response, &key, std::mem::take(&mut first));
                    if pc_card_clicked(&response, host, this.settings.quick_resume) {
                        host_clicked(host, this.settings.quick_resume, commands);
                    }
                    if let Some(anchor) = menu_request(ui, &response, None) {
                        this.open_menu(Dialog::HostOptions { host: host.id }, anchor, key);
                    }
                }
            });
            if let Some(beside) = beside {
                left_column.advance_cursor_after_rect(beside.min_rect());
            }
        });
        self.page_scrolled = scrolled;
    }

    /// A shelf's heading. The first one on the page also holds Home's own actions at its right.
    fn shelf_head(
        &mut self,
        ui: &mut Ui,
        name: &str,
        row: Option<&CachedHomeRow>,
        actions_shown: &mut bool,
    ) {
        let with_actions = !std::mem::replace(actions_shown, true) && self.home_ready;
        ui.add_space(if with_actions { space::M } else { SHELF_GAP });
        let height = if with_actions {
            48.0
        } else {
            ui.spacing().interact_size.y
        };
        ui.allocate_ui_with_layout(
            vec2(ui.available_width(), height),
            Layout::left_to_right(Align::Center),
            |ui| {
                ui.spacing_mut().item_spacing.x = space::S;
                let compact = ui.available_width() < 500.0;
                let reserve = if !with_actions {
                    0.0
                } else if compact {
                    112.0
                } else {
                    chrome::capsule_width(ui, tr("View"))
                        + chrome::capsule_width(ui, tr("All games"))
                        + space::S
                };
                if let Some(row) = row {
                    self.library_heading(ui, name, row, (ui.available_width() - reserve).max(0.0));
                } else {
                    ui.label(
                        RichText::new(name)
                            .font(bold(t::TYPE_SECTION_SIZE))
                            .color(ON_SURFACE),
                    );
                }
                if with_actions {
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        let size = Size {
                            height: 48.0,
                            pad: 14.0,
                            ..Size::CONTROL
                        };
                        let action = |ui: &mut Ui, icon, label| {
                            if compact {
                                let (rect, _) = ui
                                    .allocate_exact_size(Vec2::splat(size.height), Sense::hover());
                                quiet_icon(
                                    ui,
                                    rect,
                                    Id::unique(("home-shelf", label)),
                                    icon,
                                    label,
                                    true,
                                )
                            } else {
                                button(ui, Some(icon), label, Tone::Quiet, size)
                            }
                        };
                        let view = action(ui, Icon::Sliders, tr("View"));
                        self.focus_item(&view, "home-view", false);
                        if view.clicked() {
                            self.open_menu(
                                Dialog::HomeView,
                                Anchor::Below(view.rect),
                                "home-view".into(),
                            );
                        }
                        let all = action(ui, Icon::Grid, tr("All games"));
                        self.focus_item(&all, "home-all-games", false);
                        if all.clicked() {
                            self.library_filter = console::LibraryFilter::All;
                            self.open(Screen::AllGames);
                        }
                    });
                }
            },
        );
        ui.add_space(if with_actions { space::S } else { space::M });
    }

    /// The store and its count open the same filter as the last tile, even when every game fits.
    fn library_heading(&mut self, ui: &mut Ui, name: &str, row: &CachedHomeRow, width: f32) {
        let store = match &row.kind {
            console::RowKind::Store { id, .. } => Some(store_badges::StoreKind::from_key(Some(id))),
            _ => None,
        };
        let count = row.game_indices.len();
        let number = ui.painter().layout_no_wrap(
            count.to_string(),
            semibold(text::LABEL),
            *ON_SURFACE_VARIANT,
        );
        let badge_w = (number.size().x + 16.0).max(26.0);
        let prefix = if store.is_some() { 30.0 } else { 0.0 };
        let suffix = space::S + badge_w + if store.is_some() { 22.0 } else { 0.0 };
        let mut job = egui::text::LayoutJob::simple_singleline(
            name.to_owned(),
            bold(t::TYPE_SECTION_SIZE),
            *ON_SURFACE,
        );
        job.wrap = egui::text::TextWrapping::truncate_at_width((width - prefix - suffix).max(32.0));
        let title = ui.painter().layout_job(job);
        let (rect, label_response) =
            ui.allocate_exact_size(vec2(prefix + title.size().x + suffix, 26.0), Sense::hover());
        let y = rect.center().y;
        if let Some(kind) = store {
            let key = format!("heading:{}", row.key);
            let hit = rect.expand2(vec2(0.0, 11.0));
            let r = ui
                .interact(hit, Id::unique(&key), Sense::click())
                .on_hover_cursor(egui::CursorIcon::PointingHand);
            r.widget_info(|| {
                egui::WidgetInfo::labeled(
                    egui::Role::Button,
                    true,
                    trf("All {} games, {}", &[&name, &count]),
                )
            });
            self.focus_item(&r, &key, false);
            if r.clicked() {
                self.library_filter = row.filter.clone();
                self.open(Screen::AllGames);
            }
            if r.hovered() {
                ui.painter()
                    .rect_filled(rect.expand(6.0), 12, *SURFACE_HIGH);
            }
            focus_ring(ui, rect.expand(4.0), &r, 12);
            store_badges::paint_glyph(
                ui.painter(),
                Rect::from_center_size(rect.left_center() + vec2(11.0, 0.0), Vec2::splat(22.0)),
                kind,
                *ON_SURFACE,
            );
            let arrow = rect.right_center() - vec2(9.0, 0.0);
            ui.painter().add(egui::Shape::line(
                vec![
                    arrow - vec2(2.5, 5.0),
                    arrow + vec2(2.5, 0.0),
                    arrow + vec2(-2.5, 5.0),
                ],
                Stroke::new(2.0, *ON_SURFACE_VARIANT),
            ));
        } else {
            label_response.widget_info(|| {
                egui::WidgetInfo::labeled(egui::Role::Label, true, format!("{name}, {count}"))
            });
        }
        let label = pos2(rect.left() + prefix, y - title.size().y / 2.0);
        let badge = Rect::from_min_size(
            pos2(label.x + title.size().x + space::S, y - 12.0),
            vec2(badge_w, 24.0),
        );
        ui.painter().galley(label, title, *ON_SURFACE);
        ui.painter().rect_filled(badge, 12, *SURFACE_HIGH);
        ui.painter().galley(
            badge.center() - number.size() / 2.0,
            number,
            *ON_SURFACE_VARIANT,
        );
    }
}

/// The picture of a shelf's cover, without the caption under it.
fn shelf_image(cover: &Response) -> Rect {
    Rect::from_min_size(
        cover.rect.min,
        vec2(cover.rect.width(), cover_height(cover.rect.width())),
    )
}

mod actions;
