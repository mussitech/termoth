#![forbid(unsafe_code)]

use std::process::ExitCode;

#[cfg(not(target_os = "macos"))]
use gpui::WindowDecorations;
#[cfg(target_os = "macos")]
use gpui::point;
use gpui::{
    App, AppContext as _, TitlebarOptions, WindowBackgroundAppearance, WindowBounds, WindowOptions,
    px, size,
};
use termoth_app::runtime::TokioRuntimeGlobal;
use termoth_app::workspace_view::WorkspaceView;
use termoth_daemon::init_tracing;
use termoth_ui::{TermothTheme, create_application, load_bundled_fonts};

const DEFAULT_WINDOW_WIDTH_PX: f32 = 1220.0;
const DEFAULT_WINDOW_HEIGHT_PX: f32 = 780.0;
const MIN_WINDOW_WIDTH_PX: f32 = 640.0;
const MIN_WINDOW_HEIGHT_PX: f32 = 420.0;

fn build_window_options(cx: &App) -> WindowOptions {
    let bounds = WindowBounds::centered(
        None,
        size(px(DEFAULT_WINDOW_WIDTH_PX), px(DEFAULT_WINDOW_HEIGHT_PX)),
        cx,
    );

    #[cfg(target_os = "macos")]
    let (titlebar, window_decorations) = (
        Some(TitlebarOptions {
            title: Some("Termoth".into()),
            appears_transparent: true,
            traffic_light_position: Some(point(px(14.0), px(14.0))),
        }),
        None,
    );

    #[cfg(not(target_os = "macos"))]
    let (titlebar, window_decorations) = (
        Some(TitlebarOptions {
            title: Some("Termoth".into()),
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
        window_min_size: Some(size(px(MIN_WINDOW_WIDTH_PX), px(MIN_WINDOW_HEIGHT_PX))),
        window_decorations,
        app_id: Some("termoth".to_owned()),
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

    create_application().run(move |cx: &mut App| {
        if let Err(err) = load_bundled_fonts(cx) {
            tracing::warn!(error = %err, "failed to register bundled desktop fonts");
        }

        cx.set_global(TermothTheme::dark());
        cx.set_global(tokio_global);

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
        cx.spawn(async move |cx| {
            if let Err(err) = open_task.await {
                tracing::error!(error = %err, "failed to open Termoth desktop window");
                cx.update(|cx| cx.quit());
            }
        })
        .detach();
        cx.activate(true);
    });

    ExitCode::SUCCESS
}
