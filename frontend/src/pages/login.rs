// Copyright (c) 2026 Infinity Simulations LLC.
// SPDX-License-Identifier: MIT

//! Sign-in. One modal over whatever page is open: an email and password
//! form (when the build's identity takes one) with the browser sign-in
//! beside it. `/login` only opens the modal, so links to it keep working.

use infinity_ipc::IpcError;
use infinity_ipc::commands as cmd;
use infinity_ipc::dto::{PasswordCredentials, SessionState};
use infinity_ui::prelude::*;
use leptos::ev::KeyboardEvent;
use leptos_router::NavigateOptions;
use leptos_router::hooks::use_navigate;

use crate::ipc;
use crate::routes;
use crate::state::use_app;

/// The `/login` route: opens the sign-in modal over the library.
#[component]
pub(crate) fn Login() -> impl IntoView {
    let app = use_app();
    let navigate = use_navigate();
    Effect::new(move |_| {
        if !matches!(app.session.get_untracked(), SessionState::SignedIn { .. }) {
            app.login_open.set(true);
        }
        navigate(
            routes::LIBRARY,
            NavigateOptions {
                replace: true,
                ..Default::default()
            },
        );
    });
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Mode {
    SignIn,
    SignUp,
    Reset,
}

impl Mode {
    fn heading(self) -> &'static str {
        match self {
            Self::SignIn => "Welcome back",
            Self::SignUp => "Create your account",
            Self::Reset => "Reset your password",
        }
    }

    fn lead(self) -> &'static str {
        match self {
            Self::SignIn => "Your products, downloads and updates follow your account.",
            Self::SignUp => "One account for your aircraft, on every PC you fly from.",
            Self::Reset => "We'll email you a link to choose a new password.",
        }
    }

    fn submit_label(self) -> &'static str {
        match self {
            Self::SignIn => "Sign in",
            Self::SignUp => "Create account",
            Self::Reset => "Send reset link",
        }
    }
}

const MIN_PASSWORD: usize = 8;

/// Mounted once by the shell; opened through `AppState::login_open`.
#[component]
pub(crate) fn LoginModal() -> impl IntoView {
    let app = use_app();
    let open = app.login_open;

    let mode = RwSignal::new(Mode::SignIn);
    let email = RwSignal::new(String::new());
    let password = RwSignal::new(String::new());
    let confirm = RwSignal::new(String::new());
    let reveal = RwSignal::new(false);
    let error = RwSignal::new(None::<String>);
    let notice = RwSignal::new(None::<String>);

    let password_form = Signal::derive(move || app.capabilities.with(|c| c.password_login));
    let browser_pending =
        Signal::derive(move || matches!(app.session.get(), SessionState::Pending));

    // Passwords never outlive the form.
    let close = Callback::new(move |()| {
        open.set(false);
        password.set(String::new());
        confirm.set(String::new());
        reveal.set(false);
        error.set(None);
        notice.set(None);
        mode.set(Mode::SignIn);
    });

    // Closes on its own once the session lands, however it was signed in.
    Effect::new(move |_| {
        if matches!(app.session.get(), SessionState::SignedIn { .. }) && open.get_untracked() {
            close.run(());
        }
    });

    let switch = move |to: Mode| {
        mode.set(to);
        error.set(None);
        notice.set(None);
        confirm.set(String::new());
    };

    let submit = Action::new_local(move |&m: &Mode| async move {
        let credentials = PasswordCredentials {
            email: email.get_untracked().trim().to_owned(),
            password: password.get_untracked(),
        };
        let result: Result<(), IpcError> = match m {
            Mode::SignIn => ipc::invoke::<cmd::AuthPasswordLogin>(&credentials)
                .await
                .map(drop),
            Mode::SignUp => ipc::invoke::<cmd::AuthSignup>(&credentials)
                .await
                .map(drop),
            Mode::Reset => ipc::invoke::<cmd::AuthRequestPasswordReset>(&credentials.email).await,
        };
        match result {
            Ok(()) if m == Mode::Reset => {
                notice.set(Some(format!(
                    "If {} has an account, a reset link is on its way.",
                    credentials.email
                )));
                mode.set(Mode::SignIn);
            }
            Ok(()) => {}
            Err(e) => error.set(Some(e.message)),
        }
    });
    let busy = submit.pending();

    let run_submit = move || {
        if busy.get_untracked() {
            return;
        }
        let m = mode.get_untracked();
        notice.set(None);
        let problem = validate(
            m,
            &email.get_untracked(),
            &password.get_untracked(),
            &confirm.get_untracked(),
        );
        match problem {
            Some(problem) => error.set(Some(problem.to_owned())),
            None => {
                error.set(None);
                submit.dispatch(m);
            }
        }
    };

    let browser = Action::new_local(move |_: &()| async move {
        if let Err(e) = ipc::invoke::<cmd::AuthBeginLogin>(&()).await {
            error.set(Some(e.message));
        }
    });
    let cancel_browser = Action::new_local(move |_: &()| async move {
        if let Err(e) = ipc::invoke::<cmd::AuthCancelLogin>(&()).await {
            ipc::warn(&format!("cancel sign-in: {}", e.message));
        }
    });

    view! {
        <Modal
            open=open
            on_close=close
            title="Infinity account"
            icon=icons::LOG_IN
            tone=Tone::Accent
            width="max-w-md"
        >
            <Show
                when=move || !browser_pending.get()
                fallback=move || {
                    view! {
                        <BrowserWaiting
                            password_form=password_form
                            retry=Callback::new(move |()| {
                                browser.dispatch(());
                            })
                            cancel=Callback::new(move |()| {
                                cancel_browser.dispatch(());
                            })
                        />
                    }
                }
            >
                <div class="flex flex-col gap-5">
                    <div>
                        <h3 class="text-2xl font-extralight tracking-tight text-white">
                            {move || mode.get().heading()}
                        </h3>
                        <p class="mt-1 text-sm font-light text-white/55">
                            {move || mode.get().lead()}
                        </p>
                    </div>
                    <Show when=move || password_form.get()>
                        <form
                            class="flex flex-col gap-4"
                            on:submit=move |ev| {
                                ev.prevent_default();
                                run_submit();
                            }
                            on:keydown=move |ev: KeyboardEvent| {
                                if ev.key() == "Enter" {
                                    ev.prevent_default();
                                    run_submit();
                                }
                            }
                        >
                            <Field label="Email" control_id="login-email">
                                <TextInput
                                    id="login-email"
                                    value=email
                                    on_input=Callback::new(move |v| email.set(v))
                                    placeholder="you@example.com"
                                    input_type="email"
                                    icon=icons::MAIL
                                    disabled=busy
                                />
                            </Field>
                            <Show when=move || mode.get() != Mode::Reset>
                                <PasswordField
                                    id="login-password"
                                    label="Password"
                                    value=password
                                    reveal=reveal
                                    disabled=busy
                                />
                            </Show>
                            <Show when=move || mode.get() == Mode::SignUp>
                                <PasswordField
                                    id="login-confirm"
                                    label="Confirm password"
                                    value=confirm
                                    reveal=reveal
                                    disabled=busy
                                />
                            </Show>
                            <Show when=move || mode.get() == Mode::SignIn>
                                <div class="-mt-2 flex justify-end text-sm">
                                    <TextLink on_click=Callback::new(move |()| {
                                        switch(Mode::Reset)
                                    })>"Forgot password?"</TextLink>
                                </div>
                            </Show>
                            {move || {
                                error.get().map(|e| view! { <FormNote danger=true text=e /> })
                            }}
                            {move || {
                                notice.get().map(|n| view! { <FormNote danger=false text=n /> })
                            }}
                            <Button
                                variant=Variant::Solid
                                full_width=true
                                trailing_icon=icons::ARROW_RIGHT
                                loading=busy
                                on_click=Callback::new(move |()| run_submit())
                            >
                                {move || mode.get().submit_label()}
                            </Button>
                            <Show when=move || mode.get() == Mode::Reset>
                                <div class="flex justify-center text-sm">
                                    <TextLink on_click=Callback::new(move |()| {
                                        switch(Mode::SignIn)
                                    })>"Back to sign in"</TextLink>
                                </div>
                            </Show>
                        </form>
                        <div class="flex items-center gap-3 text-[11px] uppercase tracking-[0.2em] text-white/35">
                            <span class="h-px flex-1 bg-white/10"></span>
                            "or"
                            <span class="h-px flex-1 bg-white/10"></span>
                        </div>
                    </Show>
                    <Show when=move || !password_form.get()>
                        {move || error.get().map(|e| view! { <FormNote danger=true text=e /> })}
                    </Show>
                    {move || {
                        let variant = if password_form.get() {
                            Variant::Glass
                        } else {
                            Variant::Solid
                        };
                        view! {
                            <Button
                                variant=variant
                                full_width=true
                                icon=icons::GLOBE
                                loading=browser.pending()
                                on_click=Callback::new(move |()| {
                                    error.set(None);
                                    browser.dispatch(());
                                })
                            >
                                "Continue in browser"
                            </Button>
                        }
                    }}
                    <Show when=move || password_form.get() && mode.get() != Mode::Reset>
                        <p class="text-center text-sm font-light text-white/55">
                            {move || {
                                if mode.get() == Mode::SignUp {
                                    "Already have an account? "
                                } else {
                                    "New to Infinity? "
                                }
                            }}
                            <TextLink on_click=Callback::new(move |()| {
                                let to = if mode.get_untracked() == Mode::SignUp {
                                    Mode::SignIn
                                } else {
                                    Mode::SignUp
                                };
                                switch(to);
                            })>
                                {move || {
                                    if mode.get() == Mode::SignUp {
                                        "Sign in"
                                    } else {
                                        "Create an account"
                                    }
                                }}
                            </TextLink>
                        </p>
                    </Show>
                    <p class="border-t border-white/[0.06] pt-4 text-center text-xs font-light text-white/40">
                        "Free aircraft work without an account. "
                        <TextLink on_click=close>"Continue without signing in"</TextLink>
                    </p>
                </div>
            </Show>
        </Modal>
    }
}

/// What is wrong with the form before it is sent, if anything.
fn validate(mode: Mode, email: &str, password: &str, confirm: &str) -> Option<&'static str> {
    let email = email.trim();
    if email.is_empty() || !email.contains('@') {
        return Some("Enter the email address of your Infinity account.");
    }
    match mode {
        Mode::Reset => None,
        Mode::SignIn if password.is_empty() => Some("Enter your password."),
        Mode::SignIn => None,
        Mode::SignUp if password.chars().count() < MIN_PASSWORD => {
            Some("Use a password of at least 8 characters.")
        }
        Mode::SignUp if password != confirm => Some("The passwords don't match."),
        Mode::SignUp => None,
    }
}

#[component]
fn PasswordField(
    id: &'static str,
    label: &'static str,
    value: RwSignal<String>,
    reveal: RwSignal<bool>,
    #[prop(into)] disabled: Signal<bool>,
) -> impl IntoView {
    view! {
        <Field label=label control_id=id>
            <div class="relative">
                <TextInput
                    id=id
                    value=value
                    on_input=Callback::new(move |v| value.set(v))
                    placeholder="••••••••"
                    input_type=Signal::derive(move || {
                        if reveal.get() { "text" } else { "password" }.to_owned()
                    })
                    icon=icons::KEY_ROUND
                    disabled=disabled
                    class="pr-11"
                />
                <button
                    type="button"
                    tabindex="-1"
                    aria-label=move || if reveal.get() { "Hide password" } else { "Show password" }
                    class="absolute right-2 top-1/2 -translate-y-1/2 rounded-lg p-1.5 text-white/40 transition-colors hover:bg-white/[0.06] hover:text-white"
                    on:click=move |_| reveal.update(|r| *r = !*r)
                >
                    {move || {
                        let icon = if reveal.get() { icons::EYE_OFF } else { icons::EYE };
                        view! { <Icon icon=icon class="h-4 w-4" /> }
                    }}
                </button>
            </div>
        </Field>
    }
}

#[component]
fn TextLink(#[prop(into)] on_click: Callback<()>, children: Children) -> impl IntoView {
    view! {
        <button
            type="button"
            class="font-medium text-accent-300 underline-offset-4 transition-colors hover:text-accent-200 hover:underline"
            on:click=move |_| on_click.run(())
        >
            {children()}
        </button>
    }
}

#[component]
fn FormNote(danger: bool, text: String) -> impl IntoView {
    let (tone, icon) = if danger {
        ("border-red-400/50 text-red-200", icons::CIRCLE_ALERT)
    } else {
        ("border-accent-400/50 text-white/75", icons::MAIL)
    };
    view! {
        <div
            role="status"
            class=cn!("flex items-start gap-2.5 border-l py-1 pl-4 text-sm font-light", tone)
        >
            <Icon icon=icon class="mt-0.5 h-4 w-4 shrink-0" />
            <span data-selectable>{text}</span>
        </div>
    }
}

/// While the sign-in finishes in the system browser.
#[component]
fn BrowserWaiting(
    password_form: Signal<bool>,
    retry: Callback<()>,
    cancel: Callback<()>,
) -> impl IntoView {
    view! {
        <div class="flex flex-col items-center gap-5 py-4 text-center">
            <Spinner size=Size::Lg tone=Tone::Accent label="Waiting for the browser" />
            <div>
                <p class="text-base font-medium text-white">"Finish signing in in your browser"</p>
                <p class="mt-1 text-sm font-light text-white/55">
                    "This window updates on its own once you're signed in."
                </p>
            </div>
            <div class="flex gap-2">
                <Button variant=Variant::Glass icon=icons::EXTERNAL_LINK on_click=retry>
                    "Open the browser again"
                </Button>
                <Button variant=Variant::Ghost on_click=cancel>
                    {move || if password_form.get() { "Use email instead" } else { "Cancel" }}
                </Button>
            </div>
        </div>
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn validates_before_sending() {
        assert!(validate(Mode::SignIn, "", "pw", "").is_some());
        assert!(validate(Mode::SignIn, "pilot", "pw", "").is_some());
        assert!(validate(Mode::SignIn, "a@b.c", "", "").is_some());
        assert_eq!(validate(Mode::SignIn, " a@b.c ", "pw", ""), None);
        assert_eq!(validate(Mode::Reset, "a@b.c", "", ""), None);
        assert!(validate(Mode::SignUp, "a@b.c", "short", "short").is_some());
        assert!(validate(Mode::SignUp, "a@b.c", "longenough", "different").is_some());
        assert_eq!(
            validate(Mode::SignUp, "a@b.c", "longenough", "longenough"),
            None
        );
    }
}
