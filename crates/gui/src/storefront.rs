//! Store tab (home page lists + search results), Wishlist tab and the store detail
//! panel shared by both. Buying always happens in the browser.

use std::collections::{HashMap, HashSet};

use iced::widget::{button, column, container, image, row, scrollable, space, text};
use iced::widget::scrollable::{Direction, Scrollbar};
use iced::{Alignment, Background, Border, Color, ContentFit, Element, Font, Length, Task};
use kettle_core::cache::Art;
use kettle_core::steam::storefront::{Deck, Featured, FeaturedItem, StoreItem, WishlistEntry, store_page};

use crate::widgets::{self, ERROR, MUTED};
use crate::{App, Cover, Message, Owned, Tab, search};

const CAPSULE_W: f32 = 230.0;
const CAPSULE_H: f32 = 107.5;
const PANEL_W: f32 = 360.0;

#[derive(Default)]
pub enum Load<T> {
    #[default]
    Idle,
    Loading,
    Loaded(T),
    Failed(String),
}

#[derive(Debug, Clone)]
pub enum Msg {
    FeaturedLoaded(Result<Featured, String>),
    WishlistLoaded(Result<Vec<WishlistEntry>, String>),
    Items(Result<Vec<StoreItem>, String>),
    Select(u32),
    OpenStorePage(u32),
    RefreshWishlist,
    ClearSearch,
    OpenPrivacySettings,
}

#[derive(Default)]
pub struct State {
    pub featured: Load<Featured>,
    pub wishlist: Load<Vec<WishlistEntry>>,
    /// Store data (name, price, art, Deck) by app.
    pub items: HashMap<u32, StoreItem>,
    items_pending: Vec<u32>,
    items_inflight: bool,
    /// Art URLs already tried, so a missing image isn't fetched again and again.
    art_tried: HashSet<(u32, bool)>,
    pub selected: Option<u32>,
}

impl App {
    /// Header art for store lists (decoded images are dropped while away).
    fn ensure_store_art(&mut self) -> Task<Message> {
        let mut want: Vec<(u32, String)> = Vec::new();
        if let Load::Loaded(f) = &self.front.featured {
            want.extend([&f.specials, &f.top_sellers, &f.new_releases, &f.coming_soon].into_iter().flatten().map(|i| (i.appid, i.header_image.clone())));
        }
        if let Load::Loaded(w) = &self.front.wishlist {
            want.extend(w.iter().filter_map(|e| Some((e.appid, self.front.items.get(&e.appid)?.header_url.clone()?))));
        }
        let mut tasks = Vec::new();
        for (id, url) in want {
            if !self.headers.contains_key(&id) {
                tasks.extend(self.fetch_art_url(id, &url, false));
            }
        }
        Task::batch(tasks)
    }

    /// Called when a tab opens.
    pub fn store_tab_opened(&mut self, tab: Tab) -> Task<Message> {
        if matches!(tab, Tab::Search | Tab::Wishlist) {
            let art = self.ensure_store_art();
            let load = self.store_tab_load(tab);
            return Task::batch([art, load]);
        }
        Task::none()
    }

    fn store_tab_load(&mut self, tab: Tab) -> Task<Message> {
        match tab {
            Tab::Search if matches!(self.front.featured, Load::Idle | Load::Failed(_)) => {
                self.front.featured = Load::Loading;
                let (client, cc) = (self.storefront.clone(), self.cc.clone());
                Task::perform(
                    async move { client.featured(&cc).await.map_err(|e| e.to_string()) },
                    |r| Message::Store(Msg::FeaturedLoaded(r)),
                )
            }
            Tab::Wishlist if matches!(self.front.wishlist, Load::Idle | Load::Failed(_)) => self.load_wishlist(false),
            _ => Task::none(),
        }
    }

    fn load_wishlist(&mut self, fresh: bool) -> Task<Message> {
        let Some(id) = self.settings.steam_id else {
            return Task::none();
        };
        self.front.wishlist = Load::Loading;
        let client = self.storefront.clone();
        Task::perform(async move { client.wishlist(id, fresh).await.map_err(|e| e.to_string()) }, |r| {
            Message::Store(Msg::WishlistLoaded(r))
        })
    }

    /// Ask for store data for these apps (batched; one request in flight at a time).
    pub fn want_items(&mut self, ids: impl IntoIterator<Item = u32>) -> Task<Message> {
        for id in ids {
            if !self.front.items.contains_key(&id) && !self.front.items_pending.contains(&id) {
                self.front.items_pending.push(id);
            }
        }
        if self.front.items_inflight || self.front.items_pending.is_empty() {
            return Task::none();
        }
        self.front.items_inflight = true;
        let ids = std::mem::take(&mut self.front.items_pending);
        let (client, cc) = (self.storefront.clone(), self.cc.clone());
        Task::perform(async move { client.items(&ids, &cc).await.map_err(|e| e.to_string()) }, |r| {
            Message::Store(Msg::Items(r))
        })
    }

    /// Art by URL (store assets). `cover`: portrait cover, else header.
    fn fetch_art_url(&mut self, appid: u32, url: &str, cover: bool) -> Option<Task<Message>> {
        let images = self.images.clone();
        let url = url.to_string();
        if cover {
            self.covers.insert(appid, Cover::Loading);
            let (w, h) = crate::library::cover_pixels();
            Some(Task::perform(
                async move { images.art_from_url(appid, Art::Cover, &url, w, h).await.map_err(|e| e.to_string()) },
                move |r| Message::CoverLoaded(appid, r),
            ))
        } else {
            self.headers.insert(appid, Cover::Loading);
            Some(Task::perform(
                async move { images.art_from_url(appid, Art::Header, &url, 460, 215).await.map_err(|e| e.to_string()) },
                move |r| Message::HeaderLoaded(appid, r),
            ))
        }
    }

    /// A library cover or header is missing at the old CDN paths (newer games): look
    /// up the hashed asset URL.
    pub fn art_missing(&mut self, appid: u32, cover: bool) -> Task<Message> {
        if let Some(item) = self.front.items.get(&appid).cloned() {
            // Only once per session: the hashed URL may be missing too.
            if !self.front.art_tried.insert((appid, cover)) {
                return Task::none();
            }
            let url = if cover { item.cover_url.or(item.header_url) } else { item.header_url };
            return url.and_then(|u| self.fetch_art_url(appid, &u, cover)).unwrap_or_else(Task::none);
        }
        self.want_items([appid])
    }

    pub fn owns(&self, appid: u32) -> bool {
        matches!(&self.owned, Owned::Loaded(g) if g.iter().any(|g| g.appid == appid))
            || self.installed.games.contains_key(&appid)
    }

    pub fn update_store(&mut self, msg: Msg) -> Task<Message> {
        match msg {
            Msg::FeaturedLoaded(r) => match r {
                Ok(f) => {
                    let art: Vec<(u32, String)> = [&f.specials, &f.top_sellers, &f.new_releases, &f.coming_soon]
                        .into_iter()
                        .flatten()
                        .map(|i| (i.appid, i.header_image.clone()))
                        .collect();
                    self.front.featured = Load::Loaded(f);
                    let mut tasks = Vec::new();
                    for (id, url) in art {
                        if !self.headers.contains_key(&id) {
                            tasks.extend(self.fetch_art_url(id, &url, false));
                        }
                        tasks.extend(self.fetch_badge(id));
                    }
                    Task::batch(tasks)
                }
                Err(e) => {
                    tracing::warn!("featured: {e}");
                    self.front.featured = Load::Failed(e);
                    Task::none()
                }
            },
            Msg::WishlistLoaded(r) => match r {
                Ok(w) => {
                    let ids: Vec<u32> = w.iter().map(|e| e.appid).collect();
                    self.front.wishlist = Load::Loaded(w);
                    let mut tasks = vec![self.want_items(ids.clone())];
                    for id in ids {
                        tasks.extend(self.fetch_badge(id));
                    }
                    Task::batch(tasks)
                }
                Err(e) => {
                    tracing::warn!("wishlist: {e}");
                    self.front.wishlist = Load::Failed(e);
                    Task::none()
                }
            },
            Msg::Items(r) => {
                self.front.items_inflight = false;
                let mut tasks = Vec::new();
                match r {
                    Ok(items) => {
                        for item in items {
                            let id = item.appid;
                            // Fill in art that the old CDN paths didn't have.
                            if matches!(self.covers.get(&id), Some(Cover::Missing))
                                && self.front.art_tried.insert((id, true))
                                && let Some(u) = item.cover_url.clone().or(item.header_url.clone())
                            {
                                tasks.extend(self.fetch_art_url(id, &u, true));
                            }
                            let header_wanted = matches!(self.headers.get(&id), Some(Cover::Missing))
                                || (self.tab == Tab::Wishlist && !self.headers.contains_key(&id));
                            if header_wanted && let Some(u) = item.header_url.clone() {
                                tasks.extend(self.fetch_art_url(id, &u, false));
                            }
                            self.front.items.insert(id, item);
                        }
                    }
                    Err(e) => tracing::warn!("store items: {e}"),
                }
                tasks.push(self.want_items([]));
                Task::batch(tasks)
            }
            Msg::Select(id) => {
                self.front.selected = Some(id);
                let mut tasks = vec![self.want_items([id])];
                tasks.extend(self.fetch_badge(id));
                if !self.headers.contains_key(&id) {
                    tasks.extend(self.fetch_header(id));
                }
                Task::batch(tasks)
            }
            Msg::OpenStorePage(id) => {
                open_url(&store_page(id));
                Task::none()
            }
            Msg::OpenPrivacySettings => {
                open_url("https://steamcommunity.com/my/edit/settings");
                Task::none()
            }
            Msg::RefreshWishlist => self.load_wishlist(true),
            Msg::ClearSearch => {
                self.search.query.clear();
                self.search.reset();
                Task::none()
            }
        }
    }

    // ---- views ----------------------------------------------------------------------

    pub fn view_store(&self) -> Element<'_, Message> {
        let left: Element<'_, Message> = if self.search.active() {
            column![
                button(text("‹ Store home").size(12))
                    .padding([4, 10])
                    .style(widgets::chip(false))
                    .on_press(Message::Store(Msg::ClearSearch)),
                self.view_search(),
            ]
            .padding(iced::Padding { top: 14.0, left: 20.0, ..Default::default() })
            .into()
        } else {
            self.view_home()
        };
        row![container(left).width(Length::Fill), self.view_store_panel()].into()
    }

    fn view_home(&self) -> Element<'_, Message> {
        let body: Element<'_, Message> = match &self.front.featured {
            Load::Idle | Load::Loading => text("Loading the store…").size(13).color(MUTED).into(),
            Load::Failed(e) => text(format!("Could not load the store: {e}")).size(13).color(ERROR).into(),
            Load::Loaded(f) => {
                column![
                    self.featured_section("SPECIALS", &f.specials),
                    self.featured_section("TOP SELLERS", &f.top_sellers),
                    self.featured_section("NEW RELEASES", &f.new_releases),
                    self.featured_section("COMING SOON", &f.coming_soon),
                ]
                .spacing(22)
                .into()
            }
        };
        scrollable(container(body).padding([20, 22])).height(Length::Fill).into()
    }

    fn featured_section<'a>(&'a self, title: &'static str, items: &'a [FeaturedItem]) -> Element<'a, Message> {
        if items.is_empty() {
            return space().into();
        }
        let cards = items.iter().map(|i| self.featured_card(i));
        column![
            widgets::label(title),
            scrollable(container(row(cards).spacing(14)).padding(iced::Padding { bottom: 12.0, ..Default::default() }))
                .direction(Direction::Horizontal(Scrollbar::new().width(4).scroller_width(4))),
        ]
        .spacing(10)
        .into()
    }

    fn art<'a>(&'a self, appid: u32, w: f32, h: f32) -> Element<'a, Message> {
        match self.headers.get(&appid) {
            Some(Cover::Ready(handle)) => image(handle.clone())
                .width(Length::Fixed(w))
                .height(Length::Fixed(h))
                .content_fit(ContentFit::Cover)
                .border_radius(8)
                .into(),
            _ => container(space())
                .width(Length::Fixed(w))
                .height(Length::Fixed(h))
                .style(|_| container::Style {
                    background: Some(Background::Color(widgets::RAISED)),
                    border: Border::default().rounded(8),
                    ..Default::default()
                })
                .into(),
        }
    }

    fn featured_card<'a>(&'a self, i: &'a FeaturedItem) -> Element<'a, Message> {
        let mut tags = row![widgets::badge(self.badges.get(&i.appid), false)].spacing(6).align_y(Alignment::Center);
        if i.linux {
            tags = tags.push(widgets::linux_pill());
        }
        if self.owns(i.appid) {
            tags = tags.push(widgets::tag("Owned"));
        }
        let card = column![
            self.art(i.appid, CAPSULE_W, CAPSULE_H),
            text(i.name.as_str()).size(13).height(Length::Fixed(18.0)),
            price_row(i.discount_percent, i.original_label(), i.price_label()),
            tags,
        ]
        .spacing(6)
        .width(Length::Fixed(CAPSULE_W));
        select_button(card.into(), self.front.selected == Some(i.appid), i.appid)
    }

    pub fn view_wishlist(&self) -> Element<'_, Message> {
        let s = |m: Msg| Message::Store(m);
        let body: Element<'_, Message> = if self.settings.steam_id.is_none() {
            column![
                text("Add your Steam profile in Settings to see your wishlist.").size(13).color(MUTED),
                button(text("Open Settings").size(12))
                    .padding([5, 12])
                    .style(widgets::solid(widgets::ACCENT))
                    .on_press(Message::Tab(Tab::Settings)),
            ]
            .spacing(10)
            .into()
        } else {
            match &self.front.wishlist {
                Load::Idle | Load::Loading => text("Loading your wishlist…").size(13).color(MUTED).into(),
                Load::Failed(e) => text(format!("Could not load the wishlist: {e}")).size(13).color(ERROR).into(),
                Load::Loaded(w) if w.is_empty() => column![
                    text("Your wishlist is empty, or it's private.").size(14),
                    text("Steam only shares wishlists when your profile's game details are public.")
                        .size(12)
                        .color(MUTED),
                    button(text("Open privacy settings").size(12))
                        .padding([5, 12])
                        .style(widgets::ghost)
                        .on_press(s(Msg::OpenPrivacySettings)),
                ]
                .spacing(8)
                .into(),
                Load::Loaded(w) => {
                    let on_sale = w
                        .iter()
                        .filter(|e| self.front.items.get(&e.appid).and_then(|i| i.price.as_ref()).is_some_and(|p| p.discount_pct > 0))
                        .count();
                    let mut col = column![
                        row![
                            text(format!("{} games", w.len())).size(12).color(widgets::FAINT),
                            text(if on_sale > 0 { format!("  ·  {on_sale} on sale") } else { String::new() })
                                .size(12)
                                .color(widgets::PLAY),
                            space::horizontal(),
                            button(text("Refresh").size(12)).padding([5, 10]).style(widgets::ghost).on_press(s(Msg::RefreshWishlist)),
                        ]
                        .align_y(Alignment::Center),
                    ]
                    .spacing(8);
                    for e in w {
                        col = col.push(self.wishlist_row(e.appid));
                    }
                    scrollable(container(col).padding(iced::Padding { right: 14.0, ..Default::default() })).height(Length::Fill).into()
                }
            }
        };
        let left = column![text("Wishlist").size(22), body].spacing(14).padding([20, 22]);
        row![container(left).width(Length::Fill), self.view_store_panel()].into()
    }

    fn wishlist_row(&self, appid: u32) -> Element<'_, Message> {
        let item = self.front.items.get(&appid);
        let name = item.map_or_else(|| format!("App {appid}"), |i| i.name.clone());
        let (pct, orig, fin) = match item {
            Some(i) => (
                i.price.as_ref().map_or(0, |p| p.discount_pct),
                i.price.as_ref().and_then(|p| p.formatted_original.clone()).filter(|_| i.price.as_ref().is_some_and(|p| p.discount_pct > 0)),
                i.price_label(),
            ),
            None => (0, None, None),
        };
        let mut tags = row![widgets::badge(self.badges.get(&appid), false)].spacing(6).align_y(Alignment::Center);
        if let Some(i) = item {
            if i.linux {
                tags = tags.push(widgets::linux_pill());
            }
            if let Some(d) = deck_pill(i.deck) {
                tags = tags.push(d);
            }
        }
        let content = row![
            self.art(appid, 140.0, 65.0),
            column![text(name).size(14), tags].spacing(6).width(Length::Fill),
            price_row(pct, orig, fin),
        ]
        .spacing(14)
        .align_y(Alignment::Center);
        select_button(content.into(), self.front.selected == Some(appid), appid)
    }

    /// Detail panel for the selected store / wishlist item.
    fn view_store_panel(&self) -> Element<'_, Message> {
        let s = |m: Msg| Message::Store(m);
        let inner_w = PANEL_W - 40.0;
        let content: Element<'_, Message> = match self.front.selected {
            None => column![
                space().height(40),
                text("Pick a game").size(18),
                text("Prices, ProtonDB and Steam Deck ratings show up here.").size(13).color(MUTED),
            ]
            .spacing(8)
            .into(),
            Some(appid) => {
                let item = self.front.items.get(&appid);
                let featured = self.featured_item(appid);
                let name = item
                    .map(|i| i.name.clone())
                    .or_else(|| featured.map(|f| f.name.clone()))
                    .or_else(|| self.search.name_of(appid))
                    .unwrap_or_else(|| format!("App {appid}"));
                let bold = Font { weight: iced::font::Weight::Bold, ..Font::DEFAULT };
                let mut tags = row![widgets::badge(self.badges.get(&appid), true)].spacing(6).align_y(Alignment::Center);
                if item.is_some_and(|i| i.linux) || featured.is_some_and(|f| f.linux) {
                    tags = tags.push(widgets::linux_pill());
                }
                if let Some(d) = item.and_then(|i| deck_pill(i.deck)) {
                    tags = tags.push(d);
                }
                let (pct, orig, fin) = match (item, featured) {
                    (Some(i), _) => (
                        i.price.as_ref().map_or(0, |p| p.discount_pct),
                        i.price.as_ref().filter(|p| p.discount_pct > 0).and_then(|p| p.formatted_original.clone()),
                        i.price_label(),
                    ),
                    (None, Some(f)) => (f.discount_percent, f.original_label(), f.price_label()),
                    (None, None) => (0, None, None),
                };
                let mut col = column![
                    self.art(appid, inner_w, inner_w * 215.0 / 460.0),
                    text(name).size(21).font(bold),
                    tags,
                    container(price_row(pct, orig, fin)).padding([10, 12]).width(Length::Fill).style(widgets::boxed),
                ]
                .spacing(12);
                if self.owns(appid) {
                    col = col.push(
                        button(text("Show in library").size(14).width(Length::Fill).center())
                            .padding([10, 14])
                            .width(Length::Fill)
                            .style(widgets::solid(widgets::PLAY))
                            .on_press(Message::Library(crate::library::Msg::Select(appid))),
                    );
                }
                let owned = self.owns(appid);
                col = col.push(
                    button(text("View in store").size(14).width(Length::Fill).center())
                        .padding([10, 14])
                        .width(Length::Fill)
                        .style(move |t, st| if owned { widgets::ghost(t, st) } else { widgets::solid(widgets::ACCENT)(t, st) })
                        .on_press(s(Msg::OpenStorePage(appid))),
                );
                col = col.push(text("Opens in your browser. Purchases happen on Steam's site.").size(11).color(widgets::FAINT));
                col.into()
            }
        };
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

    fn featured_item(&self, appid: u32) -> Option<&FeaturedItem> {
        match &self.front.featured {
            Load::Loaded(f) => [&f.specials, &f.top_sellers, &f.new_releases, &f.coming_soon]
                .into_iter()
                .flatten()
                .find(|i| i.appid == appid),
            _ => None,
        }
    }

    /// Steam Deck rating for a game, if the store data is loaded.
    pub fn deck_of(&self, appid: u32) -> Option<Deck> {
        self.front.items.get(&appid).map(|i| i.deck)
    }
}

/// `-12%  $17.99  $15.83`, or just the price.
fn price_row<'a>(pct: u8, original: Option<String>, price: Option<String>) -> Element<'a, Message> {
    let mut r = row![].spacing(8).align_y(Alignment::Center);
    if pct > 0 {
        r = r.push(
            container(text(format!("-{pct}%")).size(12).color(Color::from_rgb8(0x0e, 0x1a, 0x0c)).line_height(1.4))
                .padding([1, 6])
                .style(|_| container::Style {
                    background: Some(Background::Color(Color::from_rgb8(0x9c, 0xd6, 0x5a))),
                    border: Border::default().rounded(4),
                    ..Default::default()
                }),
        );
    }
    if let Some(o) = original {
        r = r.push(text(o).size(12).color(widgets::FAINT));
    }
    r = r.push(text(price.unwrap_or_else(|| "—".into())).size(14).color(if pct > 0 { widgets::OK } else { widgets::TEXT }));
    r.into()
}

pub fn deck_pill<'a>(deck: Deck) -> Option<Element<'a, Message>> {
    let (label, bg, fg) = match deck {
        Deck::Verified => ("Deck Verified", Color::from_rgb8(0x59, 0xbf, 0x40), Color::from_rgb8(0x0b, 0x1a, 0x08)),
        Deck::Playable => ("Deck Playable", Color::from_rgb8(0xff, 0xc8, 0x2c), Color::from_rgb8(0x1f, 0x18, 0x02)),
        Deck::Unsupported => ("Deck Unsupported", Color::from_rgb8(0x3a, 0x41, 0x4d), Color::WHITE),
        Deck::Unknown => return None,
    };
    Some(widgets::pill(label, bg, fg))
}

fn select_button<'a>(content: Element<'a, Message>, selected: bool, appid: u32) -> Element<'a, Message> {
    button(content)
        .padding(8)
        .width(Length::Shrink)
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
                ..Default::default()
            }
        })
        .on_press(Message::Store(Msg::Select(appid)))
        .into()
}

pub fn open_url(url: &str) {
    if let Ok(mut child) = std::process::Command::new("xdg-open").arg(url).spawn() {
        std::thread::spawn(move || child.wait());
    }
}

impl search::State {
    pub fn name_of(&self, appid: u32) -> Option<String> {
        self.results().iter().find(|r| r.id == appid).map(|r| r.name.clone())
    }
}
