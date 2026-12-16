//! Windows front end. Release builds have no console window, so a tray icon
//! shows the server is running and offers Open and Quit. The server runs on
//! its own thread; the main thread runs the Win32 message loop the tray needs.

use crate::{Config, serve, shutdown_signal};
use std::sync::{Arc, Mutex};
use tray_icon::menu::{Menu, MenuEvent, MenuItem, PredefinedMenuItem};
use tray_icon::{Icon, MouseButton, TrayIconBuilder, TrayIconEvent};
use windows_sys::Win32::System::Threading::GetCurrentThreadId;
use windows_sys::Win32::UI::Shell::ShellExecuteW;
use windows_sys::Win32::UI::WindowsAndMessaging::{
    DispatchMessageW, GetMessageW, MB_ICONERROR, MB_OK, MSG, MessageBoxW, PM_NOREMOVE, PeekMessageW,
    PostThreadMessageW, SW_SHOWNORMAL, TranslateMessage, WM_QUIT,
};

pub fn run(cfg: Config) {
    let local = format!("http://localhost:{}", cfg.port);
    let join = cfg.join_url();

    // Make sure this thread has a message queue before the server thread
    // might post WM_QUIT to it (e.g. if the port is taken).
    let main_thread = unsafe {
        let mut msg: MSG = std::mem::zeroed();
        PeekMessageW(&mut msg, std::ptr::null_mut(), 0, 0, PM_NOREMOVE);
        GetCurrentThreadId()
    };

    let (quit_tx, quit_rx) = tokio::sync::oneshot::channel::<()>();
    let quit_tx = Arc::new(Mutex::new(Some(quit_tx)));

    let table_on_ready = format!("{local}/");
    let server = std::thread::spawn(move || {
        let result = tokio::runtime::Runtime::new()
            .map_err(|e| format!("Couldn't start: {e}"))
            .and_then(|rt| {
                let shutdown = async move {
                    tokio::select! {
                        _ = quit_rx => {}
                        _ = shutdown_signal() => {}
                    }
                };
                // Open the TV page once the server is up.
                rt.block_on(serve(cfg, shutdown, move || open(&table_on_ready)))
            });
        if let Err(e) = result {
            error_box(&e);
        }
        // The game is saved by now; end the message loop.
        unsafe { PostThreadMessageW(main_thread, WM_QUIT, 0, 0) };
    });

    let info = MenuItem::new(format!("Players join at {join}"), false, None);
    let open_table = MenuItem::new("Open table (TV)", true, None);
    let open_play = MenuItem::new("Open player page", true, None);
    let quit = MenuItem::new("Save and quit", true, None);
    let menu = Menu::new();
    let _ = menu.append_items(&[
        &info,
        &PredefinedMenuItem::separator(),
        &open_table,
        &open_play,
        &PredefinedMenuItem::separator(),
        &quit,
    ]);

    let (table_id, play_id, quit_id) = (open_table.id().clone(), open_play.id().clone(), quit.id().clone());
    let (table_url, play_url) = (format!("{local}/"), format!("{local}/play"));
    let quit_menu = quit_tx.clone();
    MenuEvent::set_event_handler(Some(Arc::new(move |e: MenuEvent| {
        if e.id == table_id {
            open(&table_url);
        } else if e.id == play_id {
            open(&play_url);
        } else if e.id == quit_id {
            if let Some(tx) = quit_menu.lock().unwrap().take() {
                let _ = tx.send(());
            }
        }
    })));
    let table_url = format!("{local}/");
    TrayIconEvent::set_event_handler(Some(move |e: TrayIconEvent| {
        if let TrayIconEvent::DoubleClick { button: MouseButton::Left, .. } = e {
            open(&table_url);
        }
    }));

    let mut builder = TrayIconBuilder::new()
        .with_menu(Box::new(menu))
        .with_tooltip(format!("Couch Libs\nPlayers join at {join}"));
    if let Ok(icon) = Icon::from_resource(1, None) {
        builder = builder.with_icon(icon);
    }
    let tray = match builder.build() {
        Ok(t) => Some(t),
        Err(e) => {
            // Without a tray there's no way to quit, so don't keep running.
            error_box(&format!("Couldn't create the tray icon: {e}"));
            if let Some(tx) = quit_tx.lock().unwrap().take() {
                let _ = tx.send(());
            }
            None
        }
    };

    unsafe {
        let mut msg: MSG = std::mem::zeroed();
        while GetMessageW(&mut msg, std::ptr::null_mut(), 0, 0) > 0 {
            TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }
    }
    drop(tray); // removes the icon from the tray
    let _ = server.join();
}

fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

/// Open a URL in the default browser.
fn open(url: &str) {
    let (verb, url) = (wide("open"), wide(url));
    unsafe {
        ShellExecuteW(
            std::ptr::null_mut(),
            verb.as_ptr(),
            url.as_ptr(),
            std::ptr::null(),
            std::ptr::null(),
            SW_SHOWNORMAL,
        );
    }
}

fn error_box(text: &str) {
    let (text, title) = (wide(text), wide("Couch Libs"));
    unsafe { MessageBoxW(std::ptr::null_mut(), text.as_ptr(), title.as_ptr(), MB_OK | MB_ICONERROR) };
}
