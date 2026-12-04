#![allow(unsafe_op_in_unsafe_fn)]

use super::{AppEvent, platform};
use anyhow::Result;
use std::{cell::Cell, ptr::null_mut, sync::OnceLock};
use tao::event_loop::EventLoopProxy;
use windows_sys::Win32::{
    Foundation::*,
    System::LibraryLoader::GetModuleHandleW,
    UI::{Shell::*, WindowsAndMessaging::*},
};

const CALLBACK: u32 = WM_APP + 21;
const ICON_ID: u32 = 1;
const REGISTRATION_TIMER: usize = 1;
const KEY_SELECT: u32 = NIN_SELECT | NINF_KEY;

pub enum Event {
    Menu(bool),
    Settings,
    Capture,
}

#[derive(Clone, Copy)]
#[repr(u32)]
pub enum Command {
    Capture = 1,
    Append,
    Translate,
    Clipboard,
    History,
    ToggleBubble,
    Settings,
    Quit,
}

pub struct Tray {
    hwnd: HWND,
    state: Box<State>,
}

struct State {
    proxy: EventLoopProxy<AppEvent>,
    taskbar_created: u32,
    registered: Cell<bool>,
    version4: Cell<bool>,
    data: Cell<NOTIFYICONDATAW>,
}

impl Tray {
    pub fn new(proxy: EventLoopProxy<AppEvent>, english: bool, key: &str) -> Result<Self> {
        static CLASS: OnceLock<u16> = OnceLock::new();
        unsafe {
            let name = windows_sys::w!("FloatAskTrayWindow");
            let module = GetModuleHandleW(std::ptr::null());
            anyhow::ensure!(
                *CLASS.get_or_init(|| RegisterClassW(&WNDCLASSW {
                    lpfnWndProc: Some(window_proc),
                    hInstance: module,
                    lpszClassName: name,
                    ..Default::default()
                })) != 0,
                "无法注册浮问托盘窗口"
            );
            let icon = platform::small_app_icon();
            anyhow::ensure!(!icon.is_null(), "无法加载浮问托盘图标");
            // A hidden top-level window receives Explorer's TaskbarCreated broadcast.
            let hwnd = CreateWindowExW(
                WS_EX_TOOLWINDOW,
                name,
                windows_sys::w!("FloatAsk Tray"),
                WS_POPUP,
                0,
                0,
                0,
                0,
                null_mut(),
                null_mut(),
                module,
                null_mut(),
            );
            if hwnd.is_null() {
                return Err(std::io::Error::last_os_error().into());
            }
            let mut state = Box::new(State {
                proxy,
                taskbar_created: RegisterWindowMessageW(windows_sys::w!("TaskbarCreated")),
                registered: Cell::new(false),
                version4: Cell::new(false),
                data: Cell::new(NOTIFYICONDATAW {
                    cbSize: size_of::<NOTIFYICONDATAW>() as u32,
                    hWnd: hwnd,
                    uID: ICON_ID,
                    hIcon: icon,
                    uFlags: NIF_ICON | NIF_TIP | NIF_MESSAGE | NIF_SHOWTIP,
                    uCallbackMessage: CALLBACK,
                    ..Default::default()
                }),
            });
            SetWindowLongPtrW(hwnd, GWLP_USERDATA, (&mut *state as *mut State) as isize);
            let tray = Self { hwnd, state };
            tray.refresh(english, key);
            tray.state.register();
            Ok(tray)
        }
    }

    pub fn registered(&self) -> bool {
        self.state.registered.get()
    }

    #[cfg(feature = "ui-smoke")]
    pub fn smoke_open_settings(&self) -> Result<()> {
        unsafe {
            anyhow::ensure!(
                self.registered() && self.state.version4.get(),
                "tray registration failed"
            );
            anyhow::ensure!(
                Shell_NotifyIconW(NIM_DELETE, &self.state.data.get()) != 0,
                "Explorer did not find the test tray icon"
            );
            SendMessageW(self.hwnd, self.state.taskbar_created, 0, 0);
            anyhow::ensure!(
                self.registered(),
                "tray did not restore after the TaskbarCreated test"
            );
            let callback = (ICON_ID << 16) | KEY_SELECT;
            anyhow::ensure!(
                PostMessageW(self.hwnd, CALLBACK, 0, callback as isize) != 0,
                "could not deliver the tray test callback"
            );
        }
        Ok(())
    }

    pub fn refresh(&self, english: bool, key: &str) {
        let (prefix, suffix) = match (english, key.is_empty()) {
            (true, false) => ("FloatAsk · ", " capture & explain"),
            (true, true) => ("FloatAsk", ""),
            (false, false) => ("浮问 · ", " 框选解释"),
            (false, true) => ("浮问", ""),
        };
        let mut data = self.state.data.get();
        data.szTip.fill(0);
        let title = prefix
            .encode_utf16()
            .chain(key.encode_utf16())
            .chain(suffix.encode_utf16());
        for (slot, unit) in data.szTip[..127].iter_mut().zip(title) {
            *slot = unit;
        }
        self.state.data.set(data);
        if self.registered() {
            unsafe { Shell_NotifyIconW(NIM_MODIFY, &data) };
        }
    }

    pub fn menu(
        &self,
        english: bool,
        bubble: bool,
        hotkey: &str,
        from_tray: bool,
    ) -> Option<Command> {
        use Command::*;
        let items = [
            (Capture, "框选解释", "Capture & explain", hotkey),
            (
                Append,
                "连续框选（多图）",
                "Capture multiple screenshots",
                "Alt+Shift+Q",
            ),
            (Translate, "截图翻译", "Screenshot translation", "Alt+T"),
            (Clipboard, "解释剪贴板文字", "Explain clipboard text", ""),
            (History, "历史记录…", "History…", ""),
            (ToggleBubble, "显示悬浮球", "Show floating bubble", ""),
            (Settings, "设置…", "Settings…", ""),
            (Quit, "退出浮问", "Quit FloatAsk", ""),
        ];
        unsafe {
            let menu = CreatePopupMenu();
            if menu.is_null() {
                return None;
            }
            for (command, zh, en, shortcut) in items {
                if matches!(command, History | Quit) {
                    AppendMenuW(menu, MF_SEPARATOR, 0, std::ptr::null());
                }
                let label = if english { en } else { zh };
                let mut text: Vec<_> = label.encode_utf16().collect();
                if !shortcut.is_empty() {
                    text.push(9);
                    text.extend(shortcut.encode_utf16());
                }
                text.push(0);
                let flags = if bubble && matches!(command, ToggleBubble) {
                    MF_CHECKED
                } else {
                    MF_STRING
                };
                AppendMenuW(menu, flags, command as usize, text.as_ptr());
            }
            let mut point = POINT::default();
            GetCursorPos(&mut point);
            if from_tray {
                point = self.state.icon_position().unwrap_or(point);
            }
            SetForegroundWindow(self.hwnd);
            let choice = TrackPopupMenu(
                menu,
                TPM_RETURNCMD | TPM_NONOTIFY | TPM_RIGHTBUTTON,
                point.x,
                point.y,
                0,
                self.hwnd,
                std::ptr::null(),
            );
            DestroyMenu(menu);
            PostMessageW(self.hwnd, WM_NULL, 0, 0);
            if choice == 0 && from_tray {
                Shell_NotifyIconW(NIM_SETFOCUS, &self.state.data.get());
            }
            items
                .into_iter()
                .map(|(command, ..)| command)
                .find(|command| *command as i32 == choice)
        }
    }
}

impl State {
    unsafe fn icon_position(&self) -> Option<POINT> {
        let data = self.data.get();
        let id = NOTIFYICONIDENTIFIER {
            cbSize: size_of::<NOTIFYICONIDENTIFIER>() as u32,
            hWnd: data.hWnd,
            uID: data.uID,
            ..Default::default()
        };
        let mut bounds = RECT::default();
        if Shell_NotifyIconGetRect(&id, &mut bounds) != 0
            || bounds.right <= bounds.left
            || bounds.bottom <= bounds.top
        {
            return None;
        }
        Some(POINT {
            x: bounds.left + (bounds.right - bounds.left) / 2,
            y: bounds.top + (bounds.bottom - bounds.top) / 2,
        })
    }

    unsafe fn register(&self) {
        let mut data = self.data.get();
        let added =
            Shell_NotifyIconW(NIM_ADD, &data) != 0 || Shell_NotifyIconW(NIM_MODIFY, &data) != 0;
        self.registered.set(added);
        if added {
            KillTimer(data.hWnd, REGISTRATION_TIMER);
            data.Anonymous.uVersion = NOTIFYICON_VERSION_4;
            self.version4
                .set(Shell_NotifyIconW(NIM_SETVERSION, &data) != 0);
        } else {
            self.version4.set(false);
            SetTimer(data.hWnd, REGISTRATION_TIMER, 2_000, None);
        }
    }
}

impl Drop for Tray {
    fn drop(&mut self) {
        unsafe {
            KillTimer(self.hwnd, REGISTRATION_TIMER);
            Shell_NotifyIconW(NIM_DELETE, &self.state.data.get());
            SetWindowLongPtrW(self.hwnd, GWLP_USERDATA, 0);
            DestroyWindow(self.hwnd);
        }
    }
}

unsafe extern "system" fn window_proc(hwnd: HWND, message: u32, w: WPARAM, l: LPARAM) -> LRESULT {
    let state = GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *const State;
    if let Some(state) = state.as_ref() {
        if (message == state.taskbar_created && message != 0)
            || (message == WM_TIMER && w == REGISTRATION_TIMER)
        {
            state.register();
            return 0;
        }
        if message == CALLBACK {
            let version4 = state.version4.get();
            let code = l as u16 as u32;
            let id = if version4 {
                ((l >> 16) as u16) as u32
            } else {
                w as u32
            };
            if id != ICON_ID {
                return 0;
            }
            let event = match code {
                // The v4 callback leaves wParam undefined for WM_CONTEXTMENU.
                WM_CONTEXTMENU => Event::Menu(true),
                WM_RBUTTONUP if !version4 => Event::Menu(true),
                WM_LBUTTONDBLCLK => Event::Capture,
                NIN_SELECT | KEY_SELECT => Event::Settings,
                WM_LBUTTONUP if !version4 => Event::Settings,
                _ => return 0,
            };
            let _ = state.proxy.send_event(AppEvent::Tray(event));
            return 0;
        }
    }
    DefWindowProcW(hwnd, message, w, l)
}
