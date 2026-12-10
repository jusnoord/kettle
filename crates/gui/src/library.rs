//! Library tab: a "Continue playing" strip, the cover grid (pinned games first) and
//! the game detail panel.
//!
//! The grid is virtualized: only rows near the viewport are built, and covers and
//! ProtonDB badges are fetched only for those rows. Decoded covers far from the
//! viewport are dropped to keep memory flat.

use std::ops::Range;

use iced::widget::{
    button, column, container, image, progress_bar, responsive, row, scrollable, space, stack, text, text_input,
};
use iced::{Alignment, Background, Border, Color, ContentFit, Element, Font, Length, Shadow, Task, Vector};
use kettle_core::backends::JobKind;
use kettle_core::playtime::relative_time;
use kettle_core::steam::library::{InstalledGame, TargetOs, unix_now};

use crate::widgets::{self, ERROR, MUTED};
use crate::{App, Cover, Message, Owned, Tab};

const CARD_W: f32 = 150.0;
const COVER_H: f32 = 225.0;
/// Card content: 6 pad + cover + 6 + 34 name + 6 + ~22 pill row + 6 pad, plus slack.
const CARD_H: f32 = 314.0;
const SPACING: f32 = 14.0;
const ROW_H: f32 = CARD_H + SPACING;
const PAD: f32 = 20.0;
const PANEL_W: f32 = 360.0;
/// Covers are decoded at 1.5x card size so they stay sharp on scaled displays.
const COVER_SCALE: f32 = 1.5;
/// Upper bound on decoded covers kept in memory (~300 KB each, plus the GPU copy).
const MAX_COVERS: usize = 64;
/// Upper bound on decoded header images (~400 KB each).
const MAX_HEADERS: usize = 12;

/// "Continue playing" capsules (header art is 460x215).
const CAPSULE_W: f32 = 230.0;
const CAPSULE_H: f32 = 107.5;
const RECENT_MAX: usize = 8;
/// Height of the strip including its title and gap below.
const STRIP_H: f32 = 28.0 + CAPSULE_H + 46.0 + 18.0;
/// Height of the "All games" title above the grid.
const GRID_TITLE_H: f32 = 30.0;

pub fn cover_pixels() -> (u32, u32) {
    ((CARD_W * COVER_SCALE) as u32, (COVER_H * COVER_SCALE) as u32)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Show {
    #[default]
    All,
    Installed,
    Pinned,
}

#[derive(Debug, Clone)]
pub enum Msg {
    Filter(String),
    Show(Show),
    Select(u32),
    Scrolled { y: f32, w: f32, h: f32 },
    Install(u32),
    Cancel(u32),
    Update(u32),
    Verify(u32),
    AskUninstall(u32),
    ConfirmUninstall(u32),
    AbortUninstall,
    OpenFolder(u32),
    TogglePin(u32),
    ToggleManage,
    ToggleLaunch,
}

pub struct State {
    filter: String,
    show: Show,
    selected: Option<u32>,
    scroll_y: f32,
    view_w: f32,
    view_h: f32,
    confirm_uninstall: Option<u32>,
    manage_open: bool,
    launch_open: bool,
}

impl Default for State {
    fn default() -> Self {
        Self {
            filter: String::new(),
            show: Show::All,
            selected: None,
            scroll_y: 0.0,
            view_w: 760.0,
            view_h: 650.0,
            confirm_uninstall: None,
            manage_open: false,
            launch_open: false,
        }
    }
}

/// A game in the library grid.
pub struct Entry<'a> {
    pub appid: u32,
    pub name: &'a str,
    /// Minutes, Steam's count plus sessions Steam didn't see.
    pub playtime: u64,
    /// Unix seconds, 0 = never.
    pub last_played: u64,
    pub pinned: bool,
    pub installed: Option<&'a InstalledGame>,
}

fn columns(width: f32) -> usize {
    (((width - 2.0 * PAD + SPACING) / (CARD_W + SPACING)).floor() as usize).max(1)
}

/// Rows (with a margin) intersecting the viewport. `top` is the space above the grid.
fn visible_rows(scroll_y: f32, view_h: f32, top: f32, total_rows: usize, margin: usize) -> Range<usize> {
    let y = scroll_y - top;
    let first = (y.max(0.0) / ROW_H).floor() as usize;
    let last = ((y + view_h).max(0.0) / ROW_H).ceil() as usize + 1;
    first.saturating_sub(margin).min(total_rows)..(last + margin).min(total_rows)
}

impl App {
    pub fn entries(&self) -> Vec<Entry<'_>> {
        let filter = self.library.filter.trim().to_lowercase();
        let play = |appid: u32| self.playtime.games.get(&appid).copied().unwrap_or_default();
        let mut out: Vec<Entry<'_>> = Vec::new();
        if let Owned::Loaded(games) = &self.owned {
            out.extend(games.iter().map(|g| {
                let p = play(g.appid);
                Entry {
                    appid: g.appid,
                    name: &g.name,
                    playtime: g.playtime_forever + p.minutes_untracked_by_steam,
                    last_played: g.rtime_last_played.max(p.last_played),
                    pinned: self.settings.pinned.contains(&g.appid),
                    installed: self.installed.games.get(&g.appid),
                }
            }));
        }
        // Installed games missing from the owned list (no API key yet, free weekends…).
        for g in self.installed.games.values() {
            if !out.iter().any(|e| e.appid == g.appid) {
                let p = play(g.appid);
                out.push(Entry {
                    appid: g.appid,
                    name: &g.name,
                    playtime: p.minutes_total,
                    last_played: p.last_played,
                    pinned: self.settings.pinned.contains(&g.appid),
                    installed: Some(g),
                });
            }
        }
        out.retain(|e| {
            let shown = match self.library.show {
                Show::All => true,
                Show::Installed => e.installed.is_some(),
                Show::Pinned => e.pinned,
            };
            shown && (filter.is_empty() || e.name.to_lowercase().contains(&filter))
        });
        out.sort_by_cached_key(|e| (!e.pinned, e.name.to_lowercase()));
        out
    }

    /// Most recently played games for the strip (only on the unfiltered view).
    fn recent(&self) -> Vec<u32> {
        if self.library.show != Show::All || !self.library.filter.trim().is_empty() {
            return Vec::new();
        }
        let mut e: Vec<(u64, u32)> =
            self.entries().iter().filter(|e| e.last_played > 0).map(|e| (e.last_played, e.appid)).collect();
        e.sort_by(|a, b| b.cmp(a));
        e.into_iter().take(RECENT_MAX).map(|(_, id)| id).collect()
    }

    fn grid_top(&self) -> f32 {
        if self.recent().is_empty() { 0.0 } else { STRIP_H + GRID_TITLE_H }
    }

    /// Fetch covers/badges for visible cards; drop far-away covers.
    pub fn request_visible(&mut self) -> Task<Message> {
        let cols = columns(self.library.view_w);
        let ids: Vec<u32> = self.entries().iter().map(|e| e.appid).collect();
        let total_rows = ids.len().div_ceil(cols);
        let top = self.grid_top();
        let near = visible_rows(self.library.scroll_y, self.library.view_h, top, total_rows, 1);
        let wanted: Vec<u32> = ids[near.start * cols..(near.end * cols).min(ids.len())].to_vec();

        if self.covers.len() > MAX_COVERS {
            let keep = visible_rows(self.library.scroll_y, self.library.view_h, top, total_rows, 2);
            let keep: std::collections::HashSet<u32> =
                ids[keep.start * cols..(keep.end * cols).min(ids.len())].iter().copied().collect();
            let selected = self.library.selected;
            self.covers.retain(|id, c| matches!(c, Cover::Loading) || keep.contains(id) || Some(*id) == selected);
        }

        let recent = self.recent();
        if self.headers.len() > MAX_HEADERS && self.tab == Tab::Library {
            let selected = self.library.selected;
            self.headers.retain(|id, h| matches!(h, Cover::Loading) || recent.contains(id) || Some(*id) == selected);
        }
        let mut tasks = Vec::new();
        for id in recent {
            tasks.extend(self.fetch_header(id));
        }
        for id in wanted {
            tasks.extend(self.fetch_cover(id));
            tasks.extend(self.fetch_badge(id));
        }
        Task::batch(tasks)
    }

    fn game_name(&self, appid: u32) -> String {
        self.entries()
            .iter()
            .find(|e| e.appid == appid)
            .map(|e| e.name.to_string())
            .or_else(|| self.installed.games.get(&appid).map(|g| g.name.clone()))
            .unwrap_or_else(|| format!("App {appid}"))
    }

    /// Open the launch-settings section (e.g. when the executable must be picked).
    pub fn library_open_launch_settings(&mut self) {
        self.library.launch_open = true;
    }

    pub fn update_library(&mut self, msg: Msg) -> Task<Message> {
        match msg {
            Msg::Filter(f) => {
                self.library.filter = f;
                self.library.scroll_y = 0.0;
                self.request_visible()
            }
            Msg::Show(s) => {
                self.library.show = s;
                self.library.scroll_y = 0.0;
                self.request_visible()
            }
            Msg::Select(id) => {
                self.tab = Tab::Library;
                self.library.selected = Some(id);
                self.library.confirm_uninstall = None;
                let cover = self.fetch_cover(id).unwrap_or_else(Task::none);
                let badge = self.fetch_badge(id).unwrap_or_else(Task::none);
                let store = self.want_items([id]);
                Task::batch([cover, badge, store, self.select_game(id)])
            }
            Msg::Scrolled { y, w, h } => {
                self.library.scroll_y = y;
                self.library.view_w = w;
                self.library.view_h = h;
                self.request_visible()
            }
            Msg::Install(id) => {
                let name = self.game_name(id);
                self.install(id, name)
            }
            Msg::Cancel(id) => {
                self.cancel(id);
                Task::none()
            }
            Msg::Update(id) | Msg::Verify(id) => {
                let kind = if matches!(msg, Msg::Verify(_)) { JobKind::Verify } else { JobKind::Update };
                let Some(g) = self.installed.games.get(&id) else {
                    return Task::none();
                };
                if self.is_busy(id) || self.running.contains_key(&id) {
                    return Task::none();
                }
                let target = crate::Target { appid: id, name: g.name.clone(), kind, os: g.os, dir: g.dir.clone() };
                self.job_errors.remove(&id);
                self.plan(target)
            }
            Msg::AskUninstall(id) => {
                self.library.confirm_uninstall = Some(id);
                Task::none()
            }
            Msg::AbortUninstall => {
                self.library.confirm_uninstall = None;
                Task::none()
            }
            Msg::ConfirmUninstall(id) => {
                self.library.confirm_uninstall = None;
                self.uninstall(id)
            }
            Msg::OpenFolder(id) => {
                let Some(g) = self.installed.games.get(&id) else {
                    return Task::none();
                };
                match std::process::Command::new("xdg-open").arg(&g.dir).spawn() {
                    Ok(mut child) => {
                        // Reap it so it doesn't linger as a zombie.
                        std::thread::spawn(move || child.wait());
                    }
                    Err(e) => self.notice = Some(format!("Could not open the folder: {e}")),
                }
                Task::none()
            }
            Msg::TogglePin(id) => {
                if !self.settings.pinned.remove(&id) {
                    self.settings.pinned.insert(id);
                }
                self.save_settings();
                self.request_visible()
            }
            Msg::ToggleManage => {
                self.library.manage_open = !self.library.manage_open;
                Task::none()
            }
            Msg::ToggleLaunch => {
                self.library.launch_open = !self.library.launch_open;
                Task::none()
            }
        }
    }

    pub fn view_library(&self) -> Element<'_, Message> {
        let entries = self.entries();
        let count = entries.len();
        let lib = |m: Msg| Message::Library(m);

        let seg = |label: &'static str, s: Show| {
            button(text(label).size(13))
                .padding([5, 12])
                .style(widgets::chip(self.library.show == s))
                .on_press(lib(Msg::Show(s)))
        };
        let mut header = row![
            seg("All", Show::All),
            seg("Installed", Show::Installed),
            seg("Pinned", Show::Pinned),
            space().width(8),
            text(format!("{count} games")).size(12).color(widgets::FAINT),
            space::horizontal(),
            text_input("Filter…", &self.library.filter)
                .on_input(move |f| lib(Msg::Filter(f)))
                .padding([6, 10])
                .size(13)
                .width(Length::Fixed(220.0))
                .style(widgets::input),
        ]
        .spacing(4)
        .align_y(Alignment::Center);
        if matches!(self.owned, Owned::Loaded(_)) {
            header = header.push(
                button(text("Refresh").size(12)).padding([6, 10]).style(widgets::ghost).on_press(Message::RefreshOwned),
            );
        }
        let status: Option<Element<'_, Message>> = match &self.owned {
            Owned::NotConfigured => Some(
                container(
                    row![
                        text("Add your Steam Web API key and profile to see every game you own.").size(13).width(Length::Fill),
                        button(text("Open Settings").size(12))
                            .padding([5, 12])
                            .style(widgets::solid(widgets::ACCENT))
                            .on_press(Message::Tab(Tab::Settings)),
                    ]
                    .spacing(12)
                    .align_y(Alignment::Center),
                )
                .padding([10, 14])
                .style(widgets::boxed)
                .into(),
            ),
            Owned::Loading => Some(text("Loading your games…").size(13).color(MUTED).into()),
            Owned::Failed(e) => Some(
                row![
                    text(format!("Could not load owned games: {e}")).size(13).color(ERROR),
                    button(text("Retry").size(12)).style(widgets::ghost).on_press(Message::RefreshOwned),
                ]
                .spacing(12)
                .align_y(Alignment::Center)
                .into(),
            ),
            Owned::Loaded(_) => None,
        };

        let grid = responsive(move |size| self.view_grid(&entries, size.width, size.height));
        let mut left = column![header].spacing(10).padding(iced::Padding { top: 14.0, right: PAD, bottom: 6.0, left: PAD });
        if let Some(s) = status {
            left = left.push(s);
        }
        let left = column![left, grid].width(Length::Fill);

        row![left, self.view_detail()].into()
    }

    fn view_grid<'a>(&'a self, entries: &[Entry<'a>], width: f32, height: f32) -> Element<'a, Message> {
        let cols = columns(width);
        let total_rows = entries.len().div_ceil(cols);
        let recent = self.recent();
        let top = if recent.is_empty() { 0.0 } else { STRIP_H + GRID_TITLE_H };
        let rows = visible_rows(self.library.scroll_y, height, top, total_rows, 2);

        let mut grid = column![];
        if !recent.is_empty() {
            grid = grid.push(self.view_recent(&recent, width));
            grid = grid.push(
                container(widgets::label("ALL GAMES")).height(Length::Fixed(GRID_TITLE_H)).align_y(Alignment::Start),
            );
        }
        grid = grid.push(space().height(Length::Fixed(rows.start as f32 * ROW_H)));
        for r in rows.clone() {
            let cards = entries[r * cols..((r + 1) * cols).min(entries.len())].iter().map(|e| self.view_card(e));
            grid = grid.push(container(row(cards).spacing(SPACING)).height(Length::Fixed(ROW_H)));
        }
        grid = grid.push(space().height(Length::Fixed((total_rows - rows.end) as f32 * ROW_H)));
        if entries.is_empty() {
            let msg = match self.library.show {
                Show::Pinned => "Nothing pinned yet. Pin games from their detail panel to keep them on top.",
                Show::Installed => "No installed games.",
                Show::All => "No games match.",
            };
            grid = grid.push(text(msg).size(13).color(MUTED));
        }

        scrollable(container(grid).padding(iced::Padding { top: 8.0, right: PAD, bottom: PAD, left: PAD }))
            .on_scroll(|v| {
                let b = v.bounds();
                Message::Library(Msg::Scrolled { y: v.absolute_offset().y, w: b.width, h: b.height })
            })
            .width(Length::Fill)
            .height(Length::Fill)
            .into()
    }

    /// "Continue playing": wide capsules with when each game was last played.
    fn view_recent(&self, recent: &[u32], width: f32) -> Element<'_, Message> {
        let fit = (((width - 2.0 * PAD + SPACING) / (CAPSULE_W + SPACING)).floor() as usize).max(1);
        let now = unix_now();
        let entries = self.entries();
        let caps = recent.iter().take(fit).filter_map(|&appid| {
            let e = entries.iter().find(|e| e.appid == appid)?;
            let art: Element<'_, Message> = match self.headers.get(&appid) {
                Some(Cover::Ready(h)) => image(h.clone())
                    .width(Length::Fixed(CAPSULE_W))
                    .height(Length::Fixed(CAPSULE_H))
                    .content_fit(ContentFit::Cover)
                    .border_radius(8)
                    .into(),
                _ => placeholder(e.name, CAPSULE_W, CAPSULE_H),
            };
            let running = self.running.contains_key(&appid);
            let sub = if running { "Playing now".to_string() } else { relative_time(e.last_played, now) };
            let card = column![
                art,
                text(self.game_name(appid)).size(13),
                text(sub).size(11).color(if running { widgets::PLAY } else { widgets::FAINT }),
            ]
            .spacing(5)
            .width(Length::Fixed(CAPSULE_W));
            Some(card_button(card.into(), self.library.selected == Some(appid), Msg::Select(appid)))
        });
        column![
            container(widgets::label("CONTINUE PLAYING")).height(Length::Fixed(28.0)),
            row(caps).spacing(SPACING),
            space().height(Length::Fixed(18.0)),
        ]
        .height(Length::Fixed(STRIP_H))
        .into()
    }

    fn cover<'a>(&'a self, appid: u32, name: &'a str, w: f32, h: f32) -> Element<'a, Message> {
        match self.covers.get(&appid) {
            Some(Cover::Ready(handle)) => image(handle.clone())
                .width(Length::Fixed(w))
                .height(Length::Fixed(h))
                .content_fit(ContentFit::Cover)
                .border_radius(8)
                .into(),
            _ => placeholder(name, w, h),
        }
    }

    fn view_card<'a>(&'a self, e: &Entry<'a>) -> Element<'a, Message> {
        let appid = e.appid;
        let status: Element<'a, Message> = if let Some(a) = self.active.as_ref().filter(|a| a.job.appid == appid) {
            let f = a.progress.as_ref().and_then(|p| p.fraction).unwrap_or(0.0);
            progress_bar(0.0..=1.0, f).girth(4).style(widgets::progress).into()
        } else if self.running.contains_key(&appid) {
            text("Playing").size(11).color(widgets::PLAY).into()
        } else if self.is_busy(appid) {
            text("Queued").size(11).color(MUTED).into()
        } else {
            match e.installed {
                Some(g) if g.complete => text("Installed").size(11).color(widgets::OK).into(),
                Some(_) => text("Incomplete").size(11).color(widgets::WARNING).into(),
                None => space().into(),
            }
        };
        let mut art = stack![self.cover(appid, e.name, CARD_W, COVER_H)];
        if e.pinned {
            art = art.push(
                container(
                    container(text("PINNED").size(9).color(widgets::BG))
                        .padding([2, 6])
                        .style(|_| container::Style {
                            background: Some(Background::Color(widgets::ACCENT)),
                            border: Border::default().rounded(6),
                            ..Default::default()
                        }),
                )
                .padding(6)
                .width(Length::Fixed(CARD_W))
                .align_x(Alignment::End),
            );
        }
        let card = column![
            art,
            text(e.name).size(13).height(Length::Fixed(34.0)),
            row![widgets::badge(self.badges.get(&appid), false), status].spacing(6).align_y(Alignment::Center),
        ]
        .spacing(6)
        .width(Length::Fixed(CARD_W));
        container(card_button(card.into(), self.library.selected == Some(appid), Msg::Select(appid)))
            .height(Length::Fixed(CARD_H))
            .into()
    }

    fn view_detail(&self) -> Element<'_, Message> {
        fn panel(content: Element<'_, Message>) -> Element<'_, Message> {
            container(scrollable(container(content).padding(iced::Padding { right: 16.0, ..Default::default() })).spacing(4))
                .width(Length::Fixed(PANEL_W))
                .height(Length::Fill)
                .padding(iced::Padding { top: 18.0, right: 6.0, bottom: 18.0, left: 18.0 })
                .style(|_| container::Style {
                    background: Some(Background::Color(widgets::SURFACE)),
                    border: Border { color: widgets::BORDER, width: 1.0, radius: 0.0.into() },
                    ..Default::default()
                })
                .into()
        }
        let Some(appid) = self.library.selected else {
            return panel(
                column![
                    space().height(40),
                    text("Pick a game").size(18),
                    text("Its details, Play button and launch settings show up here.").size(13).color(MUTED),
                ]
                .spacing(8)
                .into(),
            );
        };
        let entries = self.entries();
        let entry = entries.iter().find(|e| e.appid == appid);
        let installed = self.installed.games.get(&appid);
        let name = self.game_name(appid);
        let pinned = self.settings.pinned.contains(&appid);
        let bold = Font { weight: iced::font::Weight::Bold, ..Font::DEFAULT };
        let inner_w = PANEL_W - 18.0 - 6.0 - 16.0;

        // Hero: landscape header art, falling back to the cover.
        let hero: Element<'_, Message> = match self.headers.get(&appid) {
            Some(Cover::Ready(h)) => image(h.clone())
                .width(Length::Fixed(inner_w))
                .height(Length::Fixed(inner_w * 215.0 / 460.0))
                .content_fit(ContentFit::Cover)
                .border_radius(10)
                .into(),
            Some(Cover::Loading) => placeholder("", inner_w, inner_w * 215.0 / 460.0),
            _ => self.cover(appid, "", inner_w * 0.5, inner_w * 0.75),
        };

        let pin = button(text(if pinned { "Pinned" } else { "Pin" }).size(12))
            .padding([4, 10])
            .style(widgets::chip(pinned))
            .on_press(Message::Library(Msg::TogglePin(appid)));
        let title = row![text(name).size(21).font(bold).width(Length::Fill), pin].spacing(8).align_y(Alignment::Start);

        let mut tags = row![widgets::badge(self.badges.get(&appid), true)].spacing(6);
        if let Some(d) = self.deck_of(appid).and_then(crate::storefront::deck_pill) {
            tags = tags.push(d);
        }
        if let Some(g) = installed {
            tags = tags.push(match g.os {
                TargetOs::Linux => widgets::linux_pill(),
                TargetOs::Windows => widgets::tag("Windows · Proton"),
            });
        }

        let mut col = column![hero, title, tags].spacing(12);

        // Stats
        let stat = |label: &'static str, value: String| {
            column![widgets::label(label), text(value).size(14)].spacing(3).width(Length::Fill)
        };
        let played = entry.map(|e| e.playtime).unwrap_or(0);
        let last = entry.map(|e| e.last_played).unwrap_or(0);
        let mut stats = row![
            stat("PLAYED", if played == 0 { "—".into() } else { widgets::fmt_hours(played) }),
            stat("LAST PLAYED", if last == 0 { "Never".into() } else { relative_time(last, unix_now()) }),
        ];
        if let Some(b) = installed.and_then(|g| g.disk_bytes) {
            stats = stats.push(stat("SIZE", widgets::fmt_bytes(b)));
        }
        col = col.push(container(stats.spacing(8)).padding([10, 12]).width(Length::Fill).style(widgets::boxed));

        let complete = installed.is_some_and(|g| g.complete);
        if complete && !self.is_busy(appid) {
            col = col.push(self.view_play(appid));
        } else {
            col = col.push(self.view_actions(appid, installed));
        }
        if let Some(err) = self.job_errors.get(&appid) {
            col = col.push(
                container(text(err).size(12).color(ERROR))
                    .padding([8, 10])
                    .width(Length::Fill)
                    .style(|_| container::Style {
                        background: Some(Background::Color(widgets::alpha(ERROR, 0.08))),
                        border: Border { color: widgets::alpha(ERROR, 0.35), width: 1.0, radius: 8.0.into() },
                        ..Default::default()
                    }),
            );
        }

        if complete {
            col = col.push(section_header("Launch settings", self.library.launch_open, Msg::ToggleLaunch));
            if self.library.launch_open {
                col = col.push(self.view_game_settings(appid));
            }
            col = col.push(section_header("Manage", self.library.manage_open, Msg::ToggleManage));
            if self.library.manage_open || self.library.confirm_uninstall == Some(appid) || self.is_busy(appid) {
                if !self.is_busy(appid) {
                    col = col.push(self.view_actions(appid, installed));
                }
                if let Some(g) = installed {
                    col = col.push(text(g.dir.display().to_string()).size(11).color(widgets::FAINT));
                    if g.from_steam {
                        col = col.push(text("Installed by Steam").size(11).color(widgets::FAINT));
                    }
                }
            }
        }
        panel(col.into())
    }

    fn view_actions(&self, appid: u32, installed: Option<&InstalledGame>) -> Element<'_, Message> {
        let lib = |m: Msg| Message::Library(m);
        let btn = |label: &'static str| button(text(label).size(13)).padding([7, 14]);
        let primary = |label: &'static str| {
            btn(label).width(Length::Fill).style(widgets::solid(widgets::ACCENT))
        };

        if let Some(a) = self.active.as_ref().filter(|a| a.job.appid == appid) {
            let (label, fraction) = widgets::job_status(a);
            let file = a
                .progress
                .as_ref()
                .and_then(|p| p.current_file.as_deref())
                .and_then(|f| std::path::Path::new(f).file_name())
                .map(|f| f.to_string_lossy().into_owned())
                .unwrap_or_default();
            return column![
                text(label).size(13),
                progress_bar(0.0..=1.0, fraction.unwrap_or(0.0)).girth(8).style(widgets::progress),
                text(file).size(11).color(widgets::FAINT),
                btn("Cancel").style(widgets::ghost).on_press(lib(Msg::Cancel(appid))),
            ]
            .spacing(8)
            .into();
        }
        if self.resolving.contains(&appid) {
            return text("Checking download size…").size(13).color(MUTED).into();
        }
        if let Some(p) = self.pending.get(&appid) {
            let build = match p.target.os {
                TargetOs::Linux => "Linux build",
                TargetOs::Windows => "Windows build, runs with Proton",
            };
            let mut col = column![
                row![widgets::label("DOWNLOAD"), space::horizontal(), text(widgets::fmt_bytes(p.plan.download_bytes())).size(15)]
                    .align_y(Alignment::Center),
                row![widgets::label("ON DISK"), space::horizontal(), text(widgets::fmt_bytes(p.plan.disk_bytes())).size(13)]
                    .align_y(Alignment::Center),
                text(build).size(12).color(MUTED),
            ]
            .spacing(6);
            if p.plan.skipped_bytes() > 0 {
                col = col.push(
                    text(format!("Skipping {} of shared Steam redistributables.", widgets::fmt_bytes(p.plan.skipped_bytes())))
                        .size(11)
                        .color(widgets::FAINT),
                );
            }
            if let Some(free) = p.free_bytes {
                let enough = free > p.plan.disk_bytes();
                col = col.push(
                    text(format!("{} free", widgets::fmt_bytes(free))).size(11).color(if enough { widgets::FAINT } else { ERROR }),
                );
                if !enough {
                    col = col.push(text("Not enough free space in the library folder.").size(12).color(ERROR));
                }
            }
            return container(
                col.push(
                    row![
                        primary("Download").on_press(Message::ConfirmInstall(appid)),
                        btn("Cancel").style(widgets::ghost).on_press(Message::DiscardInstall(appid)),
                    ]
                    .spacing(8),
                ),
            )
            .padding(12)
            .style(widgets::boxed)
            .into();
        }
        if self.queue.iter().any(|q| q.job.appid == appid) {
            return row![
                text("Queued").size(13).width(Length::Fill),
                btn("Remove").style(widgets::ghost).on_press(lib(Msg::Cancel(appid)))
            ]
            .spacing(10)
            .align_y(Alignment::Center)
            .into();
        }
        if self.library.confirm_uninstall == Some(appid) {
            return container(
                column![
                    text("Delete this game's files?").size(13),
                    row![
                        btn("Delete").style(widgets::solid(widgets::STOP)).on_press(lib(Msg::ConfirmUninstall(appid))),
                        btn("Keep").style(widgets::ghost).on_press(lib(Msg::AbortUninstall)),
                    ]
                    .spacing(8),
                ]
                .spacing(8),
            )
            .padding(12)
            .width(Length::Fill)
            .style(widgets::boxed)
            .into();
        }
        let running = self.running.contains_key(&appid);
        match installed {
            Some(g) if g.complete => column![
                row![
                    btn("Update").style(widgets::ghost).on_press_maybe((!running).then_some(lib(Msg::Update(appid)))),
                    btn("Verify files").style(widgets::ghost).on_press_maybe((!running).then_some(lib(Msg::Verify(appid)))),
                    btn("Open folder").style(widgets::ghost).on_press(lib(Msg::OpenFolder(appid))),
                ]
                .spacing(6),
                btn("Uninstall").style(widgets::ghost_danger).on_press_maybe((!running).then_some(lib(Msg::AskUninstall(appid)))),
            ]
            .spacing(6)
            .into(),
            Some(_) => column![
                text("Download incomplete.").size(12).color(MUTED),
                row![
                    primary("Resume").on_press(lib(Msg::Install(appid))),
                    btn("Delete files").style(widgets::ghost_danger).on_press(lib(Msg::AskUninstall(appid))),
                ]
                .spacing(8),
            ]
            .spacing(8)
            .into(),
            None if self.settings.account_name.is_none() => primary("Sign in to install").on_press(Message::Tab(Tab::Login)).into(),
            None => primary("Install").on_press(lib(Msg::Install(appid))).into(),
        }
    }
}

/// Rounded tile with the game's name, for missing art.
fn placeholder<'a>(name: &'a str, w: f32, h: f32) -> Element<'a, Message> {
    container(text(name).size(13).color(MUTED).center())
        .padding(10)
        .center(Length::Fixed(w))
        .height(Length::Fixed(h))
        .style(|_| container::Style {
            background: Some(Background::Color(widgets::RAISED)),
            border: Border::default().rounded(8),
            ..Default::default()
        })
        .into()
}

/// Card wrapper: lifts on hover, accent ring when selected.
fn card_button<'a>(content: Element<'a, Message>, selected: bool, msg: Msg) -> Element<'a, Message> {
    button(content)
        .padding(6)
        .style(move |_, status| {
            let hovered = matches!(status, button::Status::Hovered);
            button::Style {
                background: Some(Background::Color(if selected {
                    widgets::alpha(widgets::ACCENT, 0.10)
                } else if hovered {
                    widgets::RAISED
                } else {
                    Color::TRANSPARENT
                })),
                text_color: widgets::TEXT,
                border: Border {
                    color: if selected { widgets::alpha(widgets::ACCENT, 0.8) } else { Color::TRANSPARENT },
                    width: 1.5,
                    radius: 12.0.into(),
                },
                shadow: if hovered {
                    Shadow { color: widgets::alpha(Color::BLACK, 0.4), offset: Vector::new(0.0, 4.0), blur_radius: 12.0 }
                } else {
                    Shadow::default()
                },
                ..Default::default()
            }
        })
        .on_press(Message::Library(msg))
        .into()
}

/// Clickable section title with an open/closed marker.
fn section_header<'a>(title: &'a str, open: bool, msg: Msg) -> Element<'a, Message> {
    button(
        row![
            text(title).size(14).width(Length::Fill),
            text(if open { "–" } else { "+" }).size(16).color(MUTED),
        ]
        .align_y(Alignment::Center),
    )
    .padding([8, 2])
    .width(Length::Fill)
    .style(|_, status| button::Style {
        background: None,
        text_color: if matches!(status, button::Status::Hovered) { widgets::ACCENT } else { widgets::TEXT },
        border: Border { color: widgets::BORDER, width: 0.0, radius: 0.0.into() },
        ..Default::default()
    })
    .on_press(Message::Library(msg))
    .into()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn grid_math() {
        assert_eq!(columns(100.0), 1);
        assert_eq!(columns(2.0 * PAD + 3.0 * CARD_W + 2.0 * SPACING), 3);
        assert_eq!(columns(2.0 * PAD + 3.0 * CARD_W + 2.0 * SPACING - 1.0), 2);
        assert_eq!(visible_rows(0.0, ROW_H * 2.0, 0.0, 100, 0), 0..3);
        assert_eq!(visible_rows(ROW_H * 10.0, ROW_H * 2.0, 0.0, 100, 1), 9..14);
        assert_eq!(visible_rows(ROW_H * 99.0, ROW_H * 2.0, 0.0, 100, 2), 97..100);
        assert_eq!(visible_rows(0.0, 500.0, 0.0, 0, 2), 0..0);
        // With a strip above the grid, the first rows start lower.
        assert_eq!(visible_rows(0.0, ROW_H, ROW_H * 2.0, 100, 0), 0..1);
        assert_eq!(visible_rows(ROW_H * 3.0, ROW_H, ROW_H * 2.0, 100, 0), 1..3);
    }
}
