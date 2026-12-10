//! Store search tab.

use iced::widget::{column, container, row, scrollable, space, text};
use iced::{Element, Length, Task};
use kettle_core::steam::store::SearchItem;

use crate::widgets::{self, ERROR, MUTED};
use crate::{App, Message};

#[derive(Debug, Clone)]
pub enum Msg {
    QueryChanged(String),
    Submit,
    Done(u64, Result<Vec<SearchItem>, String>),
}

#[derive(Default)]
pub struct State {
    pub query: String,
    /// Incremented per search so stale responses are ignored.
    generation: u64,
    searching: bool,
    error: Option<String>,
    results: Vec<SearchItem>,
    generation_shown: bool,
}

impl State {
    /// A search has been run (results replace the store home page).
    pub fn active(&self) -> bool {
        self.generation > 0 && !self.query.trim().is_empty()
    }

    pub fn reset(&mut self) {
        self.generation += 1; // drop in-flight responses
        self.searching = false;
        self.error = None;
        self.results.clear();
        self.generation_shown = false;
    }

    pub fn results(&self) -> &[SearchItem] {
        &self.results
    }
}

impl App {
    pub fn update_search(&mut self, msg: Msg) -> Task<Message> {
        let s = &mut self.search;
        match msg {
            Msg::QueryChanged(q) => {
                s.query = q;
                Task::none()
            }
            Msg::Submit => {
                if s.query.trim().is_empty() {
                    return Task::none();
                }
                s.generation += 1;
                s.searching = true;
                s.error = None;
                let (store, query, cc, generation) = (self.store.clone(), s.query.clone(), self.cc.clone(), s.generation);
                Task::perform(
                    async move { store.search(&query, &cc).await.map_err(|e| e.to_string()) },
                    move |r| Message::Search(Msg::Done(generation, r)),
                )
            }
            Msg::Done(generation, result) => {
                if generation != s.generation {
                    return Task::none();
                }
                s.searching = false;
                s.generation_shown = true;
                match result {
                    Ok(items) => {
                        s.results = items;
                        let ids: Vec<u32> = s.results.iter().filter(|i| i.kind == "app").map(|i| i.id).collect();
                        Task::batch(ids.into_iter().filter_map(|id| self.fetch_badge(id)))
                    }
                    Err(e) => {
                        tracing::warn!("store search failed: {e}");
                        s.error = Some(format!("Search failed: {e}"));
                        Task::none()
                    }
                }
            }
        }
    }

    pub fn view_search(&self) -> Element<'_, Message> {
        let s = &self.search;
        let title: Element<'_, Message> = if !s.generation_shown && !s.searching {
            column![
                text("Store").size(22),
                text("Search the Steam store from the box at the top. ProtonDB ratings show next to each result.")
                    .size(13)
                    .color(MUTED),
            ]
            .spacing(6)
            .into()
        } else {
            text(format!("Results for \u{201c}{}\u{201d}", s.query.trim())).size(20).into()
        };
        let status: Element<'_, Message> = if let Some(err) = &s.error {
            text(err).color(ERROR).into()
        } else if s.searching {
            text("Searching…").size(13).color(MUTED).into()
        } else if s.results.is_empty() && s.generation_shown {
            text("No results.").size(13).color(MUTED).into()
        } else {
            space().into()
        };

        let results = column(s.results.iter().map(|item| self.result_row(item))).spacing(8);
        column![title, status, scrollable(container(results).padding(iced::Padding { right: 14.0, ..Default::default() })).height(Length::Fill)]
            .spacing(14)
            .padding([20, 24])
            .into()
    }

    fn result_row<'a>(&'a self, item: &'a SearchItem) -> Element<'a, Message> {
        let mut info = row![text(&item.name).size(16).width(Length::Fill)]
            .spacing(10)
            .align_y(iced::Alignment::Center);
        if item.platforms.linux {
            info = info.push(widgets::linux_pill());
        }
        if let Some(price) = &item.price {
            let mut p = price.display().unwrap_or_default();
            if let Some(d) = price.discount_percent() {
                p = format!("-{d}%  {p}");
            }
            info = info.push(text(p).size(14).color(MUTED));
        }
        if item.kind == "app" {
            info = info.push(widgets::badge(self.badges.get(&item.id), true));
        }
        let selected = self.front.selected == Some(item.id);
        iced::widget::button(info.padding([10, 12]))
            .padding(0)
            .width(Length::Fill)
            .style(move |_, status| iced::widget::button::Style {
                background: Some(iced::Background::Color(if selected {
                    widgets::alpha(widgets::ACCENT, 0.10)
                } else if matches!(status, iced::widget::button::Status::Hovered) {
                    widgets::RAISED
                } else {
                    widgets::SURFACE
                })),
                text_color: widgets::TEXT,
                border: iced::Border {
                    color: if selected { widgets::alpha(widgets::ACCENT, 0.8) } else { widgets::BORDER },
                    width: 1.0,
                    radius: 10.0.into(),
                },
                ..Default::default()
            })
            .on_press(Message::Store(crate::storefront::Msg::Select(item.id)))
            .into()
    }
}
