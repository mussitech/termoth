#![forbid(unsafe_code)]
// Release builds on Windows are GUI-subsystem, so opening the app opens no console window; debug
// builds keep it. Redirected or piped stdout and stderr still receive output. A release build run
// directly from a terminal returns the prompt at once and prints nothing there.
#![cfg_attr(
    all(target_os = "windows", not(debug_assertions)),
    windows_subsystem = "windows"
)]

use std::io::Write as _;
use std::process::ExitCode;
use std::time::{Duration, Instant};

#[cfg(not(target_os = "macos"))]
use gpui::WindowDecorations;
use gpui::{
    App, AppContext as _, Context, IntoElement, Menu, MenuItem, PromptLevel, Render, Styled as _,
    TitlebarOptions, Window, WindowBackgroundAppearance, WindowBounds, WindowOptions, div, px,
    size,
};
#[cfg(target_os = "macos")]
use gpui::{KeyBinding, SystemMenuType, point};
use termoth_app::runtime::TokioRuntimeGlobal;
use termoth_app::single_instance::{self, ActivateRequest, Claim, Limits};
use termoth_app::window_frame::{MIN_WINDOW_HEIGHT, MIN_WINDOW_WIDTH};
use termoth_app::workspace_view::{WorkspaceView, activate_app, request_quit, workspace_window};
use termoth_daemon::init_tracing;
use termoth_ui::{TermothTheme, create_application, load_bundled_fonts};

const APP_ID: &str = "tech.mussi.termoth";
const APP_NAME: &str = "Termoth";
const DEFAULT_WINDOW_WIDTH_PX: f32 = 1220.0;
const DEFAULT_WINDOW_HEIGHT_PX: f32 = 780.0;
/// Other starts bring the window forward at most this often.
const RAISE_INTERVAL: Duration = Duration::from_secs(1);
const NOT_ANSWERING: &str = "Termoth is already running and did not answer.";
const NOT_ANSWERING_DETAIL: &str = "Quit it, or end its process, then open Termoth again.";

macro_rules! define_app_action {
    ($name:ident, $action_name:literal) => {
        #[derive(Clone, Copy, Debug, PartialEq, Eq)]
        struct $name;

        impl gpui::Action for $name {
            fn boxed_clone(&self) -> Box<dyn gpui::Action> {
                Box::new(*self)
            }

            fn partial_eq(&self, action: &dyn gpui::Action) -> bool {
                action
                    .as_any()
                    .downcast_ref::<Self>()
                    .is_some_and(|other| self == other)
            }

            fn name(&self) -> &'static str {
                $action_name
            }

            fn name_for_type() -> &'static str
            where
                Self: Sized,
            {
                $action_name
            }

            fn build(
                _value: gpui::private::serde_json::Value,
            ) -> gpui::Result<Box<dyn gpui::Action>>
            where
                Self: Sized,
            {
                Ok(Box::new(Self))
            }
        }
    };
}

define_app_action!(Quit, "termoth::Quit");
#[cfg(target_os = "macos")]
define_app_action!(About, "termoth::About");
#[cfg(target_os = "macos")]
define_app_action!(Hide, "termoth::Hide");
#[cfg(target_os = "macos")]
define_app_action!(HideOthers, "termoth::HideOthers");
#[cfg(target_os = "macos")]
define_app_action!(ShowAll, "termoth::ShowAll");

fn configure_app_menus(cx: &mut App) {
    cx.on_action(|_: &Quit, cx| request_quit(cx));

    #[cfg(target_os = "macos")]
    {
        cx.on_action(|_: &About, cx| {
            // The menu dispatches from inside a window update, where the window cannot be taken.
            cx.defer(|cx| {
                // Also when another app is in front or the window is minimised.
                cx.activate(true);
                if let Some(window) = workspace_window(cx)
                    && let Err(err) = window.update(cx, |view, window, cx| {
                        window.activate_window();
                        view.show_about(window, cx);
                    })
                {
                    tracing::warn!(error = %err, "could not open About");
                }
            });
        });
        cx.on_action(|_: &Hide, cx| cx.hide());
        cx.on_action(|_: &HideOthers, cx| cx.hide_other_apps());
        cx.on_action(|_: &ShowAll, cx| cx.unhide_other_apps());
        cx.bind_keys([
            KeyBinding::new("cmd-q", Quit, None),
            KeyBinding::new("cmd-h", Hide, None),
            KeyBinding::new("cmd-alt-h", HideOthers, None),
        ]);
        cx.set_menus([Menu::new(APP_NAME).items([
            MenuItem::action("About Termoth", About),
            MenuItem::separator(),
            MenuItem::os_submenu("Services", SystemMenuType::Services),
            MenuItem::separator(),
            MenuItem::action("Hide Termoth", Hide),
            MenuItem::action("Hide Others", HideOthers),
            MenuItem::action("Show All", ShowAll),
            MenuItem::separator(),
            MenuItem::action("Quit Termoth", Quit),
        ])]);
    }

    #[cfg(not(target_os = "macos"))]
    {
        cx.set_menus([Menu::new(APP_NAME).items([MenuItem::action("Quit Termoth", Quit)])]);
    }
}

/// Takes the Dock's Quit and a scripted quit over, which GPUI would let end the app unasked.
#[cfg(target_os = "macos")]
fn take_system_quits() -> async_channel::Receiver<()> {
    // One slot: quits that arrive before the first is taken are one request, and are held too.
    // Only a closed channel, with nobody left to ask, lets the app terminate.
    let (requests, received) = async_channel::bounded(1);
    let held = move || {
        !requests
            .try_send(())
            .is_err_and(|refused| refused.is_closed())
    };
    if let Err(err) = termoth_macos::intercept_quit(held) {
        tracing::warn!(error = %err, "the Dock's Quit ends the app without asking");
    }
    received
}

#[cfg(target_os = "macos")]
fn quit_when_the_system_asks(requests: async_channel::Receiver<()>, cx: &mut App) {
    cx.spawn(async move |cx| {
        while requests.recv().await.is_ok() {
            cx.update(request_quit);
        }
    })
    .detach();
}

/// Takes this start's place as the only app of its folders. `None` when it is to end: another
/// one has come to the front, or did not answer and the person was told. The receiver brings
/// the other starts' requests; with no guard it never yields.
fn claim_instance(tokio: &TokioRuntimeGlobal) -> Option<async_channel::Receiver<ActivateRequest>> {
    let (requests, received) = async_channel::bounded(1);
    let Some(endpoint) = single_instance::default_endpoint() else {
        return Some(received);
    };
    let handle = tokio.handle();
    match handle.block_on(single_instance::claim(endpoint, Limits::DEFAULT)) {
        Claim::Primary(listener) => {
            handle.spawn(single_instance::serve(
                listener,
                requests,
                Limits::DEFAULT.answer,
            ));
        }
        Claim::Unguarded(err) => {
            tracing::warn!(error = %err, "cannot tell whether Termoth already runs; starting");
        }
        Claim::Activated => return None,
        Claim::Unanswered => report_not_answering(),
    }
    Some(received)
}

fn activate_when_asked(requests: async_channel::Receiver<ActivateRequest>, cx: &mut App) {
    cx.spawn(async move |cx| {
        let mut raised: Option<Instant> = None;
        while let Ok(reply) = requests.recv().await {
            // Repeated starts must not keep pulling the window over what the person does: one
            // asked too soon waits, well within the limit for its answer.
            if let Some(at) = raised {
                let wait = RAISE_INTERVAL.saturating_sub(at.elapsed());
                cx.background_executor().timer(wait).await;
            }
            let stays = cx.update(activate_app);
            if stays {
                raised = Some(Instant::now());
            }
            // A start that gave up waiting is not there to hear it.
            let _ = reply.send(stays);
        }
    })
    .detach();
}

struct Notice;

impl Render for Notice {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = cx.global::<TermothTheme>();
        div().size_full().bg(theme.colors.noite)
    }
}

/// A start with no window of the app to show: says why and ends with a failure.
fn report_not_answering() -> ! {
    tracing::error!("another Termoth holds this profile and does not answer");
    // A Windows release build and an app opened from a launcher show no stderr.
    let _ = writeln!(
        std::io::stderr(),
        "termoth: {NOT_ANSWERING} {NOT_ANSWERING_DETAIL}"
    );
    create_application().run(|cx: &mut App| {
        cx.set_app_identity(APP_ID, APP_NAME);
        cx.set_global(TermothTheme::dark());
        cx.on_window_closed(|_, _| std::process::exit(1)).detach();
        let options = WindowOptions {
            window_bounds: Some(WindowBounds::centered(None, size(px(460.0), px(200.0)), cx)),
            app_id: Some(APP_ID.to_owned()),
            ..WindowOptions::default()
        };
        let open_task = cx.open_window(options, |window, cx| {
            let answered = window.prompt(
                PromptLevel::Critical,
                NOT_ANSWERING,
                Some(NOT_ANSWERING_DETAIL),
                &["Close"],
                cx,
            );
            cx.spawn(async move |_| {
                let _ = answered.await;
                std::process::exit(1);
            })
            .detach();
            cx.new(|_| Notice)
        });
        cx.spawn(async move |_| {
            if open_task.await.is_err() {
                std::process::exit(1);
            }
        })
        .detach();
        cx.activate(true);
    });
    std::process::exit(1);
}

fn build_window_options(cx: &App) -> WindowOptions {
    let bounds = WindowBounds::centered(
        None,
        size(px(DEFAULT_WINDOW_WIDTH_PX), px(DEFAULT_WINDOW_HEIGHT_PX)),
        cx,
    );

    #[cfg(target_os = "macos")]
    let (titlebar, window_decorations) = (
        Some(TitlebarOptions {
            title: Some(APP_NAME.into()),
            appears_transparent: true,
            traffic_light_position: Some(point(px(14.0), px(12.5))),
        }),
        None,
    );

    #[cfg(not(target_os = "macos"))]
    let (titlebar, window_decorations) = (
        Some(TitlebarOptions {
            title: Some(APP_NAME.into()),
            appears_transparent: true,
            traffic_light_position: None,
        }),
        Some(WindowDecorations::Client),
    );

    WindowOptions {
        window_bounds: Some(bounds),
        titlebar,
        app_owns_titlebar_drag: true,
        window_background: WindowBackgroundAppearance::Opaque,
        window_min_size: Some(size(
            px(MIN_WINDOW_WIDTH.into()),
            px(MIN_WINDOW_HEIGHT.into()),
        )),
        window_decorations,
        app_id: Some(APP_ID.to_owned()),
        ..WindowOptions::default()
    }
}

fn main() -> ExitCode {
    init_tracing();

    let tokio_global = match TokioRuntimeGlobal::new() {
        Ok(rt) => rt,
        Err(err) => {
            tracing::error!(error = %err, "failed to boot Tokio background runtime");
            return ExitCode::FAILURE;
        }
    };

    // Before any window, daemon connection or state write.
    let Some(activations) = claim_instance(&tokio_global) else {
        return ExitCode::SUCCESS;
    };

    let app = create_application();
    // Before `run`, so that the delegate answers from the start.
    #[cfg(target_os = "macos")]
    let system_quits = take_system_quits();

    app.run(move |cx: &mut App| {
        if let Err(err) = load_bundled_fonts(cx) {
            tracing::warn!(error = %err, "failed to register bundled desktop fonts");
        }

        // Names Termoth to the system's notifications where its bundle does not.
        cx.set_app_identity(APP_ID, APP_NAME);
        cx.set_global(TermothTheme::dark());
        cx.set_global(tokio_global);
        configure_app_menus(cx);
        #[cfg(target_os = "macos")]
        quit_when_the_system_asks(system_quits, cx);

        cx.on_window_closed(|cx, _| {
            if cx.windows().is_empty() {
                cx.quit();
            }
        })
        .detach();

        let options = build_window_options(cx);
        let open_task = cx.open_window(options, |window, cx| {
            cx.new(|cx| WorkspaceView::new(window, cx))
        });
        activate_when_asked(activations, cx);
        cx.spawn(async move |_| {
            if let Err(err) = open_task.await {
                tracing::error!(error = %err, "failed to open Termoth desktop window");
                // The log can be filtered out; this line cannot. A closed stderr is ignored.
                let _ = writeln!(std::io::stderr(), "termoth: could not open the window");
                // Quitting through the platform exits with success, and on macOS `run` never
                // returns. No window means no view, so there is nothing to tear down.
                std::process::exit(1);
            }
        })
        .detach();
        cx.activate(true);
    });

    ExitCode::SUCCESS
}
