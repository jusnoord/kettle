//! Settings tab: Steam Web API key (system keyring), profile, folders, account.

use std::path::PathBuf;

use iced::widget::{button, column, container, row, scrollable, text, text_input};
use iced::{Alignment, Element, Length, Task};
use kettle_core::config::{Paths, Settings};
use kettle_core::steam::auth;
use kettle_core::steam::webapi::{ProfileInput, parse_profile_input};

use crate::widgets::{self, ERROR, MUTED};
use crate::{ApiKey, App, Message, Owned, Tab};

const API_KEY_PAGE: &str = "https://steamcommunity.com/dev/apikey";

#[derive(Debug, Clone)]
pub enum Msg {
    ApiKeyInput(String),
    SaveApiKey,
    ApiKeySaved(Result<String, String>),
    RemoveApiKey,
    ApiKeyRemoved(Result<(), String>),
    OpenApiKeyPage,
    ProfileInput(String),
    SaveProfile,
    ProfileResolved(Result<Option<u64>, String>),
    LibraryDirInput(String),
    SaveLibraryDir,
    DepotDownloaderInput(String),
    SaveDepotDownloader,
    SignOut,
}

#[derive(Default)]
pub struct Form {
    api_key_input: String,
    profile_input: String,
    library_dir_input: String,
    dd_input: String,
    message: Option<Result<String, String>>,
}

impl Form {
    pub fn from_settings(s: &Settings, paths: &Paths) -> Self {
        Self {
            profile_input: s.steam_id.map(|id| id.to_string()).unwrap_or_default(),
            library_dir_input: s.library_dir(paths).display().to_string(),
            dd_input: s.depotdownloader.as_ref().map(|p| p.display().to_string()).unwrap_or_default(),
            ..Default::default()
        }
    }
}

fn expand_home(input: &str) -> PathBuf {
    match (input.strip_prefix("~/"), std::env::var_os("HOME")) {
        (Some(rest), Some(home)) => PathBuf::from(home).join(rest),
        _ => PathBuf::from(input),
    }
}

impl App {
    pub fn update_settings(&mut self, msg: Msg) -> Task<Message> {
        let m = |msg: Msg| Message::Settings(msg);
        match msg {
            Msg::ApiKeyInput(v) => self.settings_form.api_key_input = v,
            Msg::SaveApiKey => {
                let Some(key) = auth::normalize_api_key(&self.settings_form.api_key_input) else {
                    self.settings_form.message = Some(Err("That doesn't look like a Web API key (32 hex characters).".into()));
                    return Task::none();
                };
                return Task::perform(
                    async move { auth::store_api_key(key.clone()).await.map(|_| key).map_err(|e| e.to_string()) },
                    move |r| m(Msg::ApiKeySaved(r)),
                );
            }
            Msg::ApiKeySaved(result) => match result {
                Ok(key) => {
                    self.settings_form.api_key_input.clear();
                    self.api_key = ApiKey::Present(key);
                    self.settings_form.message = Some(Ok("API key saved in the system keyring.".into()));
                    // A profile typed before the key (custom URL) can be resolved now.
                    if self.settings.steam_id.is_none() && !self.settings_form.profile_input.trim().is_empty() {
                        return self.update_settings(Msg::SaveProfile);
                    }
                    return Task::done(Message::RefreshOwned);
                }
                Err(e) => self.settings_form.message = Some(Err(format!("Could not save the key: {e}"))),
            },
            Msg::RemoveApiKey => {
                return Task::perform(
                    async { auth::delete_api_key().await.map_err(|e| e.to_string()) },
                    move |r| m(Msg::ApiKeyRemoved(r)),
                );
            }
            Msg::ApiKeyRemoved(result) => match result {
                Ok(()) => {
                    self.api_key = ApiKey::Missing;
                    self.owned = Owned::NotConfigured;
                    self.settings_form.message = Some(Ok("API key removed.".into()));
                }
                Err(e) => self.settings_form.message = Some(Err(format!("Could not remove the key: {e}"))),
            },
            Msg::OpenApiKeyPage => {
                if let Ok(mut child) = std::process::Command::new("xdg-open").arg(API_KEY_PAGE).spawn() {
                    std::thread::spawn(move || child.wait());
                }
            }
            Msg::ProfileInput(v) => self.settings_form.profile_input = v,
            Msg::SaveProfile => match parse_profile_input(&self.settings_form.profile_input) {
                None => {
                    self.settings_form.message = Some(Err(
                        "Enter a SteamID64 or a steamcommunity.com profile URL.".into(),
                    ));
                }
                Some(ProfileInput::SteamId(id)) => return self.update_settings(Msg::ProfileResolved(Ok(Some(id)))),
                Some(input @ ProfileInput::Vanity(_)) => {
                    let ApiKey::Present(key) = &self.api_key else {
                        self.settings_form.message =
                            Some(Err("Save your API key first: it's needed to look up custom profile URLs.".into()));
                        return Task::none();
                    };
                    let (client, key) = (self.webapi.clone(), key.clone());
                    return Task::perform(
                        async move { client.resolve_profile(&key, &input).await.map_err(|e| e.to_string()) },
                        move |r| m(Msg::ProfileResolved(r)),
                    );
                }
            },
            Msg::ProfileResolved(result) => match result {
                Ok(Some(id)) => {
                    self.settings.steam_id = Some(id);
                    self.save_settings();
                    self.settings_form.profile_input = id.to_string();
                    self.settings_form.message = Some(Ok(format!("Profile set (SteamID {id}).")));
                    return Task::done(Message::RefreshOwned);
                }
                Ok(None) => self.settings_form.message = Some(Err("No Steam profile with that custom URL.".into())),
                Err(e) => self.settings_form.message = Some(Err(format!("Profile lookup failed: {e}"))),
            },
            Msg::LibraryDirInput(v) => self.settings_form.library_dir_input = v,
            Msg::SaveLibraryDir => {
                let input = self.settings_form.library_dir_input.trim();
                let dir = expand_home(input);
                if input.is_empty() {
                    self.settings.library_dir = None;
                } else if !dir.is_absolute() {
                    self.settings_form.message = Some(Err("The library folder must be an absolute path.".into()));
                    return Task::none();
                } else {
                    self.settings.library_dir = Some(dir);
                }
                self.save_settings();
                self.settings_form.library_dir_input = self.settings.library_dir(&self.paths).display().to_string();
                self.settings_form.message =
                    Some(Ok("Library folder saved. New installs go there; existing ones stay where they are.".into()));
            }
            Msg::DepotDownloaderInput(v) => self.settings_form.dd_input = v,
            Msg::SaveDepotDownloader => {
                let input = self.settings_form.dd_input.trim();
                self.settings.depotdownloader = (!input.is_empty()).then(|| expand_home(input));
                self.save_settings();
                self.settings_form.message = Some(Ok("DepotDownloader path saved.".into()));
            }
            Msg::SignOut => {
                self.settings.account_name = None;
                self.save_settings();
                self.settings_form.message = Some(Ok("Signed out of kettle.".into()));
            }
        }
        Task::none()
    }

    pub fn view_settings<'a>(&'a self) -> Element<'a, Message> {
        let f = &self.settings_form;
        let m = |msg: Msg| Message::Settings(msg);
        let heading = |t: &'static str| text(t).size(16);
        let hint = |t: &'static str| text(t).size(12).color(MUTED);

        // Account
        let account: Element<'_, Message> = match &self.settings.account_name {
            Some(name) => row![
                text(format!("Signed in as {name}")).size(14),
                button(text("Sign in again").size(13)).style(widgets::ghost).on_press(Message::Tab(Tab::Login)),
                button(text("Sign out").size(13)).style(widgets::ghost).on_press(m(Msg::SignOut)),
            ]
            .spacing(10)
            .align_y(Alignment::Center)
            .into(),
            None => row![
                text("Not signed in.").size(14),
                button(text("Sign in").size(13)).on_press(Message::Tab(Tab::Login)),
            ]
            .spacing(10)
            .align_y(Alignment::Center)
            .into(),
        };

        // Web API key
        let key: Element<'_, Message> = match &self.api_key {
            ApiKey::Loading => text("Reading the system keyring…").size(14).into(),
            ApiKey::Present(_) => row![
                text("A key is saved in the system keyring.").size(14),
                button(text("Remove").size(13)).style(widgets::ghost).on_press(m(Msg::RemoveApiKey)),
            ]
            .spacing(10)
            .align_y(Alignment::Center)
            .into(),
            ApiKey::Missing => column![
                row![
                    text_input("Steam Web API key", &f.api_key_input)
                        .secure(true)
                        .on_input(move |v| m(Msg::ApiKeyInput(v)))
                        .on_submit(m(Msg::SaveApiKey))
                        .padding([7, 10])
                        .style(widgets::input),
                    button(text("Save").size(13)).padding([7, 14]).style(widgets::solid(widgets::ACCENT)).on_press(m(Msg::SaveApiKey)),
                ]
                .spacing(8),
                row![
                    hint("Get one at steamcommunity.com/dev/apikey (any domain name works, e.g. localhost)."),
                    button(text("Open page").size(12)).style(widgets::link).on_press(m(Msg::OpenApiKeyPage)),
                ]
                .align_y(Alignment::Center),
            ]
            .spacing(6)
            .into(),
            ApiKey::Unavailable(e) => text(format!(
                "The system keyring is unavailable ({e}). kettle needs a Secret Service provider such as \
                 GNOME Keyring or KeePassXC to store the key."
            ))
            .size(13)
            .color(ERROR)
            .into(),
        };

        let profile = column![
            row![
                text_input("SteamID64 or profile URL", &f.profile_input)
                    .on_input(move |v| m(Msg::ProfileInput(v)))
                    .on_submit(m(Msg::SaveProfile))
                    .padding([7, 10])
                    .style(widgets::input),
                button(text("Save").size(13)).padding([7, 14]).style(widgets::solid(widgets::ACCENT)).on_press(m(Msg::SaveProfile)),
            ]
            .spacing(8),
            hint("Your profile's \"Game details\" must be public for the owned-games list to work."),
        ]
        .spacing(6);

        let library = column![
            row![
                text_input("Library folder", &f.library_dir_input)
                    .on_input(move |v| m(Msg::LibraryDirInput(v)))
                    .on_submit(m(Msg::SaveLibraryDir))
                    .padding([7, 10])
                    .style(widgets::input),
                button(text("Save").size(13)).padding([7, 14]).style(widgets::solid(widgets::ACCENT)).on_press(m(Msg::SaveLibraryDir)),
            ]
            .spacing(8),
            hint("Games install into <folder>/steamapps/common/<game>."),
        ]
        .spacing(6);

        let dd = column![
            row![
                text_input("DepotDownloader (default: from PATH)", &f.dd_input)
                    .on_input(move |v| m(Msg::DepotDownloaderInput(v)))
                    .on_submit(m(Msg::SaveDepotDownloader))
                    .padding([7, 10])
                    .style(widgets::input),
                button(text("Save").size(13)).padding([7, 14]).style(widgets::solid(widgets::ACCENT)).on_press(m(Msg::SaveDepotDownloader)),
            ]
            .spacing(8),
        ];

        let card = |title: &'static str, sub: &'static str, body: Element<'a, Message>| -> Element<'a, Message> {
            container(
                column![
                    column![heading(title), text(sub).size(12).color(MUTED)].spacing(2),
                    body,
                ]
                .spacing(12),
            )
            .padding([16, 18])
            .width(Length::Fill)
            .style(widgets::boxed)
            .into()
        };
        let mut col = column![
            text("Settings").size(24),
            card("Steam account", "Used by DepotDownloader to download your games.", account),
            card(
                "Owned games",
                "kettle lists your games through the Steam Web API.",
                column![key, profile].spacing(12).into(),
            ),
            card("Launching", "Whether games start through Steam or straight from kettle.", self.view_launch_defaults()),
            card("Proton", "How Windows games run when kettle starts them.", self.view_proton_settings()),
            card("Library folder", "Where new games are installed.", library.into()),
            card("DepotDownloader", "The download backend.", dd.into()),
        ]
        .spacing(14)
        .max_width(760);
        if let Some(msg) = &f.message {
            col = col.push(match msg {
                Ok(t) => text(t.clone()).size(14),
                Err(t) => text(t.clone()).size(14).color(ERROR),
            });
        }
        scrollable(container(col).padding([24, 28]).width(Length::Fill).center_x(Length::Fill)).into()
    }
}
