mod app;
mod desktop;
mod extras;
mod fsops;
mod menu;
mod model;
mod textedit;
mod theme;
mod ui;
mod watch;

use gpui::{App, AppContext, Bounds, KeyBinding, WindowBackgroundAppearance, WindowBounds, WindowOptions, actions, point, prelude::*, px, size};

use model::Config;
use gpui_platform::application;

use app::FilesApp;

actions!(
    kfiles,
    [
        MoveUp,
        MoveDown,
        MoveLeft,
        MoveRight,
        ExtendUp,
        ExtendDown,
        SelectFirst,
        SelectLast,
        SelectAll,
        OpenSelected,
        GoUp,
        GoBack,
        GoForward,
        Refresh,
        NewTab,
        CloseTab,
        NextTab,
        PrevTab,
        ToggleHidden,
        TrashSelected,
        DeletePermanent,
        Cut,
        Copy,
        Paste,
        Rename,
        NewFolder,
        NewFile,
        Undo,
        Redo,
        Properties,
        FocusAddress,
        FocusSearch,
        TogglePreview,
        ToggleDual,
        SwitchPane,
        CopyToOther,
        MoveToOther,
        ViewDetails,
        ViewGrid,
        ViewColumns,
        ViewList,
        ViewCards,
        ViewAdaptive,
        ReopenTab,
        SmartExtract,
        SearchContents,
        OpenPalette,
        OpenTerminal,
        CopyPath,
        Escape,
        ZoomIn,
        ZoomOut,
        ZoomReset,
        OpenSettings,
        ToggleFolders,
        Quit,
    ]
);

fn main() {
    fsops::init_icon_theme();
    let start_paths = fsops::startup_paths(std::env::args_os().skip(1));
    if desktop::handoff_to_running(&start_paths) {
        return;
    }
    if !desktop::become_primary() {
        let _ = desktop::handoff_to_running(&start_paths);
        return;
    }
    desktop::install_desktop_entry();
    let startup = Config::load();
    if startup.default_file_manager {
        desktop::sync_default_file_manager(true);
    }
    let animations = startup.animations;
    let background = startup.window_background();
    application().run(move |cx: &mut App| {
        cx.set_reduce_motion(!animations);
        // Plain keys are disabled while a text field is being edited (context "Editing"),
        // so typing is delivered to the text field instead.
        macro_rules! k {
            ($keys:expr, $action:expr) => {
                KeyBinding::new($keys, $action, Some("KFiles && !Editing && !Dialog"))
            };
        }
        cx.bind_keys([
            k!("up", MoveUp),
            k!("down", MoveDown),
            k!("left", MoveLeft),
            k!("right", MoveRight),
            k!("shift-up", ExtendUp),
            k!("shift-down", ExtendDown),
            k!("home", SelectFirst),
            k!("end", SelectLast),
            k!("ctrl-a", SelectAll),
            k!("enter", OpenSelected),
            KeyBinding::new("backspace", GoBack, Some("KFiles && !Editing && !Dialog && !TypeAhead")),
            k!("alt-left", GoBack),
            k!("alt-right", GoForward),
            k!("alt-up", GoUp),
            k!("f5", Refresh),
            k!("ctrl-r", Refresh),
            k!("ctrl-t", NewTab),
            k!("ctrl-w", CloseTab),
            k!("ctrl-tab", NextTab),
            k!("ctrl-shift-tab", PrevTab),
            k!("ctrl-h", ToggleHidden),
            k!("delete", TrashSelected),
            k!("shift-delete", DeletePermanent),
            k!("ctrl-x", Cut),
            k!("ctrl-c", Copy),
            k!("ctrl-v", Paste),
            k!("f2", Rename),
            k!("ctrl-shift-n", NewFolder),
            k!("ctrl-alt-n", NewFile),
            k!("ctrl-z", Undo),
            k!("ctrl-shift-z", Redo),
            k!("ctrl-y", Redo),
            k!("alt-enter", Properties),
            k!("ctrl-l", FocusAddress),
            k!("ctrl-f", FocusSearch),
            k!("ctrl-e", FocusSearch),
            k!("ctrl-shift-f", SearchContents),
            k!("alt-p", TogglePreview),
            k!("f3", ToggleDual),
            k!("tab", SwitchPane),
            k!("alt-c", CopyToOther),
            k!("alt-m", MoveToOther),
            k!("ctrl-1", ViewDetails),
            k!("ctrl-2", ViewGrid),
            k!("ctrl-3", ViewColumns),
            k!("ctrl-4", ViewList),
            k!("ctrl-5", ViewCards),
            k!("ctrl-6", ViewAdaptive),
            k!("ctrl-shift-t", ReopenTab),
            k!("ctrl-shift-e", SmartExtract),
            KeyBinding::new("space", TogglePreview, Some("KFiles && !Editing && !Dialog && !TypeAhead")),
            k!("ctrl-shift-p", OpenPalette),
            k!("f4", OpenTerminal),
            k!("ctrl-shift-c", CopyPath),
            k!("escape", Escape),
            k!("ctrl-=", ZoomIn),
            k!("ctrl-+", ZoomIn),
            k!("ctrl--", ZoomOut),
            k!("ctrl-0", ZoomReset),
            k!("ctrl-,", OpenSettings),
            k!("f7", ToggleFolders),
            k!("f11", TogglePreview),
            KeyBinding::new("ctrl-q", Quit, None),
        ]);
        open_files_window(start_paths, background, cx);
        cx.activate(true);
    });
}

pub fn open_files_window(paths: Vec<std::path::PathBuf>, background: WindowBackgroundAppearance, cx: &mut App) {
    let cfg = Config::load();
    let bounds = match (cfg.remember_window, cfg.win_x, cfg.win_y, cfg.win_w, cfg.win_h) {
        (true, Some(x), Some(y), Some(w), Some(h)) if w >= 640 && h >= 400 => {
            Bounds { origin: point(px(x as f32), px(y as f32)), size: size(px(w as f32), px(h as f32)) }
        }
        _ => Bounds::centered(None, size(px(1280.), px(780.)), cx),
    };
    open_files_window_with(bounds, background, cx, move |cx| FilesApp::open(paths, cx));
}

pub fn open_files_window_tab(
    tab: model::Tab,
    source: &gpui::Window,
    background: WindowBackgroundAppearance,
    cx: &mut App,
) {
    let cfg = Config::load();
    let size = match (cfg.win_w, cfg.win_h) {
        (Some(w), Some(h)) if w >= 640 && h >= 400 => size(px(w as f32), px(h as f32)),
        _ => source.viewport_size(),
    };
    let origin = source.bounds().origin;
    let bounds = Bounds {
        origin: point(origin.x + px(36.), origin.y + px(36.)),
        size,
    };
    open_files_window_with(bounds, background, cx, move |cx| FilesApp::open_detached(tab, cx));
}

fn open_files_window_with(
    bounds: Bounds<gpui::Pixels>,
    background: WindowBackgroundAppearance,
    cx: &mut App,
    build: impl FnOnce(&mut gpui::Context<FilesApp>) -> FilesApp + 'static,
) {
    cx.open_window(
        WindowOptions {
            window_bounds: Some(WindowBounds::Windowed(bounds)),
            app_id: Some("kfiles".into()),
            window_background: background,
            ..Default::default()
        },
        move |window, cx| {
            let view = cx.new(build);
            let focus = view.read(cx).focus.clone();
            window.focus(&focus, cx);
            let close_view = view.clone();
            window.on_window_should_close(cx, move |_, cx| {
                close_view
                    .update(cx, |this, cx| {
                        if this.transfer_running() && !this.allow_close {
                            this.dialog = Some(crate::model::Dialog::ConfirmQuitTransfer);
                            cx.notify();
                            false
                        } else if this.allow_close || !this.cfg.confirm_close_tabs || this.tabs.len() <= 1 {
                            this.flush_save();
                            true
                        } else {
                            this.dialog = Some(crate::model::Dialog::ConfirmClose);
                            cx.notify();
                            false
                        }
                    })
            });
            view
        },
    )
    .detach_and_log_err(cx);
}
