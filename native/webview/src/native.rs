#![allow(unsafe_op_in_unsafe_fn)]

use super::{AppEvent, Mode};
use anyhow::Result;
use std::{cell::RefCell, ptr::null_mut, sync::OnceLock};
use tao::event_loop::EventLoopProxy;
use windows_sys::Win32::{
    Foundation::*,
    Graphics::Gdi::*,
    System::{LibraryLoader::GetModuleHandleW, Registry::*},
    UI::{HiDpi::GetDpiForWindow, Input::KeyboardAndMouse::*, WindowsAndMessaging::*},
};

const BUBBLE_WIDTH: i32 = 348;
const BUBBLE_HEIGHT: i32 = 72;
const SELECTION_KEY: COLORREF = 0xff00ff;

#[derive(Clone, Copy)]
pub enum Action {
    Capture(Mode),
    Clipboard,
    History,
    Settings,
    Menu,
    Dismiss,
    Move(i32, i32),
}

pub struct Surface {
    hwnd: HWND,
    state: Box<State>,
}

struct State {
    proxy: EventLoopProxy<AppEvent>,
    is_bubble: bool,
    kind: RefCell<Kind>,
}

enum Kind {
    Bubble(Bubble),
    Overlay(Overlay),
}

struct Bubble {
    english: bool,
    theme: String,
    drag: Option<(POINT, RECT)>,
    dragged: bool,
    pressed: Option<usize>,
    focused: usize,
}

struct Overlay {
    id: u64,
    english: bool,
    colors: Colors,
    start: Option<POINT>,
    current: POINT,
    dpi: u32,
}

impl Surface {
    fn create(
        title: *const u16,
        proxy: EventLoopProxy<AppEvent>,
        kind: Kind,
        origin: POINT,
    ) -> Result<Self> {
        static CLASS_ATOM: OnceLock<u16> = OnceLock::new();
        unsafe {
            let class = windows_sys::w!("FloatAskNativeSurface");
            let instance = GetModuleHandleW(std::ptr::null());
            let atom = *CLASS_ATOM.get_or_init(|| {
                RegisterClassW(&WNDCLASSW {
                    lpfnWndProc: Some(window_proc),
                    hInstance: instance,
                    hCursor: LoadCursorW(null_mut(), IDC_ARROW),
                    lpszClassName: class,
                    ..Default::default()
                })
            });
            anyhow::ensure!(atom != 0, "无法注册浮问原生窗口");
            let mut state = Box::new(State {
                proxy,
                is_bubble: matches!(&kind, Kind::Bubble(_)),
                kind: RefCell::new(kind),
            });
            let hwnd = CreateWindowExW(
                WS_EX_TOOLWINDOW | WS_EX_TOPMOST | WS_EX_LAYERED,
                class,
                title,
                WS_POPUP,
                origin.x,
                origin.y,
                1,
                1,
                null_mut(),
                null_mut(),
                instance,
                null_mut(),
            );
            if hwnd.is_null() {
                return Err(std::io::Error::last_os_error().into());
            }
            SetWindowLongPtrW(hwnd, GWLP_USERDATA, (&mut *state as *mut State) as isize);
            super::platform::suppress_window_outline(hwnd as isize);
            Ok(Self { hwnd, state })
        }
    }

    pub fn bubble(
        proxy: EventLoopProxy<AppEvent>,
        english: bool,
        theme: String,
        position: Option<(i32, i32)>,
    ) -> Result<Self> {
        let title = if english {
            windows_sys::w!("FloatAsk")
        } else {
            windows_sys::w!("浮问")
        };
        unsafe {
            let point = position.map_or(POINT::default(), |(x, y)| POINT { x, y });
            let monitor = MonitorFromPoint(
                point,
                if position.is_some() {
                    MONITOR_DEFAULTTONULL
                } else {
                    MONITOR_DEFAULTTOPRIMARY
                },
            );
            let monitor = if monitor.is_null() {
                MonitorFromPoint(POINT::default(), MONITOR_DEFAULTTOPRIMARY)
            } else {
                monitor
            };
            let work = monitor_work_area(monitor).ok_or_else(|| std::io::Error::last_os_error())?;
            let position = position.filter(|_| PtInRect(&work, point) != 0);
            // Create the hidden HWND on its destination monitor to get its DPI immediately.
            let origin = position.map_or(
                POINT {
                    x: work.left,
                    y: work.top,
                },
                |_| point,
            );
            let window = Self::create(
                title,
                proxy,
                Kind::Bubble(Bubble {
                    english,
                    theme,
                    drag: None,
                    dragged: false,
                    pressed: None,
                    focused: 1,
                }),
                origin,
            )?;
            let dpi = GetDpiForWindow(window.hwnd);
            let w = scale(BUBBLE_WIDTH, dpi);
            let h = scale(BUBBLE_HEIGHT, dpi);
            let (x, y) = position.unwrap_or((
                work.right - w - scale(28, dpi),
                work.bottom - h - scale(50, dpi),
            ));
            let point = clamp_to_work_area(rect(x, y, x + w, y + h), work);
            if let Kind::Bubble(bubble) = &*window.state.kind.borrow() {
                render_bubble(window.hwnd, bubble, dpi, Some(&point))?;
            }
            window.show(true);
            Ok(window)
        }
    }

    pub fn overlay(
        proxy: EventLoopProxy<AppEvent>,
        id: u64,
        english: bool,
        theme: &str,
    ) -> Result<Self> {
        let window = Self::create(
            windows_sys::w!("FloatAsk Selection"),
            proxy,
            Kind::Overlay(Overlay {
                id,
                english,
                colors: Colors::for_theme(theme),
                start: None,
                current: POINT::default(),
                dpi: 96,
            }),
            POINT::default(),
        )?;
        let [x, y, w, h] = super::desktop::virtual_bounds();
        unsafe {
            if SetLayeredWindowAttributes(window.hwnd, SELECTION_KEY, 145, LWA_COLORKEY | LWA_ALPHA)
                == 0
                || SetWindowPos(window.hwnd, HWND_TOPMOST, x, y, w, h, SWP_SHOWWINDOW) == 0
            {
                return Err(std::io::Error::last_os_error().into());
            }
            SetForegroundWindow(window.hwnd);
            SetFocus(window.hwnd);
            UpdateWindow(window.hwnd);
        }
        Ok(window)
    }

    pub fn show(&self, visible: bool) {
        unsafe {
            if visible {
                SetWindowPos(
                    self.hwnd,
                    HWND_TOPMOST,
                    0,
                    0,
                    0,
                    0,
                    SWP_NOSIZE | SWP_NOMOVE | SWP_SHOWWINDOW | SWP_NOACTIVATE,
                );
            } else {
                ShowWindow(self.hwnd, SW_HIDE);
            }
        }
    }

    pub fn update(&mut self, english: bool, theme: &str) {
        if let Kind::Bubble(bubble) = self.state.kind.get_mut() {
            if bubble.english == english && bubble.theme == theme {
                return;
            }
            bubble.english = english;
            bubble.theme = theme.into();
            unsafe {
                SetWindowTextW(
                    self.hwnd,
                    if english {
                        windows_sys::w!("FloatAsk")
                    } else {
                        windows_sys::w!("浮问")
                    },
                );
                InvalidateRect(self.hwnd, std::ptr::null(), 0);
            }
        }
    }

    #[cfg(feature = "ui-smoke")]
    pub fn hwnd(&self) -> HWND {
        self.hwnd
    }
}

impl Drop for Surface {
    fn drop(&mut self) {
        unsafe {
            SetWindowLongPtrW(self.hwnd, GWLP_USERDATA, 0);
            DestroyWindow(self.hwnd);
        }
    }
}

unsafe extern "system" fn window_proc(hwnd: HWND, msg: u32, w: WPARAM, l: LPARAM) -> LRESULT {
    let state = GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *mut State;
    if state.is_null() {
        return DefWindowProcW(hwnd, msg, w, l);
    }
    if msg == WM_ERASEBKGND {
        return 1;
    }
    if msg == WM_DPICHANGED && (*state).is_bubble {
        return resize_for_dpi(hwnd, w, l);
    }
    let state = &*state;
    // Synchronous Win32 calls can dispatch nested focus and capture messages.
    let Ok(mut kind) = state.kind.try_borrow_mut() else {
        return DefWindowProcW(hwnd, msg, w, l);
    };
    match &mut *kind {
        Kind::Bubble(bubble) => bubble_message(bubble, &state.proxy, hwnd, msg, w, l),
        Kind::Overlay(overlay) => overlay_message(overlay, &state.proxy, hwnd, msg, w, l),
    }
}

fn scale(value: i32, dpi: u32) -> i32 {
    (value * dpi as i32 + 48) / 96
}

fn mouse(l: LPARAM) -> POINT {
    POINT {
        x: l as i16 as i32,
        y: (l >> 16) as i16 as i32,
    }
}

fn rect(left: i32, top: i32, right: i32, bottom: i32) -> RECT {
    RECT {
        left,
        top,
        right,
        bottom,
    }
}

unsafe fn monitor_work_area(monitor: HMONITOR) -> Option<RECT> {
    let mut info = MONITORINFO {
        cbSize: size_of::<MONITORINFO>() as u32,
        ..Default::default()
    };
    (GetMonitorInfoW(monitor, &mut info) != 0).then_some(info.rcWork)
}

fn clamp_to_work_area(frame: RECT, work: RECT) -> POINT {
    let width = frame.right - frame.left;
    let height = frame.bottom - frame.top;
    POINT {
        x: frame
            .left
            .clamp(work.left, (work.right - width).max(work.left)),
        y: frame
            .top
            .clamp(work.top, (work.bottom - height).max(work.top)),
    }
}

unsafe fn keep_bubble_visible(hwnd: HWND) -> Option<POINT> {
    let mut frame = RECT::default();
    if GetWindowRect(hwnd, &mut frame) == 0 {
        return None;
    }
    let work = monitor_work_area(MonitorFromWindow(hwnd, MONITOR_DEFAULTTONEAREST))?;
    let position = clamp_to_work_area(frame, work);
    if (position.x, position.y) != (frame.left, frame.top) {
        SetWindowPos(
            hwnd,
            null_mut(),
            position.x,
            position.y,
            0,
            0,
            SWP_NOSIZE | SWP_NOZORDER | SWP_NOACTIVATE,
        );
        // A monitor change can resize and reposition the window in WM_DPICHANGED.
        if GetWindowRect(hwnd, &mut frame) == 0 {
            return None;
        }
    }
    Some(POINT {
        x: frame.left,
        y: frame.top,
    })
}

fn drag_rect(a: POINT, b: POINT) -> RECT {
    rect(a.x.min(b.x), a.y.min(b.y), a.x.max(b.x), a.y.max(b.y))
}

const BUTTON_EDGES: [i32; 8] = [15, 57, 143, 181, 219, 257, 295, 333];
const BUTTON_ACTIONS: [Option<Action>; 7] = [
    None,
    Some(Action::Capture(Mode::Explain)),
    Some(Action::Capture(Mode::Append)),
    Some(Action::Capture(Mode::Translate)),
    Some(Action::Clipboard),
    Some(Action::History),
    Some(Action::Settings),
];

unsafe fn resize_for_dpi(hwnd: HWND, w: WPARAM, l: LPARAM) -> LRESULT {
    let suggested = *(l as *const RECT);
    let dpi = w as u16 as u32;
    SetWindowPos(
        hwnd,
        null_mut(),
        suggested.left,
        suggested.top,
        scale(BUBBLE_WIDTH, dpi),
        scale(BUBBLE_HEIGHT, dpi),
        SWP_NOZORDER | SWP_NOACTIVATE,
    );
    InvalidateRect(hwnd, std::ptr::null(), 0);
    0
}

unsafe fn bubble_message(
    bubble: &mut Bubble,
    proxy: &EventLoopProxy<AppEvent>,
    hwnd: HWND,
    msg: u32,
    w: WPARAM,
    l: LPARAM,
) -> LRESULT {
    let send = |action| {
        let _ = proxy.send_event(AppEvent::Bubble(action));
    };
    let button = |p: POINT| {
        let dpi = GetDpiForWindow(hwnd);
        BUTTON_EDGES.windows(2).position(|edge| {
            (scale(15, dpi)..scale(57, dpi)).contains(&p.y)
                && (scale(edge[0], dpi)..scale(edge[1], dpi)).contains(&p.x)
        })
    };
    match msg {
        WM_PAINT => {
            let mut ps = PAINTSTRUCT::default();
            BeginPaint(hwnd, &mut ps);
            EndPaint(hwnd, &ps);
            let _ = render_bubble(hwnd, bubble, GetDpiForWindow(hwnd), None);
        }
        WM_DISPLAYCHANGE => {
            keep_bubble_visible(hwnd);
            InvalidateRect(hwnd, std::ptr::null(), 0);
        }
        WM_SETTINGCHANGE | WM_THEMECHANGED | WM_SETFOCUS | WM_KILLFOCUS => {
            if msg == WM_SETTINGCHANGE && w == SPI_SETWORKAREA as usize {
                keep_bubble_visible(hwnd);
            }
            InvalidateRect(hwnd, std::ptr::null(), 0);
        }
        WM_LBUTTONDOWN => {
            let index = button(mouse(l));
            let mut cursor = POINT::default();
            let mut frame = RECT::default();
            bubble.drag = matches!(index, Some(0 | 6)).then(|| {
                GetCursorPos(&mut cursor);
                GetWindowRect(hwnd, &mut frame);
                (cursor, frame)
            });
            bubble.dragged = false;
            bubble.pressed = index;
            if let Some(index) = index {
                bubble.focused = index;
            }
            SetCapture(hwnd);
            InvalidateRect(hwnd, std::ptr::null(), 0);
        }
        WM_MOUSEMOVE => {
            if let Some((start, frame)) = bubble.drag {
                let mut now = POINT::default();
                GetCursorPos(&mut now);
                let (dx, dy) = (now.x - start.x, now.y - start.y);
                if bubble.dragged || dx.abs().max(dy.abs()) >= scale(4, GetDpiForWindow(hwnd)) {
                    bubble.dragged = true;
                    SetWindowPos(
                        hwnd,
                        null_mut(),
                        frame.left + dx,
                        frame.top + dy,
                        0,
                        0,
                        SWP_NOSIZE | SWP_NOZORDER | SWP_NOACTIVATE,
                    );
                }
            }
        }
        WM_LBUTTONUP => {
            let pressed = bubble.pressed.take();
            let dragged = std::mem::take(&mut bubble.dragged);
            bubble.drag = None;
            ReleaseCapture();
            if dragged {
                if let Some(position) = keep_bubble_visible(hwnd) {
                    send(Action::Move(position.x, position.y));
                }
            } else if let Some(index) = pressed.filter(|&i| Some(i) == button(mouse(l)))
                && let Some(action) = BUTTON_ACTIONS[index]
            {
                send(action);
            }
            InvalidateRect(hwnd, std::ptr::null(), 0);
        }
        WM_CAPTURECHANGED => {
            bubble.drag = None;
            bubble.pressed = None;
            bubble.dragged = false;
            InvalidateRect(hwnd, std::ptr::null(), 0);
        }
        WM_CONTEXTMENU => send(Action::Menu),
        WM_CLOSE => send(Action::Dismiss),
        WM_KEYDOWN if w == VK_TAB as usize => {
            let offset = if GetKeyState(VK_SHIFT as i32) < 0 {
                6
            } else {
                1
            };
            bubble.focused = (bubble.focused + offset) % BUTTON_ACTIONS.len();
            InvalidateRect(hwnd, std::ptr::null(), 0);
        }
        WM_KEYDOWN if w == VK_RETURN as usize || w == VK_SPACE as usize => {
            if let Some(action) = BUTTON_ACTIONS[bubble.focused] {
                send(action);
            }
        }
        _ => return DefWindowProcW(hwnd, msg, w, l),
    }
    0
}

unsafe fn overlay_message(
    overlay: &mut Overlay,
    proxy: &EventLoopProxy<AppEvent>,
    hwnd: HWND,
    msg: u32,
    w: WPARAM,
    l: LPARAM,
) -> LRESULT {
    let id = overlay.id;
    let send = |bounds| {
        let _ = proxy.send_event(AppEvent::Selection(id, bounds));
    };
    let point = || {
        let mut point = POINT::default();
        GetCursorPos(&mut point);
        ScreenToClient(hwnd, &mut point);
        point
    };
    match msg {
        WM_PAINT => paint_overlay(hwnd, overlay),
        WM_ERASEBKGND => return 1,
        WM_SETCURSOR => {
            SetCursor(LoadCursorW(null_mut(), IDC_CROSS));
            return 1;
        }
        WM_LBUTTONDOWN => {
            overlay.current = point();
            overlay.start = Some(overlay.current);
            overlay.dpi = GetDpiForWindow(hwnd);
            SetCapture(hwnd);
            InvalidateRect(hwnd, std::ptr::null(), 0);
        }
        WM_MOUSEMOVE if overlay.start.is_some() => {
            let now = point();
            if (now.x, now.y) != (overlay.current.x, overlay.current.y) {
                // A coalesced WM_PAINT redraws the union of the old and new outline.
                let a = overlay.start.unwrap();
                let old = drag_rect(a, overlay.current);
                let next = drag_rect(a, now);
                overlay.current = now;
                let dirty = rect(
                    old.left.min(next.left) - 3,
                    old.top.min(next.top) - 3,
                    old.right.max(next.right) + 3,
                    old.bottom.max(next.bottom) + 3,
                );
                InvalidateRect(hwnd, &dirty, 0);
            }
        }
        WM_LBUTTONUP => {
            if let Some(start) = overlay.start.take() {
                let end = point();
                let minimum = scale(8, overlay.dpi);
                ReleaseCapture();
                let r = drag_rect(start, end);
                if r.right - r.left >= minimum && r.bottom - r.top >= minimum {
                    let mut origin = POINT::default();
                    ClientToScreen(hwnd, &mut origin);
                    ShowWindow(hwnd, SW_HIDE);
                    send(Some([
                        origin.x + r.left,
                        origin.y + r.top,
                        r.right - r.left,
                        r.bottom - r.top,
                    ]));
                } else {
                    InvalidateRect(hwnd, std::ptr::null(), 0);
                }
            }
        }
        WM_RBUTTONDOWN | WM_CLOSE => send(None),
        WM_KEYDOWN if w == VK_ESCAPE as usize => send(None),
        WM_CAPTURECHANGED if overlay.start.take().is_some() => send(None),
        WM_ACTIVATE if w as u16 == WA_INACTIVE as u16 => send(None),
        _ => return DefWindowProcW(hwnd, msg, w, l),
    }
    0
}

unsafe fn fill(dc: HDC, r: &RECT, color: COLORREF) {
    let brush = CreateSolidBrush(color);
    FillRect(dc, r, brush);
    DeleteObject(brush);
}

// Match the renderer's theme tokens in Win32 COLORREF byte order.
#[derive(Clone, Copy)]
struct Colors {
    surface: COLORREF,
    control: COLORREF,
    border: COLORREF,
    text: COLORREF,
    muted: COLORREF,
    accent: COLORREF,
    soft: COLORREF,
}

const fn rgb(value: u32) -> COLORREF {
    ((value & 0xff) << 16) | (value & 0xff00) | (value >> 16)
}

impl Colors {
    fn for_theme(theme: &str) -> Self {
        let light = if theme == "system" || theme.is_empty() {
            let mut value = 1u32;
            let mut size = size_of::<u32>() as u32;
            unsafe {
                RegGetValueW(
                    HKEY_CURRENT_USER,
                    windows_sys::w!(
                        "Software\\Microsoft\\Windows\\CurrentVersion\\Themes\\Personalize"
                    ),
                    windows_sys::w!("AppsUseLightTheme"),
                    RRF_RT_REG_DWORD,
                    null_mut(),
                    (&mut value as *mut u32).cast(),
                    &mut size,
                );
            }
            value != 0
        } else {
            theme == "light"
        };
        let [surface, control, border, text, muted, accent, soft] = if light {
            [
                0xf4f3ed, 0xfaf9f4, 0xd8dad1, 0x20242b, 0x66707c, 0x506b92, 0xe6ebf1,
            ]
        } else if theme == "industrial" {
            [
                0x17181a, 0x1f2023, 0x38393b, 0xecece7, 0x9c9d98, 0xffe400, 0x2e2c17,
            ]
        } else {
            [
                0x171a20, 0x1d2128, 0x373b42, 0xe8ebf0, 0x9299a6, 0x8fa6c9, 0x28333f,
            ]
        };
        Self {
            surface: rgb(surface),
            control: rgb(control),
            border: rgb(border),
            text: rgb(text),
            muted: rgb(muted),
            accent: rgb(accent),
            soft: rgb(soft),
        }
    }
}

unsafe fn rounded(dc: HDC, area: RECT, diameter: i32, fill: COLORREF, border: COLORREF) {
    let brush = CreateSolidBrush(fill);
    let pen = CreatePen(PS_SOLID, 1, border);
    let old_brush = SelectObject(dc, brush);
    let old_pen = SelectObject(dc, pen);
    RoundRect(
        dc,
        area.left,
        area.top,
        area.right,
        area.bottom,
        diameter,
        diameter,
    );
    SelectObject(dc, old_pen);
    SelectObject(dc, old_brush);
    DeleteObject(pen);
    DeleteObject(brush);
}

unsafe fn caption(dc: HDC, text: *const u16, mut area: RECT, color: COLORREF) {
    SetTextColor(dc, color);
    DrawTextW(
        dc,
        text,
        -1,
        &mut area,
        DT_SINGLELINE | DT_CENTER | DT_VCENTER | DT_NOPREFIX,
    );
}

unsafe fn font(dpi: u32, pixels: i32, weight: i32) -> HFONT {
    CreateFontW(
        -scale(pixels, dpi),
        0,
        0,
        0,
        weight,
        0,
        0,
        0,
        DEFAULT_CHARSET.into(),
        0,
        0,
        ANTIALIASED_QUALITY.into(),
        0,
        windows_sys::w!("Segoe UI"),
    )
}

unsafe fn paint_overlay(hwnd: HWND, overlay: &Overlay) {
    let mut ps = PAINTSTRUCT::default();
    let dc = BeginPaint(hwnd, &mut ps);
    FillRect(dc, &ps.rcPaint, GetStockObject(BLACK_BRUSH));
    let colors = overlay.colors;
    if let Some(start) = overlay.start {
        let r = drag_rect(start, overlay.current);
        fill(dc, &r, SELECTION_KEY);
        let border = CreateSolidBrush(colors.accent);
        FrameRect(dc, &r, border);
        DeleteObject(border);
    } else {
        let dpi = GetDpiForWindow(hwnd);
        let dip = |v| scale(v, dpi);
        let mut client = RECT::default();
        GetClientRect(hwnd, &mut client);
        let width = dip(if overlay.english { 282 } else { 254 });
        let x = (client.right - width) / 2;
        let right = x + width;
        let y = dip(24);
        let bottom = y + dip(38);
        rounded(
            dc,
            rect(x, y, right, bottom),
            dip(38),
            colors.surface,
            colors.border,
        );

        let mark = rect(x + dip(13), y + dip(11), x + dip(30), y + dip(28));
        rounded(dc, mark, dip(15), colors.surface, colors.accent);
        fill(
            dc,
            &rect(
                mark.left + dip(6),
                mark.top + dip(6),
                mark.left + dip(11),
                mark.top + dip(11),
            ),
            colors.accent,
        );
        SetBkMode(dc, TRANSPARENT as i32);
        let label = font(dpi, 13, 500);
        let old = SelectObject(dc, label);
        let description = if overlay.english {
            windows_sys::w!("Drag to select an area")
        } else {
            windows_sys::w!("拖拽框选要解释的内容")
        };
        caption(
            dc,
            description,
            rect(x + dip(33), y, right - dip(74), bottom),
            colors.text,
        );

        let key = rect(
            right - dip(73),
            y + dip(9),
            right - dip(12),
            bottom - dip(9),
        );
        rounded(dc, key, dip(12), colors.control, colors.border);
        let small = font(dpi, 11, 400);
        SelectObject(dc, small);
        caption(
            dc,
            if overlay.english {
                windows_sys::w!("Esc Cancel")
            } else {
                windows_sys::w!("Esc 取消")
            },
            key,
            colors.muted,
        );
        SelectObject(dc, old);
        DeleteObject(small);
        DeleteObject(label);
    }
    EndPaint(hwnd, &ps);
}

enum BubbleIcon {
    Capture,
    Clipboard,
    History,
}

impl BubbleIcon {
    fn mask(self, size: usize) -> &'static [u8] {
        let masks = match self {
            Self::Capture => include_bytes!(concat!(env!("OUT_DIR"), "/bubble-capture.alpha")),
            Self::Clipboard => include_bytes!(concat!(env!("OUT_DIR"), "/bubble-clipboard.alpha")),
            Self::History => include_bytes!(concat!(env!("OUT_DIR"), "/bubble-history.alpha")),
        };
        let offset = (size - 1) * size * (2 * size - 1) / 6;
        &masks[offset..offset + size * size]
    }
}

unsafe fn paint_icon(dc: HDC, icon: BubbleIcon, center: POINT, size: i32, ink: COLORREF) {
    const MAX_SIZE: i32 = include!(concat!(env!("OUT_DIR"), "/bubble-icon-size.rs"));
    let source = size.clamp(1, MAX_SIZE);
    let bitmap = BITMAPINFO {
        bmiHeader: BITMAPINFOHEADER {
            biSize: size_of::<BITMAPINFOHEADER>() as u32,
            biWidth: source,
            biHeight: -source,
            biPlanes: 1,
            biBitCount: 32,
            biCompression: BI_RGB,
            ..Default::default()
        },
        ..Default::default()
    };
    let mut bits = null_mut();
    let image = CreateDIBSection(dc, &bitmap, DIB_RGB_COLORS, &mut bits, null_mut(), 0);
    if image.is_null() {
        return;
    }
    let mask = icon.mask(source as usize);
    let pixels = std::slice::from_raw_parts_mut(bits.cast::<u32>(), mask.len());
    let [r, g, b, _] = ink.to_le_bytes();
    for (pixel, &alpha) in pixels.iter_mut().zip(mask) {
        let premultiply = |channel| ((u32::from(channel) * u32::from(alpha) + 127) / 255) as u8;
        *pixel = u32::from_le_bytes([premultiply(b), premultiply(g), premultiply(r), alpha]);
    }
    let buffer = CreateCompatibleDC(dc);
    if !buffer.is_null() {
        let old_bitmap = SelectObject(buffer, image);
        GdiAlphaBlend(
            dc,
            center.x - size / 2,
            center.y - size / 2,
            size,
            size,
            buffer,
            0,
            0,
            source,
            source,
            BLENDFUNCTION {
                BlendOp: AC_SRC_OVER as u8,
                BlendFlags: 0,
                SourceConstantAlpha: 255,
                AlphaFormat: AC_SRC_ALPHA as u8,
            },
        );
        SelectObject(buffer, old_bitmap);
        DeleteDC(buffer);
    }
    DeleteObject(image);
}

fn paint_capsule(pixels: &mut [u32], stride: usize, area: RECT, color: COLORREF) {
    let radius = (area.right - area.left).min(area.bottom - area.top) as f32 / 2.0;
    let (left, top) = (area.left as f32 + radius, area.top as f32 + radius);
    let (right, bottom) = (area.right as f32 - radius, area.bottom as f32 - radius);
    let [red, green, blue, _] = color.to_le_bytes();
    let opaque = u32::from_le_bytes([blue, green, red, 255]);
    for y in area.top..area.bottom {
        let py = y as f32 + 0.5;
        let dy = py - py.clamp(top, bottom);
        let row = y as usize * stride;
        for x in area.left..area.right {
            let px = x as f32 + 0.5;
            let dx = px - px.clamp(left, right);
            let distance_sq = dx * dx + dy * dy;
            let full = radius - 0.5;
            let pixel = &mut pixels[row + x as usize];
            if distance_sq <= full * full {
                *pixel = opaque;
            } else if distance_sq < (radius + 0.5) * (radius + 0.5) {
                let amount = ((radius + 0.5 - distance_sq.sqrt()) * 255.0).round() as u32;
                let under = pixel.to_le_bytes();
                let mix = |channel, base| {
                    ((u32::from(channel) * amount + u32::from(base) * (255 - amount) + 127) / 255)
                        as u8
                };
                *pixel = u32::from_le_bytes([
                    mix(blue, under[0]),
                    mix(green, under[1]),
                    mix(red, under[2]),
                    mix(255, under[3]),
                ]);
            }
        }
    }
}

#[cfg(test)]
#[test]
fn capsule_edges_have_partial_alpha() {
    let mut pixels = [0; 24 * 16];
    paint_capsule(&mut pixels, 24, rect(0, 0, 24, 16), rgb(0xabcdef));
    assert_eq!(pixels[0], 0);
    assert_eq!(pixels[8 * 24 + 12], 0xffab_cdef);
    let [blue, green, red, coverage] = pixels
        .iter()
        .find(|&&pixel| (1..255).contains(&(pixel >> 24)))
        .expect("rounded edge needs partially covered pixels")
        .to_le_bytes();
    assert!(blue <= coverage && green <= coverage && red <= coverage);
}

#[cfg(test)]
#[test]
fn bubble_stays_in_work_area_after_drag() {
    let work = rect(-1920, -200, 0, 840);
    let position = clamp_to_work_area(rect(-30, 800, 318, 872), work);
    assert_eq!((position.x, position.y), (-348, 768));
    let position = clamp_to_work_area(rect(-2000, -240, -1652, -168), work);
    assert_eq!((position.x, position.y), (-1920, -200));
    let position = clamp_to_work_area(rect(-700, 100, -352, 172), work);
    assert_eq!((position.x, position.y), (-700, 100));
}

unsafe fn render_bubble(
    hwnd: HWND,
    bubble: &Bubble,
    dpi: u32,
    position: Option<&POINT>,
) -> Result<()> {
    let dip = |v| scale(v, dpi);
    let size = SIZE {
        cx: dip(BUBBLE_WIDTH),
        cy: dip(BUBBLE_HEIGHT),
    };
    let format = BITMAPINFO {
        bmiHeader: BITMAPINFOHEADER {
            biSize: size_of::<BITMAPINFOHEADER>() as u32,
            biWidth: size.cx,
            biHeight: -size.cy,
            biPlanes: 1,
            biBitCount: 32,
            biCompression: BI_RGB,
            ..Default::default()
        },
        ..Default::default()
    };
    let dc = CreateCompatibleDC(null_mut());
    if dc.is_null() {
        return Err(std::io::Error::last_os_error().into());
    }
    let mut bits = null_mut();
    let image = CreateDIBSection(dc, &format, DIB_RGB_COLORS, &mut bits, null_mut(), 0);
    if image.is_null() {
        let error = std::io::Error::last_os_error();
        DeleteDC(dc);
        return Err(error.into());
    }

    let old_image = SelectObject(dc, image);
    let stride = size.cx as usize;
    let pixel_count = stride * size.cy as usize;
    let colors = Colors::for_theme(&bubble.theme);
    let paint_areas: [RECT; 7] = std::array::from_fn(|i| {
        rect(
            dip(BUTTON_EDGES[i]),
            dip(15),
            dip(BUTTON_EDGES[i + 1] - 2),
            dip(57),
        )
    });
    let body = rect(dip(10), dip(10), dip(338), dip(62));
    let inset = |area: RECT| rect(area.left + 1, area.top + 1, area.right - 1, area.bottom - 1);
    let coverage = {
        let pixels = std::slice::from_raw_parts_mut(bits.cast::<u32>(), pixel_count);
        pixels.fill(0);
        paint_capsule(pixels, stride, body, colors.border);
        paint_capsule(pixels, stride, inset(body), colors.surface);
        let focused = (GetFocus() == hwnd).then_some(bubble.focused);
        for (i, &area) in paint_areas.iter().enumerate() {
            let highlighted = bubble.pressed == Some(i) || focused == Some(i);
            if i == 1 {
                paint_capsule(pixels, stride, area, colors.border);
                paint_capsule(
                    pixels,
                    stride,
                    inset(area),
                    if highlighted {
                        colors.soft
                    } else {
                        colors.control
                    },
                );
            } else if i == 0 || highlighted {
                paint_capsule(pixels, stride, area, colors.soft);
            }
        }
        pixels
            .iter()
            .map(|&pixel| (pixel >> 24) as u8)
            .collect::<Vec<_>>()
    };

    SetBkMode(dc, TRANSPARENT as i32);
    let label_font = font(dpi, 14, 550);
    let start_font = SelectObject(dc, label_font);
    for (i, area) in paint_areas.into_iter().enumerate() {
        let center = POINT {
            x: (area.left + area.right) / 2,
            y: (area.top + area.bottom) / 2,
        };
        match i {
            0 => caption(dc, windows_sys::w!("浮"), area, colors.accent),
            1 => {
                let icon_center = POINT {
                    x: area.left + dip(if bubble.english { 16 } else { 22 }),
                    y: center.y,
                };
                paint_icon(dc, BubbleIcon::Capture, icon_center, dip(15), colors.accent);
                let label = if bubble.english {
                    windows_sys::w!("Capture")
                } else {
                    windows_sys::w!("框选")
                };
                caption(
                    dc,
                    label,
                    rect(
                        icon_center.x + dip(8),
                        area.top,
                        area.right - dip(8),
                        area.bottom,
                    ),
                    colors.text,
                );
            }
            2 => caption(dc, windows_sys::w!("＋"), area, colors.muted),
            3 => caption(dc, windows_sys::w!("译"), area, colors.muted),
            4 => paint_icon(dc, BubbleIcon::Clipboard, center, dip(32), colors.muted),
            5 => paint_icon(dc, BubbleIcon::History, center, dip(32), colors.muted),
            _ => caption(dc, windows_sys::w!("⋯"), area, colors.muted),
        }
    }
    SelectObject(dc, start_font);
    DeleteObject(label_font);

    // GDI text writes RGB into the DIB. Reapply the original premultiplied layer's alpha.
    GdiFlush();
    let pixels = std::slice::from_raw_parts_mut(bits.cast::<u32>(), pixel_count);
    for (pixel, alpha) in pixels.iter_mut().zip(coverage) {
        *pixel = (*pixel & 0x00ff_ffff) | (u32::from(alpha) << 24);
    }
    let blend = BLENDFUNCTION {
        BlendOp: AC_SRC_OVER as u8,
        BlendFlags: 0,
        SourceConstantAlpha: 255,
        AlphaFormat: AC_SRC_ALPHA as u8,
    };
    let updated = UpdateLayeredWindow(
        hwnd,
        null_mut(),
        position.map_or(std::ptr::null(), std::ptr::from_ref),
        &size,
        dc,
        &POINT::default(),
        0,
        &blend,
        ULW_ALPHA,
    );
    let error = (updated == 0).then(std::io::Error::last_os_error);
    SelectObject(dc, old_image);
    DeleteObject(image);
    DeleteDC(dc);
    match error {
        Some(error) => Err(error.into()),
        None => Ok(()),
    }
}
