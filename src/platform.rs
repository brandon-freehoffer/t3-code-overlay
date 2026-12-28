//! The few things that need Windows itself. The overlay only ever asks Windows which window
//! was in front, to hand focus back; it never reads another program or sends it input.
#[cfg(windows)]
mod imp {
    use std::sync::mpsc::Sender;
    use tray_icon::{
        Icon, MouseButton, TrayIcon, TrayIconBuilder, TrayIconEvent,
        menu::{Menu, MenuEvent, MenuItem},
    };
    use windows_sys::Win32::{
        Foundation::{ERROR_ALREADY_EXISTS, GetLastError, HWND, LPARAM, POINT, RECT},
        Graphics::Gdi::{GetMonitorInfoW, MONITOR_DEFAULTTONEAREST, MONITORINFO, MonitorFromWindow},
        System::Threading::{CreateEventW, GetCurrentThreadId, INFINITE, SetEvent, WaitForSingleObject},
        UI::WindowsAndMessaging::{
            EnumThreadWindows, GWL_EXSTYLE, GetCursorPos, GetForegroundWindow, GetWindowLongPtrW, GetWindowRect, GetWindowTextW, IsWindow,
            LWA_ALPHA, SWP_NOACTIVATE, SWP_NOZORDER, SetForegroundWindow, SetLayeredWindowAttributes, SetWindowLongPtrW, SetWindowPos, WS_EX_LAYERED,
            WS_EX_NOACTIVATE, WS_EX_TOOLWINDOW, WS_EX_TRANSPARENT,
        },
    };

    /// Makes the strip a proper overlay window: clicks fall through it, it never takes focus,
    /// and Alt+Tab skips it. Windows shows a layered window only once its opacity is set.
    /// While `movable`, it takes the mouse so it can be dragged, but still never takes focus.
    pub fn style_strip(frame: &eframe::Frame, movable: bool) {
        use raw_window_handle::{HasWindowHandle, RawWindowHandle};
        let Ok(handle) = frame.window_handle() else { return };
        let RawWindowHandle::Win32(handle) = handle.as_raw() else { return };
        let hwnd = handle.hwnd.get() as HWND;
        let through = WS_EX_TRANSPARENT as isize;
        let always = (WS_EX_LAYERED | WS_EX_NOACTIVATE | WS_EX_TOOLWINDOW) as isize;
        // SAFETY: `hwnd` is this process's own live window, used on the thread that owns it.
        unsafe {
            let style = GetWindowLongPtrW(hwnd, GWL_EXSTYLE);
            let wanted = if movable { (style | always) & !through } else { style | always | through };
            if style != wanted {
                SetWindowLongPtrW(hwnd, GWL_EXSTYLE, wanted);
                SetLayeredWindowAttributes(hwnd, 0, 255, LWA_ALPHA);
            }
        }
    }

    /// The mouse position in screen pixels.
    pub fn cursor() -> Option<[f32; 2]> {
        let mut at = POINT { x: 0, y: 0 };
        // SAFETY: `at` outlives the call.
        (unsafe { GetCursorPos(&mut at) } != 0).then_some([at.x as f32, at.y as f32])
    }

    pub struct Focus(HWND);

    pub fn remember_focus() -> Focus {
        // SAFETY: no arguments; may return null.
        Focus(unsafe { GetForegroundWindow() })
    }

    pub fn restore_focus(focus: Focus) {
        // SAFETY: the handle is checked, and a stale one is only ignored.
        unsafe {
            if !focus.0.is_null() && IsWindow(focus.0) != 0 {
                SetForegroundWindow(focus.0);
            }
        }
    }

    /// This program's window with this title, or null.
    fn find(title: &str) -> HWND {
        struct Search {
            title: Vec<u16>,
            found: HWND,
        }
        unsafe extern "system" fn check(hwnd: HWND, search: LPARAM) -> windows_sys::core::BOOL {
            // SAFETY: `search` is the pointer passed below, alive for the whole call.
            let search = unsafe { &mut *(search as *mut Search) };
            let mut text = [0u16; 64];
            let len = unsafe { GetWindowTextW(hwnd, text.as_mut_ptr(), text.len() as i32) };
            if text[..len.max(0) as usize] == search.title[..] {
                search.found = hwnd;
                return 0;
            }
            1
        }
        let mut search = Search { title: title.encode_utf16().collect(), found: std::ptr::null_mut() };
        // SAFETY: only this thread's own windows are visited, and `search` outlives the call.
        unsafe { EnumThreadWindows(GetCurrentThreadId(), Some(check), &mut search as *mut Search as LPARAM) };
        search.found
    }

    /// Puts the panel in front. True once it is there.
    ///
    /// egui's own Focus command is off limits: on Windows it taps Alt through SendInput first,
    /// and that key press would reach the game. Windows lets the program whose hotkey was just
    /// pressed come forward without it.
    pub fn bring_forward(title: &str) -> bool {
        let hwnd = find(title);
        // SAFETY: a live window of this thread.
        !hwnd.is_null()
            && unsafe {
                SetForegroundWindow(hwnd);
                GetForegroundWindow() == hwnd
            }
    }

    /// Moves, and if needed shrinks, the panel so all of it is on its screen. False until its window exists.
    /// Done in real pixels here because egui doesn't say where a screen starts.
    pub fn fit_to_screen(title: &str) -> bool {
        let hwnd = find(title);
        if hwnd.is_null() {
            return false;
        }
        let edges = |r: RECT| [r.left, r.top, r.right, r.bottom];
        // SAFETY: a live window of this thread, and structs that outlive the calls.
        unsafe {
            let mut window: RECT = std::mem::zeroed();
            let mut monitor: MONITORINFO = std::mem::zeroed();
            monitor.cbSize = size_of::<MONITORINFO>() as u32;
            let screen = MonitorFromWindow(hwnd, MONITOR_DEFAULTTONEAREST);
            if GetWindowRect(hwnd, &mut window) != 0 && GetMonitorInfoW(screen, &mut monitor) != 0 {
                let now = edges(window);
                let [l, t, r, b] = super::fit(now, edges(monitor.rcMonitor));
                if now != [l, t, r, b] {
                    SetWindowPos(hwnd, std::ptr::null_mut(), l, t, r - l, b - t, SWP_NOZORDER | SWP_NOACTIVATE);
                }
            }
        }
        true
    }

    /// False when another copy runs already; that copy is then told to show its panel.
    pub fn first_instance(wake: impl Fn() + Send + 'static) -> bool {
        let name: Vec<u16> = "Local\\t3-overlay-show\0".encode_utf16().collect();
        // SAFETY: `name` is NUL-terminated and the handle lives as long as the process.
        unsafe {
            let event = CreateEventW(std::ptr::null(), 0, 0, name.as_ptr());
            if event.is_null() {
                return true;
            }
            if GetLastError() == ERROR_ALREADY_EXISTS {
                SetEvent(event);
                return false;
            }
            let event = event as usize;
            std::thread::spawn(move || {
                while WaitForSingleObject(event as _, INFINITE) == 0 {
                    wake();
                }
            });
        }
        true
    }

    pub struct Tray(#[allow(dead_code)] TrayIcon);

    pub fn tray(actions: Sender<super::TrayAction>, wake: impl Fn() + Send + Sync + Clone + 'static) -> Option<Tray> {
        let menu = Menu::new();
        let open = MenuItem::new("Open T3 Overlay", true, None);
        let quit = MenuItem::new("Quit", true, None);
        menu.append_items(&[&open, &quit]).ok()?;
        let icon = crate::theme::icon();
        let tray = TrayIconBuilder::new()
            .with_tooltip("T3 Overlay")
            .with_icon(Icon::from_rgba(icon.rgba, icon.width, icon.height).ok()?)
            .with_menu(Box::new(menu))
            .with_menu_on_left_click(false)
            .build()
            .ok()?;
        let (quit_id, sender, wake2) = (quit.id().clone(), actions.clone(), wake.clone());
        MenuEvent::set_event_handler(Some(std::sync::Arc::new(move |e: MenuEvent| {
            let action = if e.id == quit_id { super::TrayAction::Quit } else { super::TrayAction::Open };
            let _ = sender.send(action);
            wake2();
        })));
        TrayIconEvent::set_event_handler(Some(move |e: TrayIconEvent| {
            if let TrayIconEvent::Click { button: MouseButton::Left, button_state: tray_icon::MouseButtonState::Up, .. } = e {
                let _ = actions.send(super::TrayAction::Open);
                wake();
            }
        }));
        Some(Tray(tray))
    }
}

#[cfg(not(windows))]
mod imp {
    use std::sync::mpsc::Sender;
    pub struct Focus;
    pub fn remember_focus() -> Focus {
        Focus
    }
    pub fn restore_focus(_: Focus) {}
    pub fn fit_to_screen(_: &str) -> bool {
        true
    }
    pub fn style_strip(frame: &eframe::Frame, movable: bool) {
        let _ = (frame, movable);
    }
    pub fn cursor() -> Option<[f32; 2]> {
        None
    }
    pub fn first_instance(_: impl Fn() + Send + 'static) -> bool {
        true
    }
    pub struct Tray;
    pub fn tray(_: Sender<TrayAction>, _: impl Fn() + Send + Sync + Clone + 'static) -> Option<Tray> {
        None
    }
    use super::TrayAction;
}

#[cfg_attr(not(windows), allow(dead_code))]
pub enum TrayAction {
    Open,
    Quit,
}

pub use imp::*;

/// Where a window has to go to be entirely on the screen. Both are left, top, right, bottom.
#[cfg(any(windows, test))]
fn fit(window: [i32; 4], screen: [i32; 4]) -> [i32; 4] {
    let mut out = window;
    for (start, end) in [(0, 2), (1, 3)] {
        let size = (window[end] - window[start]).min(screen[end] - screen[start]);
        out[start] = window[start].clamp(screen[start], screen[end] - size);
        out[end] = out[start] + size;
    }
    out
}

#[cfg(test)]
mod tests {
    use super::fit;

    #[test]
    fn the_panel_ends_up_on_its_screen() {
        let screen = [0, 0, 1600, 1000];
        assert_eq!(fit([100, 50, 540, 670], screen), [100, 50, 540, 670]);
        assert_eq!(fit([100, 50, 1800, 1350], screen), screen);
        assert_eq!(fit([1400, 800, 1840, 1420], screen), [1160, 380, 1600, 1000]);
        // A second screen to the left.
        assert_eq!(fit([-2000, 100, -1560, 720], [-1920, 0, 0, 1080]), [-1920, 100, -1480, 720]);
    }
}
