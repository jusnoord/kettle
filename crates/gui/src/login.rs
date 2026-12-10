//! Login tab: drives DepotDownloader's QR or password login.
//!
//! The password is held only until DepotDownloader asks for it, then written to its
//! stdin and dropped. DepotDownloader stores its own refresh token
//! (`-remember-password`); kettle stores only the account name.

use iced::widget::{button, column, container, image, row, text, text_input};
use iced::{Alignment, Element, Length, Task};
use kettle_core::steam::auth::{LoginEvent, LoginInput, LoginMethod};

use crate::widgets::{self, ERROR, MUTED};
use crate::{App, Message, Tab};

#[derive(Debug, Clone)]
pub enum Msg {
    StartQr,
    AccountInput(String),
    PasswordInput(String),
    StartPassword,
    CodeInput(String),
    SubmitCode,
    Cancel,
    AccountNameInput(String),
    SaveAccountName,
    Sent(bool),
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum CodeKind {
    Authenticator,
    Email(Option<String>),
}

#[derive(Default)]
pub struct State {
    /// The running login, if any, and an attempt counter (new attempt = new process).
    method: Option<LoginMethod>,
    attempt: u64,
    input: Option<LoginInput>,
    qr: Option<image::Handle>,
    status: Option<String>,
    error: Option<String>,
    waiting_mobile: bool,
    code: Option<CodeKind>,
    code_input: String,
    account_input: String,
    password_input: String,
    /// QR login finished but DepotDownloader didn't tell us the account name.
    ask_account_name: bool,
    account_name_input: String,
}

impl State {
    pub fn running(&self) -> Option<(LoginMethod, u64)> {
        self.method.clone().map(|m| (m, self.attempt))
    }

    fn reset_session(&mut self) {
        self.method = None;
        self.input = None;
        self.qr = None;
        self.status = None;
        self.waiting_mobile = false;
        self.code = None;
        self.code_input.clear();
    }

    fn start(&mut self, method: LoginMethod) {
        self.reset_session();
        self.error = None;
        self.ask_account_name = false;
        self.attempt += 1;
        self.status = Some("Starting DepotDownloader…".into());
        self.method = Some(method);
    }
}

fn send(input: Option<LoginInput>, secret: String) -> Task<Message> {
    let Some(input) = input else {
        return Task::none();
    };
    Task::perform(async move { input.send(secret).await }, |ok| Message::Login(Msg::Sent(ok)))
}

impl App {
    pub fn update_login(&mut self, msg: Msg) -> Task<Message> {
        let s = &mut self.login;
        match msg {
            Msg::StartQr => s.start(LoginMethod::Qr),
            Msg::AccountInput(v) => s.account_input = v,
            Msg::PasswordInput(v) => s.password_input = v,
            Msg::StartPassword => {
                let account = s.account_input.trim().to_string();
                if account.is_empty() || s.password_input.is_empty() {
                    s.error = Some("Enter your account name and password.".into());
                } else {
                    s.start(LoginMethod::Password { account });
                }
            }
            Msg::CodeInput(v) => s.code_input = v,
            Msg::SubmitCode => {
                let code = std::mem::take(&mut s.code_input).trim().to_string();
                if code.is_empty() {
                    return Task::none();
                }
                s.code = None;
                s.status = Some("Checking code…".into());
                return send(s.input.clone(), code);
            }
            Msg::Cancel => {
                // Dropping the subscription stops DepotDownloader.
                s.reset_session();
                s.password_input.clear();
            }
            Msg::AccountNameInput(v) => s.account_name_input = v,
            Msg::SaveAccountName => {
                let name = s.account_name_input.trim().to_string();
                if !name.is_empty() {
                    s.ask_account_name = false;
                    return self.signed_in(name);
                }
            }
            Msg::Sent(ok) => {
                if !ok {
                    s.error = Some("The login process stopped unexpectedly.".into());
                    s.reset_session();
                }
            }
        }
        Task::none()
    }

    pub fn login_event(&mut self, event: LoginEvent) -> Task<Message> {
        let s = &mut self.login;
        if s.method.is_none() {
            return Task::none();
        }
        match event {
            LoginEvent::Started(input) => s.input = Some(input),
            LoginEvent::Status(msg) => s.status = Some(msg),
            LoginEvent::Qr(code) => {
                s.qr = Some(widgets::qr_handle(&code, 6));
                s.status = Some("Scan the code with the Steam mobile app.".into());
            }
            LoginEvent::NeedPassword => {
                let password = std::mem::take(&mut s.password_input);
                if password.is_empty() {
                    s.error = Some("Steam asked for the password again.".into());
                    s.reset_session();
                    return Task::none();
                }
                s.status = Some("Signing in…".into());
                return send(s.input.clone(), password);
            }
            LoginEvent::NeedAuthenticatorCode => {
                s.code = Some(CodeKind::Authenticator);
                s.status = None;
            }
            LoginEvent::NeedEmailCode { email } => {
                s.code = Some(CodeKind::Email(email));
                s.status = None;
            }
            LoginEvent::CodeRejected => s.error = Some("That code was not accepted. Try again.".into()),
            LoginEvent::WaitingForMobileConfirmation => {
                s.waiting_mobile = true;
                s.status = Some("Approve the sign-in in the Steam mobile app.".into());
            }
            LoginEvent::Success { account } => {
                s.reset_session();
                s.password_input.clear();
                match account {
                    Some(name) => return self.signed_in(name),
                    None => {
                        s.ask_account_name = true;
                        s.status = Some("Signed in.".into());
                    }
                }
            }
            LoginEvent::Failed(msg) => {
                tracing::warn!("login failed: {msg}");
                s.error = Some(format!("Sign-in failed: {msg}"));
                s.reset_session();
                s.password_input.clear();
            }
        }
        Task::none()
    }

    fn signed_in(&mut self, account: String) -> Task<Message> {
        tracing::info!("signed in");
        self.settings.account_name = Some(account);
        self.save_settings();
        self.notice = Some("Signed in. DepotDownloader remembers this login for downloads.".into());
        self.tab = Tab::Library;
        self.request_visible()
    }

    pub fn view_login(&self) -> Element<'_, Message> {
        let s = &self.login;
        let m = |msg: Msg| Message::Login(msg);
        let mut col = column![text("Sign in to Steam").size(24)].spacing(14).max_width(520);

        if let Some(acct) = &self.settings.account_name {
            col = col.push(text(format!("Currently signed in as {acct}. Signing in again replaces it.")).size(13).color(MUTED));
        }

        if s.ask_account_name {
            col = col.push(text("Signed in. Which account name did you use? kettle needs it to reuse the login for downloads.").size(14));
            col = col.push(
                row![
                    text_input("Account name (not the display name)", &s.account_name_input)
                        .on_input(move |v| m(Msg::AccountNameInput(v)))
                        .on_submit(m(Msg::SaveAccountName))
                        .padding(8),
                    button(text("Save")).on_press(m(Msg::SaveAccountName)),
                ]
                .spacing(8),
            );
        } else if s.method.is_some() {
            if let Some(qr) = &s.qr
                && s.code.is_none()
                && !s.waiting_mobile
            {
                col = col.push(
                    container(image(qr.clone()).width(Length::Fixed(260.0)).filter_method(image::FilterMethod::Nearest))
                        .padding(8),
                );
            }
            if let Some(kind) = &s.code {
                let prompt = match kind {
                    CodeKind::Authenticator => "Enter the Steam Guard code from your authenticator app:".to_string(),
                    CodeKind::Email(Some(e)) => format!("Enter the Steam Guard code sent to {e}:"),
                    CodeKind::Email(None) => "Enter the Steam Guard code sent to your email:".to_string(),
                };
                col = col.push(text(prompt).size(14));
                col = col.push(
                    row![
                        text_input("Code", &s.code_input)
                            .on_input(move |v| m(Msg::CodeInput(v)))
                            .on_submit(m(Msg::SubmitCode))
                            .padding(8)
                            .width(Length::Fixed(160.0)),
                        button(text("Submit")).on_press(m(Msg::SubmitCode)),
                    ]
                    .spacing(8),
                );
            }
            if let Some(status) = &s.status {
                col = col.push(text(status).size(14));
            }
            col = col.push(button(text("Cancel")).style(button::secondary).on_press(m(Msg::Cancel)));
        } else {
            col = col.push(text("Recommended: scan a QR code with the Steam mobile app.").size(14));
            col = col.push(button(text("Show QR code").size(15)).padding([8, 16]).on_press(m(Msg::StartQr)));
            col = col.push(text("Or sign in with your account name and password:").size(14).color(MUTED));
            col = col.push(
                text_input("Account name", &s.account_input)
                    .on_input(move |v| m(Msg::AccountInput(v)))
                    .padding(8),
            );
            col = col.push(
                text_input("Password", &s.password_input)
                    .secure(true)
                    .on_input(move |v| m(Msg::PasswordInput(v)))
                    .on_submit(m(Msg::StartPassword))
                    .padding(8),
            );
            col = col.push(button(text("Sign in")).style(button::secondary).on_press(m(Msg::StartPassword)));
            col = col.push(
                text("Your password goes straight to DepotDownloader and is never saved by kettle.")
                    .size(12)
                    .color(MUTED),
            );
        }
        if let Some(err) = &s.error {
            col = col.push(text(err).size(14).color(ERROR));
        }
        container(col.align_x(Alignment::Start)).padding(24).width(Length::Fill).into()
    }
}
