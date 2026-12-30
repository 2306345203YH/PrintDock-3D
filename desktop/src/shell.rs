use crate::Shared;
use anyhow::{Context, Result};
use std::{ptr, sync::Arc};
use tao::{
    dpi::LogicalSize,
    event::{Event, WindowEvent},
    event_loop::{ControlFlow, EventLoopBuilder},
    platform::{
        run_return::EventLoopExtRunReturn,
        windows::{IconExtWindows, WindowBuilderExtWindows},
    },
    window::{Icon, WindowBuilder},
};
use tray_icon::{
    MouseButton, MouseButtonState, TrayIconBuilder, TrayIconEvent,
    menu::{Menu, MenuEvent, MenuItem, PredefinedMenuItem},
};
use windows_sys::Win32::UI::WindowsAndMessaging::{
    FindWindowW, MB_OK, MB_SETFOREGROUND, MessageBoxW, SW_RESTORE, SetForegroundWindow, ShowWindow,
};
use wry::{NewWindowResponse, WebContext, WebViewBuilder};

const CLASS: &str = "PrintDock.Desktop";
const TITLE: &str = "PrintDock";

fn wide(text: &str) -> Vec<u16> {
    text.encode_utf16().chain([0]).collect()
}

pub fn message(text: &str) {
    // The dialog is synchronous. Both UTF-16 strings live through MessageBoxW.
    unsafe {
        MessageBoxW(
            ptr::null_mut(),
            wide(text).as_ptr(),
            wide(TITLE).as_ptr(),
            MB_OK | MB_SETFOREGROUND,
        );
    }
}

pub fn restore() -> bool {
    unsafe {
        let window = FindWindowW(wide(CLASS).as_ptr(), ptr::null());
        if window.is_null() {
            return false;
        }
        ShowWindow(window, SW_RESTORE);
        SetForegroundWindow(window);
    }
    true
}

enum Action {
    Show,
    Credentials,
    Exit,
}

pub fn open(state: Shared, port: u16) -> Result<()> {
    let mut events = EventLoopBuilder::<Action>::with_user_event().build();
    let mut builder = WindowBuilder::new()
        .with_title(TITLE)
        .with_window_classname(CLASS)
        .with_visible(false)
        .with_window_icon(Some(Icon::from_resource(1, None)?))
        .with_taskbar_icon(Some(Icon::from_resource(1, Some((48, 48).into()))?))
        .with_min_inner_size(LogicalSize::new(380, 480));
    if let Some(screen) = events.primary_monitor() {
        let size = screen.size().to_logical::<f64>(screen.scale_factor());
        builder = builder.with_inner_size(LogicalSize::new(
            (size.width * 0.92).min(1360.),
            (size.height * 0.84).min(880.),
        ));
    }
    let window = builder.build(&events)?;
    let data = state.home.join(".local/webview");
    std::fs::create_dir_all(&data)?;
    let mut context = WebContext::new(Some(data));
    // The trailing slash keeps the port and authority boundary unambiguous.
    let local = format!("http://127.0.0.1:{port}/");
    let view = WebViewBuilder::new_with_web_context(&mut context)
        .with_url(local.clone())
        .with_navigation_handler(move |url| url.starts_with(&local))
        .with_new_window_req_handler(|_, _| NewWindowResponse::Deny)
        .with_devtools(false)
        .build(&window)
        .context("无法启动桌面窗口，请检查 Microsoft Edge WebView2 运行时")?;

    let menu = Menu::new();
    menu.append(&MenuItem::with_id("show", "显示窗口", true, None))?;
    if state.remote.is_some() {
        menu.append(&MenuItem::with_id("login", "查看网页登录信息", true, None))?;
    }
    menu.append(&PredefinedMenuItem::separator())?;
    menu.append(&MenuItem::with_id("exit", "退出", true, None))?;
    let _tray = TrayIconBuilder::new()
        .with_icon(tray_icon::Icon::from_resource(1, None)?)
        .with_tooltip(TITLE)
        .with_menu(Box::new(menu))
        .with_menu_on_left_click(false)
        .build()?;

    let proxy = events.create_proxy();
    MenuEvent::set_event_handler(Some(Arc::new(move |e| {
        let action = match e.id.as_ref() {
            "show" => Action::Show,
            "login" => Action::Credentials,
            "exit" => Action::Exit,
            _ => return,
        };
        let _ = proxy.send_event(action);
    })));
    let proxy = events.create_proxy();
    TrayIconEvent::set_event_handler(Some(move |event| {
        if matches!(
            event,
            TrayIconEvent::Click {
                button: MouseButton::Left,
                button_state: MouseButtonState::Up,
                ..
            }
        ) {
            let _ = proxy.send_event(Action::Show);
        }
    }));

    window.set_visible(true);
    events.run_return(|event, _, control| {
        *control = ControlFlow::Wait;
        match event {
            Event::WindowEvent {
                event: WindowEvent::CloseRequested,
                ..
            } => window.set_visible(false),
            Event::UserEvent(Action::Show) => {
                window.set_visible(true);
                if window.is_minimized() {
                    window.set_minimized(false);
                }
                window.set_focus();
                let _ = view.focus();
            }
            Event::UserEvent(Action::Credentials) => {
                if let Some(remote) = &state.remote {
                    match crate::secrets::decrypt(&remote.password) {
                        Ok(password) => message(&format!(
                            "https://{}/\n\n用户名  operator\n密码  {password}",
                            remote.address
                        )),
                        Err(_) => {
                            message("无法读取网页登录密码，请使用保存凭据时的 Windows 账户。")
                        }
                    }
                }
            }
            Event::UserEvent(Action::Exit) => *control = ControlFlow::Exit,
            _ => {}
        }
    });
    Ok(())
}
