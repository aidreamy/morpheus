use std::sync::{
    Arc,
    atomic::{AtomicU64, Ordering},
};

use gpui::{ClipboardItem, Context, Div, Entity, ScrollHandle, Window, div, prelude::*, px};
use morpheus::{
    assembly::agent_runtime,
    github::{issues, oauth},
};
use tokio::sync::{Mutex, Notify, mpsc};

use super::{DialogBody, Settings, render::detail};
use crate::{
    component::prompt::{Prompt, Submitted},
    routes::activate,
    theme::Theme,
    ui::button,
};

// Keep keyring mutations ordered even when the initiating editor is gone.
// Issues waits for this lock before using the new credentials.
static ACCOUNT: Mutex<()> = Mutex::const_new(());
static CREDENTIAL_REVISION: AtomicU64 = AtomicU64::new(0);

pub(crate) fn credential_revision() -> u64 {
    CREDENTIAL_REVISION.load(Ordering::Relaxed)
}

pub(crate) async fn wait_for_account() {
    drop(ACCOUNT.lock().await);
}

pub(super) enum AccountAction {
    Status,
    Connect,
    Disconnect,
    SaveToken(String),
    ClearToken,
}

enum AccountEvent {
    DeviceCode(String),
    Cancelled,
    Interrupted,
    Finished {
        result: Result<Option<&'static str>, String>,
        status: AccountStatus,
        saved_token: bool,
    },
}

struct AccountStatus {
    oauth: Option<Result<bool, String>>,
    token: Result<bool, &'static str>,
}

impl AccountStatus {
    async fn read() -> Self {
        let oauth = if oauth::sign_in_available() {
            Some(
                oauth::has_session()
                    .await
                    .map_err(|error| error.to_string()),
            )
        } else {
            None
        };
        let token = tokio::task::spawn_blocking(issues::has_manual_token)
            .await
            .unwrap_or(Err("Could not read the saved GitHub token."));
        Self { oauth, token }
    }

    fn configured(&self) -> Option<bool> {
        match (&self.oauth, self.token) {
            (Some(Ok(true)), _) | (_, Ok(true)) => Some(true),
            (None | Some(Ok(false)), Ok(false)) => Some(false),
            _ => None,
        }
    }
}

struct Pending {
    id: u64,
    action: &'static str,
    cancel: Arc<Notify>,
    code: Option<String>,
    connecting: bool,
    cancelled: bool,
}

impl Drop for Pending {
    fn drop(&mut self) {
        self.cancel.notify_one();
    }
}

pub(super) struct AccountDialog {
    pub(super) token: Entity<Prompt>,
    pending: Option<Pending>,
    oauth: Option<Result<bool, String>>,
    stored_token: Option<Result<bool, &'static str>>,
    notice: Option<&'static str>,
}

impl AccountDialog {
    pub(super) fn new(window: &mut Window, cx: &mut Context<Settings>) -> Self {
        let token = cx.new(|cx| {
            let mut field = Prompt::field("GitHub access token", String::new(), true, cx);
            field.set_tab_focus(true);
            field
        });
        cx.subscribe_in(
            &token,
            window,
            |settings, field, _: &Submitted, window, cx| {
                if settings
                    .account()
                    .is_some_and(|account| account.token == *field)
                {
                    settings.save_github_token(window, cx);
                }
            },
        )
        .detach();
        Self {
            token,
            pending: None,
            oauth: None,
            stored_token: None,
            notice: None,
        }
    }

    pub(super) fn render(
        &self,
        theme: &Theme,
        scroll: &ScrollHandle,
        cx: &mut Context<Settings>,
    ) -> impl IntoElement {
        let mut body = div()
            .id("github-account")
            .flex()
            .flex_col()
            .min_h_0()
            .gap(px(10.))
            .px(px(20.))
            .py(px(4.))
            .overflow_y_scroll()
            .track_scroll(scroll);

        if oauth::sign_in_available() {
            let status = match &self.oauth {
                Some(Ok(true)) => "Account connected.",
                Some(Ok(false)) => "No account connected.",
                Some(Err(error)) => error,
                None => "Checking account…",
            };
            body = body.child(detail(theme, status.to_owned()));
        }
        if let Some(job) = &self.pending {
            body = body.child(detail(
                theme,
                if job.cancelled {
                    "Cancelling sign-in…"
                } else {
                    job.action
                },
            ));
            if !job.cancelled {
                if let Some(code) = &job.code {
                    let code = code.clone();
                    body = body
                        .child(detail(theme, "Enter this code on GitHub to authorize Morpheus."))
                        .child(div().text_size(px(22.)).child(code.clone()))
                        .child(buttons()
                            .child(activate(cx, button(theme, "copy-device-code", "Copy code"), move |_, cx| {
                                cx.write_to_clipboard(ClipboardItem::new_string(code.clone()));
                            }))
                            .child(activate(cx, button(theme, "open-device-site", "Open GitHub"), |this, cx| {
                                if open::that_detached(oauth::VERIFICATION_URL).is_err() {
                                    this.report_error("Could not open the browser. Go to github.com/login/device.".into(), cx);
                                }
                            })));
                }
                if job.connecting {
                    body = body.child(buttons().child(
                        button(theme, "cancel-device-flow", "Cancel sign-in").on_click(
                            cx.listener(|this, _, window, cx| {
                                let Some(dialog) = this.dialog.as_mut() else {
                                    return;
                                };
                                let DialogBody::GitHubAccount(account) = &mut dialog.body else {
                                    return;
                                };
                                let Some(pending) = account.pending.as_mut() else {
                                    return;
                                };
                                dialog.focus.focus(window, cx);
                                pending.cancelled = true;
                                pending.code = None;
                                pending.cancel.notify_one();
                                cx.notify();
                            }),
                        ),
                    ));
                }
            }
            return body;
        }

        if oauth::sign_in_available() {
            let connected = self
                .oauth
                .as_ref()
                .is_some_and(|session| matches!(session, Ok(true)));
            body = body.child(
                buttons()
                    .child(
                        button(
                            theme,
                            "github-connect",
                            if connected {
                                "Reconnect"
                            } else {
                                "Connect GitHub"
                            },
                        )
                        .on_click(cx.listener(|this, _, window, cx| {
                            this.start_github_account(AccountAction::Connect, window, cx)
                        })),
                    )
                    .when(
                        connected || self.oauth.as_ref().is_some_and(Result::is_err),
                        |row| {
                            row.child(
                                button(theme, "github-disconnect", "Disconnect GitHub").on_click(
                                    cx.listener(|this, _, window, cx| {
                                        this.start_github_account(
                                            AccountAction::Disconnect,
                                            window,
                                            cx,
                                        )
                                    }),
                                ),
                            )
                        },
                    ),
            );
        }
        body.child(div().pt(px(5.)).child("Manual access token"))
            .child(detail(
                theme,
                match self.stored_token {
                    Some(Ok(true)) => "A manual token is saved in the OS keyring.",
                    Some(Ok(false)) => "Save a token with read access to Issues and Pull requests.",
                    Some(Err(error)) => error,
                    None => "The token is stored in the OS keyring.",
                },
            ))
            .when(oauth::sign_in_available(), |body| {
                body.child(detail(
                    theme,
                    "The connected GitHub account takes precedence over a manual token.",
                ))
            })
            .child(div().flex().flex_col().min_w_0().child(self.token.clone()))
            .child(
                buttons()
                    .child(button(theme, "github-save-token", "Save token").on_click(
                        cx.listener(|this, _, window, cx| this.save_github_token(window, cx)),
                    ))
                    .when(!matches!(self.stored_token, Some(Ok(false))), |row| {
                        row.child(
                            button(theme, "github-clear-token", "Clear saved token").on_click(
                                cx.listener(|this, _, window, cx| {
                                    this.start_github_account(AccountAction::ClearToken, window, cx)
                                }),
                            ),
                        )
                    }),
            )
            .children(self.notice.map(|notice| detail(theme, notice)))
    }
}

fn buttons() -> Div {
    div().flex().flex_wrap().items_center().gap(px(7.))
}

impl Settings {
    pub(super) fn check_github_account(&mut self, cx: &mut Context<Self>) {
        if self.github_account_check.is_some() {
            return;
        }
        let revision = credential_revision();
        let worker = agent_runtime().spawn(async {
            let _account = ACCOUNT.lock().await;
            AccountStatus::read().await.configured()
        });
        self.github_account_check = Some(cx.spawn(async move |settings, cx| {
            if let Ok(configured) = worker.await
                && revision == credential_revision()
            {
                let _ = settings.update(cx, |settings, cx| {
                    settings.github_account_configured = configured;
                    cx.notify();
                });
            }
        }));
    }

    fn account(&self) -> Option<&AccountDialog> {
        match &self.dialog.as_ref()?.body {
            DialogBody::GitHubAccount(account) => Some(account),
            _ => None,
        }
    }

    fn save_github_token(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(account) = self.account() else {
            return;
        };
        let token = account.token.read(cx).value().trim();
        if token.is_empty() {
            self.report_error(
                "Enter an access token or choose Clear saved token.".into(),
                cx,
            );
            return;
        }
        self.start_github_account(AccountAction::SaveToken(token.to_owned()), window, cx);
    }

    pub(super) fn start_github_account(
        &mut self,
        action: AccountAction,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(account) = self.account() else {
            return;
        };
        if account.pending.is_some() {
            return;
        }
        if !matches!(action, AccountAction::Status) {
            CREDENTIAL_REVISION.fetch_add(1, Ordering::Relaxed);
        }
        self.account_sequence += 1;
        let id = self.account_sequence;
        let cancel = Arc::new(Notify::new());
        let action_label = match &action {
            AccountAction::Status => "Checking credentials…",
            AccountAction::Connect => "Waiting for GitHub authorization…",
            AccountAction::Disconnect => "Disconnecting GitHub…",
            AccountAction::SaveToken(_) => "Saving access token…",
            AccountAction::ClearToken => "Clearing saved token…",
        };
        let dialog = self.dialog.as_mut().expect("account editor");
        dialog.error = None;
        dialog.focus.focus(window, cx);
        let DialogBody::GitHubAccount(account) = &mut dialog.body else {
            unreachable!()
        };
        account.notice = None;
        account.pending = Some(Pending {
            id,
            action: action_label,
            code: None,
            cancel: cancel.clone(),
            connecting: matches!(action, AccountAction::Connect),
            cancelled: false,
        });
        cx.notify();

        let (events, mut receiver) = mpsc::unbounded_channel();
        let worker = agent_runtime().spawn(account_worker(action, cancel, events));
        cx.spawn_in(window, async move |settings, cx| {
            while let Some(event) = receiver.recv().await {
                let _ = cx.update(|window, cx| {
                    settings.update(cx, |this, cx| this.account_event(id, event, window, cx))
                });
            }
            if worker.await.is_err() {
                let _ = cx.update(|window, cx| {
                    settings.update(cx, |this, cx| {
                        this.account_event(id, AccountEvent::Interrupted, window, cx)
                    })
                });
            }
        })
        .detach();
    }

    fn account_event(
        &mut self,
        id: u64,
        event: AccountEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if id == self.account_sequence
            && let AccountEvent::Finished { status, .. } = &event
        {
            self.github_account_configured = status.configured();
            cx.notify();
        }
        let Some(dialog) = self.dialog.as_mut() else {
            return;
        };
        let DialogBody::GitHubAccount(account) = &mut dialog.body else {
            return;
        };
        let Some(pending) = account.pending.as_mut().filter(|pending| pending.id == id) else {
            return;
        };
        if !matches!(event, AccountEvent::DeviceCode(_))
            && dialog.focus.contains_focused(window, cx)
        {
            dialog.focus.focus(window, cx);
        }
        match event {
            AccountEvent::DeviceCode(code) if !pending.cancelled => pending.code = Some(code),
            AccountEvent::DeviceCode(_) => return,
            AccountEvent::Interrupted => {
                account.pending = None;
                self.report_error("GitHub account operation was interrupted.".into(), cx);
            }
            AccountEvent::Cancelled => {
                account.pending = None;
                account.notice = Some("GitHub sign-in cancelled.");
            }
            AccountEvent::Finished {
                result,
                status,
                saved_token,
            } => {
                account.pending = None;
                account.oauth = status.oauth;
                account.stored_token = Some(status.token);
                if saved_token {
                    account.token.update(cx, Prompt::clear_field);
                }
                match result {
                    Ok(notice) => account.notice = notice,
                    Err(error) => self.report_error(error, cx),
                }
            }
        }
        cx.notify();
    }
}

async fn account_worker(
    action: AccountAction,
    cancel: Arc<Notify>,
    events: mpsc::UnboundedSender<AccountEvent>,
) {
    let _account = tokio::select! {
        biased;
        _ = cancel.notified() => {
            let _ = events.send(AccountEvent::Cancelled);
            return;
        }
        lock = ACCOUNT.lock() => lock,
    };
    let manual = matches!(
        action,
        AccountAction::SaveToken(_) | AccountAction::ClearToken
    );
    let result = match action {
        AccountAction::Status => Ok(None),
        AccountAction::Connect => match connect(&cancel, &events).await {
            Ok(notice) => Ok(Some(notice)),
            Err(oauth::OAuthError::Cancelled) => Ok(Some("GitHub sign-in cancelled.")),
            Err(error) => Err(error.to_string()),
        },
        AccountAction::Disconnect => oauth::disconnect()
            .await
            .map(|()| Some("GitHub account disconnected."))
            .map_err(|error| error.to_string()),
        AccountAction::SaveToken(token) => write_token(token).await.map(Some),
        AccountAction::ClearToken => write_token(String::new()).await.map(Some),
    };
    let status = AccountStatus::read().await;
    let saved_token = manual && result.is_ok();
    let _ = events.send(AccountEvent::Finished {
        result,
        status,
        saved_token,
    });
}

async fn connect(
    cancel: &Notify,
    events: &mpsc::UnboundedSender<AccountEvent>,
) -> Result<&'static str, oauth::OAuthError> {
    let authorization = tokio::select! {
        biased;
        _ = cancel.notified() => return Err(oauth::OAuthError::Cancelled),
        result = oauth::DeviceAuthorization::begin() => result?,
    };
    let _ = events.send(AccountEvent::DeviceCode(
        authorization.user_code().to_owned(),
    ));
    authorization.authorize_until(cancel.notified()).await?;
    Ok("GitHub account connected.")
}

async fn write_token(value: String) -> Result<&'static str, String> {
    tokio::task::spawn_blocking(move || issues::save_manual_token(&value))
        .await
        .map_err(|_| "Could not update the saved GitHub token.".to_owned())?
}
