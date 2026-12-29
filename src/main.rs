mod app;
mod cmd;
mod desktop;
mod extras;
mod fsops;
mod journal;
mod menu;
mod model;
mod servicemenu;
mod shortcuts;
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

fn key_of(cfg: &Config, id: &str, fallback: &'static str) -> &'static str {
    let chosen = shortcuts::keys_for(&cfg.shortcuts, id);
    if chosen == fallback {
        fallback
    } else {
        Box::leak(chosen.into_boxed_str())
    }
}

pub fn bind_app_keys(cx: &mut App, cfg: &Config) {
    cx.clear_key_bindings();
    let ctx = Some("KFiles && !Editing && !Dialog && !Menu");
    let menu_ctx = Some("KFiles && Menu && !Editing && !Dialog");
    macro_rules! k {
        ($keys:expr, $action:expr) => {
            KeyBinding::new($keys, $action, ctx)
        };
    }
    cx.bind_keys([
        k!("up", MoveUp),
        k!("down", MoveDown),
        k!("left", MoveLeft),
        k!("right", MoveRight),
        KeyBinding::new("up", MoveUp, menu_ctx),
        KeyBinding::new("down", MoveDown, menu_ctx),
        KeyBinding::new("left", MoveLeft, menu_ctx),
        KeyBinding::new("right", MoveRight, menu_ctx),
        KeyBinding::new(key_of(cfg, "open", "enter"), OpenSelected, menu_ctx),
        k!("shift-up", ExtendUp),
        k!("shift-down", ExtendDown),
        k!("home", SelectFirst),
        k!("end", SelectLast),
        k!(key_of(cfg, "select_all", "ctrl-a"), SelectAll),
        k!(key_of(cfg, "open", "enter"), OpenSelected),
        KeyBinding::new("backspace", GoBack, Some("KFiles && !Editing && !Dialog && !TypeAhead && !Menu")),
        k!(key_of(cfg, "back", "alt-left"), GoBack),
        k!(key_of(cfg, "forward", "alt-right"), GoForward),
        k!(key_of(cfg, "up", "alt-up"), GoUp),
        k!(key_of(cfg, "refresh", "f5"), Refresh),
        k!("ctrl-r", Refresh),
        k!(key_of(cfg, "new_tab", "ctrl-t"), NewTab),
        k!(key_of(cfg, "close_tab", "ctrl-w"), CloseTab),
        k!("ctrl-tab", NextTab),
        k!("ctrl-shift-tab", PrevTab),
        k!(key_of(cfg, "hidden", "ctrl-h"), ToggleHidden),
        k!(key_of(cfg, "trash", "delete"), TrashSelected),
        k!(key_of(cfg, "delete", "shift-delete"), DeletePermanent),
        k!(key_of(cfg, "cut", "ctrl-x"), Cut),
        k!(key_of(cfg, "copy", "ctrl-c"), Copy),
        k!(key_of(cfg, "paste", "ctrl-v"), Paste),
        k!(key_of(cfg, "rename", "f2"), Rename),
        k!(key_of(cfg, "new_folder", "ctrl-shift-n"), NewFolder),
        k!(key_of(cfg, "new_file", "ctrl-alt-n"), NewFile),
        k!(key_of(cfg, "undo", "ctrl-z"), Undo),
        k!(key_of(cfg, "redo", "ctrl-shift-z"), Redo),
        k!("ctrl-y", Redo),
        k!(key_of(cfg, "properties", "alt-enter"), Properties),
        k!(key_of(cfg, "address", "ctrl-l"), FocusAddress),
        k!(key_of(cfg, "search", "ctrl-f"), FocusSearch),
        k!("ctrl-e", FocusSearch),
        k!("ctrl-shift-f", SearchContents),
        k!("alt-p", TogglePreview),
        k!(key_of(cfg, "split", "f3"), ToggleDual),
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
        KeyBinding::new("space", TogglePreview, Some("KFiles && !Editing && !Dialog && !TypeAhead && !Menu")),
        k!(key_of(cfg, "palette", "ctrl-shift-p"), OpenPalette),
        k!(key_of(cfg, "terminal", "f4"), OpenTerminal),
        k!(key_of(cfg, "copy_path", "ctrl-shift-c"), CopyPath),
        KeyBinding::new("escape", Escape, Some("KFiles && !Editing && !Dialog")),
        k!("ctrl-=", ZoomIn),
        k!("ctrl-+", ZoomIn),
        k!("ctrl--", ZoomOut),
        k!("ctrl-0", ZoomReset),
        k!(key_of(cfg, "settings", "ctrl-,"), OpenSettings),
        k!(key_of(cfg, "folders", "f7"), ToggleFolders),
        k!(key_of(cfg, "preview", "f11"), TogglePreview),
        KeyBinding::new(key_of(cfg, "quit", "ctrl-q"), Quit, None),
    ]);
}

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
        bind_app_keys(cx, &startup);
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
                            this.set_dialog(crate::model::Dialog::ConfirmQuitTransfer);
                            cx.notify();
                            false
                        } else if this.allow_close || !this.cfg.confirm_close_tabs || this.tabs.len() <= 1 {
                            this.flush_save();
                            true
                        } else {
                            this.set_dialog(crate::model::Dialog::ConfirmClose);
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
