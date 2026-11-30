#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

#[allow(dead_code)]
mod ai;
mod assets;
mod data;
mod desktop;
mod native;
mod ocr;
mod platform;
mod search;
mod sessions;
mod settings;
mod tray;

use anyhow::{Context, Result, bail};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::{
    collections::HashMap,
    path::PathBuf,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    time::{Duration, Instant},
};
use tao::{
    dpi::{LogicalSize, PhysicalPosition, PhysicalSize},
    event::{Event, WindowEvent},
    event_loop::{ControlFlow, EventLoopBuilder, EventLoopProxy, EventLoopWindowTarget},
    platform::windows::{EventLoopBuilderExtWindows, WindowBuilderExtWindows, WindowExtWindows},
    window::{Window, WindowBuilder},
};
use windows_sys::Win32::UI::{Input::KeyboardAndMouse::*, WindowsAndMessaging::*};
use wry::{MemoryUsageLevel, WebView, WebViewBuilder, WebViewBuilderExtWindows, WebViewExtWindows};

const ORIGIN: &str = "https://floatask.local";
#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
enum Page {
    Result,
    Translate,
    Settings,
    History,
    Font,
}
impl Page {
    fn url(self) -> &'static str {
        match self {
            Self::Result => "floatask://local/src/renderer/result.html",
            Self::Translate => "floatask://local/src/renderer/translate.html",
            Self::Settings => "floatask://local/src/renderer/settings.html",
            Self::History => "floatask://local/src/renderer/history.html",
            Self::Font => "floatask://local/src/renderer/font.html",
        }
    }
}
#[derive(Clone, Copy, PartialEq)]
enum Mode {
    Explain,
    Append,
    Translate,
}
#[derive(Deserialize)]
struct Call {
    channel: String,
    #[serde(default)]
    arg: Value,
    id: Option<u64>,
}
#[derive(Serialize)]
struct Reply<'a> {
    id: u64,
    value: &'a Value,
}
enum AppEvent {
    Ipc(Page, u64, Call),
    Hotkey(usize),
    Tray(tray::Event),
    Meta(Value),
    Bubble(native::Action),
    Selection(u64, Option<[i32; 4]>),
    CapturedPixels(u64),
    Capture(u64, Result<sessions::Shot>),
    Job(u64, Page, sessions::Progress),
    Reply(Page, u64, u64, Value),
    #[cfg(feature = "ui-smoke")]
    ProbeBorder,
}
struct View {
    web: WebView,
    window: Window,
    token: u64,
    ready: bool,
    pending: Vec<String>,
}
impl View {
    fn set_visible(&self, visible: bool) {
        let level = if visible {
            MemoryUsageLevel::Normal
        } else {
            MemoryUsageLevel::Low
        };
        let _ = self.web.set_memory_usage_level(level);
        self.window.set_visible(visible);
    }
    fn send(&mut self, value: &impl Serialize) {
        // Bridge messages consist of JSON values and envelopes with string keys.
        let message = serde_json::to_string(value).unwrap();
        if !self.ready {
            self.pending.push(message);
            return;
        }
        self.post(&message);
    }
    fn post(&self, message: &str) {
        let message = windows::core::HSTRING::from(message);
        let _ = unsafe { self.web.webview().PostWebMessageAsJson(&message) };
    }
}
struct Selection {
    mode: Mode,
    hidden: Vec<Page>,
    bubble_visible: bool,
    context: String,
}
struct App {
    dir: PathBuf,
    config: data::Config,
    meta: Value,
    waiting_settings: Vec<(Page, u64, u64)>,
    loading_settings: bool,
    delta_deadline: Option<Instant>,
    #[cfg(feature = "ui-smoke")]
    smoke_endpoint: Option<String>,
    #[cfg(feature = "ui-smoke")]
    smoke_rendered: bool,
    proxy: EventLoopProxy<AppEvent>,
    views: HashMap<Page, View>,
    serial: u64,
    hotkey: bool,
    recording: bool,
    active_key: String,
    selection: Option<Selection>,
    guard: Option<Mode>,
    capture_id: u64,
    preparing_page: Option<Page>,
    session: Option<sessions::Session>,
    translate: Option<sessions::Session>,
    job_id: u64,
    pinned: bool,
    expanded: bool,
    collapsed: HashMap<Page, PhysicalSize<u32>>,
    bubble: Option<native::Surface>,
    overlay: Option<native::Surface>,
    update: Option<Value>,
    quit: bool,
    tray: Option<tray::Tray>,
    #[cfg(feature = "ui-smoke")]
    smoke_backdrop: Option<Window>,
    web_context: Option<wry::WebContext>,
}

impl App {
    fn new(dir: PathBuf, proxy: EventLoopProxy<AppEvent>) -> Result<Self> {
        Ok(Self {
            config: settings::read(&dir)?,
            dir,
            proxy,
            meta: json!({}),
            waiting_settings: Vec::new(),
            loading_settings: false,
            delta_deadline: None,
            #[cfg(feature = "ui-smoke")]
            smoke_endpoint: None,
            #[cfg(feature = "ui-smoke")]
            smoke_rendered: false,
            views: HashMap::new(),
            serial: 0,
            hotkey: false,
            recording: false,
            active_key: String::new(),
            selection: None,
            guard: None,
            capture_id: 0,
            preparing_page: None,
            session: None,
            translate: None,
            job_id: 0,
            pinned: true,
            expanded: false,
            collapsed: HashMap::new(),
            bubble: None,
            overlay: None,
            update: None,
            quit: false,
            tray: None,
            #[cfg(feature = "ui-smoke")]
            smoke_backdrop: None,
            web_context: None,
        })
    }
    fn open(&mut self, target: &EventLoopWindowTarget<AppEvent>, page: Page) -> Result<()> {
        if let Some(view) = self.views.get(&page) {
            if view.ready {
                view.set_visible(true);
                view.window.set_focus();
            }
            return Ok(());
        }
        self.create_view(target, page)?;
        if page == Page::Settings {
            // Let WebView2 start its processes before enumerating OCR and plugins.
            self.load_settings_metadata();
        }
        Ok(())
    }

    fn create_view(&mut self, target: &EventLoopWindowTarget<AppEvent>, page: Page) -> Result<()> {
        self.serial += 1;
        let token = self.serial;
        let (w, h) = match page {
            Page::Result => (800, 760),
            Page::Translate => (880, 620),
            Page::Settings => (780, 760),
            Page::History => (850, 680),
            Page::Font => (650, 620),
        };
        let window = WindowBuilder::new()
            .with_title(match (page, self.config.language.as_str()) {
                (Page::Settings, "en") => "FloatAsk Settings",
                (Page::Settings, _) => "浮问设置",
                (_, "en") => "FloatAsk",
                _ => "浮问",
            })
            .with_decorations(false)
            .with_undecorated_shadow(false)
            .with_transparent(true)
            // Use the WebView compositor directly so the page's transparent
            // gutter does not expose an opaque Win32 redirection surface.
            .with_no_redirection_bitmap(true)
            .with_visible(false)
            .with_always_on_top(page == Page::Translate || (page == Page::Result && self.pinned))
            .with_resizable(matches!(
                page,
                Page::Result | Page::Translate | Page::Settings | Page::History | Page::Font
            ))
            .with_skip_taskbar(matches!(page, Page::Result | Page::Translate))
            .with_inner_size(LogicalSize::new(w, h))
            .with_min_inner_size(LogicalSize::new(520, 360))
            .build(target)?;
        platform::set_window_icon(window.hwnd());
        platform::suppress_window_outline(window.hwnd());
        if let Some(monitor) = window.current_monitor() {
            let m = monitor.size();
            let p = monitor.position();
            let scale = window.scale_factor();
            let size = PhysicalSize::new(
                ((w as f64 * scale) as u32).min(m.width.saturating_sub(24)),
                ((h as f64 * scale) as u32).min(m.height.saturating_sub(48)),
            );
            if size != window.inner_size() {
                window.set_inner_size(size);
            }
            window.set_outer_position(PhysicalPosition::new(
                p.x + (m.width - size.width) as i32 / 2,
                p.y + (m.height - size.height) as i32 / 2,
            ));
        }
        let dir = self.dir.clone();
        let proxy = self.proxy.clone();
        let url = page.url();
        let path = url.strip_prefix("floatask://local").unwrap();
        let bootstrap = json!({"language": self.config.language, "theme": self.config.theme});
        let bridge = format!(
            "Object.defineProperty(window,'__floataskBootstrap',{{value:{bootstrap}}});\n{}",
            include_str!("compat.js"),
        );
        let context = self
            .web_context
            .get_or_insert_with(|| wry::WebContext::new(Some(self.dir.join("webview"))));
        let mut builder = WebViewBuilder::new_with_web_context(context)
            // Keep hardware composition for transparent windows and rasterize UI tiles on the CPU.
            .with_additional_browser_args(
                "--disable-software-rasterizer --disable-gpu-rasterization",
            )
            .with_transparent(true)
            .with_browser_accelerator_keys(false)
            .with_default_context_menus(false)
            .with_custom_protocol("floatask".into(), move |_, req| assets::resource(req, &dir))
            .with_https_scheme(true)
            .with_navigation_handler(move |url| url.strip_prefix(ORIGIN) == Some(path))
            .with_new_window_req_handler(|_, _| wry::NewWindowResponse::Deny)
            .with_initialization_script(bridge)
            .with_ipc_handler(move |req| {
                if req.body().len() <= 128 * 1024
                    && req.uri().scheme_str() == Some("https")
                    && req.uri().host() == Some("floatask.local")
                    && let Ok(call) = serde_json::from_str(req.body())
                {
                    let _ = proxy.send_event(AppEvent::Ipc(page, token, call));
                }
            });
        if let Some(existing) = self.views.values().next() {
            builder = builder.with_environment(existing.web.environment());
        }
        let web = builder.with_url(url).build(&window)?;
        self.views.insert(
            page,
            View {
                web,
                window,
                token,
                ready: false,
                pending: Vec::new(),
            },
        );
        Ok(())
    }
    fn event(&mut self, page: Page, channel: &str, value: Value) {
        if let Some(view) = self.views.get_mut(&page) {
            view.send(&json!({"channel":channel,"value":value}));
        }
    }
    fn reply(&mut self, page: Page, token: u64, id: Option<u64>, value: &Value) {
        if let Some(id) = id
            && let Some(view) = self.views.get_mut(&page).filter(|v| v.token == token)
        {
            view.send(&Reply { id, value });
        }
    }
    fn broadcast(&mut self, channel: &str, value: Value) {
        if self.views.is_empty() {
            return;
        }
        let event = json!({"channel":channel,"value":value});
        for view in self.views.values_mut() {
            view.send(&event);
        }
    }
    fn ready(&mut self, page: Page) {
        if let Some(view) = self.views.get_mut(&page) {
            let already_ready = std::mem::replace(&mut view.ready, true);
            let preparing = self.preparing_page == Some(page);
            if !preparing {
                if already_ready {
                    view.set_visible(true);
                } else {
                    view.window.set_visible(true);
                }
                view.window.set_focus();
                let _ = view.web.focus();
            }
            for msg in std::mem::take(&mut view.pending) {
                view.post(&msg);
            }
        }
        #[cfg(feature = "ui-smoke")]
        match page {
            Page::Result => {
                if self.smoke_endpoint.is_some() {
                    if let Some(view) = self.views.get(&page) {
                        let _ = view.web.evaluate_script(
                            "const checkSmokeResult = () => {
                                if (Array.from(document.querySelectorAll('.md-body')).some(
                                    node => node.textContent.includes('Screenshot stream OK'))) {
                                    observeSmokeResult.disconnect();
                                    window.ipc.postMessage(JSON.stringify({channel:'host:smoke-rendered'}));
                                }
                            };
                            const observeSmokeResult = new MutationObserver(checkSmokeResult);
                            observeSmokeResult.observe(document.body, {subtree:true, childList:true, characterData:true});
                            checkSmokeResult();",
                        );
                    }
                    let proxy = self.proxy.clone();
                    std::thread::spawn(move || {
                        std::thread::sleep(Duration::from_secs(2));
                        let _ = proxy.send_event(AppEvent::ProbeBorder);
                    });
                }
            }
            Page::Settings => {
                if let Some(endpoint) = &self.smoke_endpoint
                    && let Some(view) = self.views.get(&page)
                {
                    let endpoint = json!(endpoint);
                    view.web
                        .evaluate_script(&format!(
                            "window.__smokeEndpoint = async () => {endpoint};"
                        ))
                        .ok();
                    view.web.evaluate_script(include_str!("smoke.js")).ok();
                }
            }
            _ => {}
        }
    }
    fn sync_bubble(&mut self) -> Result<()> {
        if !self.config.show_bubble {
            self.bubble = None;
        } else if let Some(bubble) = self.bubble.as_mut() {
            bubble.update(self.config.language == "en", &self.config.theme);
        } else if self.selection.is_none() {
            self.bubble = Some(native::Surface::bubble(
                self.proxy.clone(),
                self.config.language == "en",
                self.config.theme.clone(),
                self.config.bubble_position(),
            )?);
        }
        Ok(())
    }

    fn bubble_action(
        &mut self,
        target: &EventLoopWindowTarget<AppEvent>,
        action: native::Action,
    ) -> Result<()> {
        use native::Action;
        match action {
            Action::Capture(mode) => self.begin(target, mode),
            Action::Clipboard => self.clipboard(target),
            Action::History => self.open(target, Page::History),
            Action::Settings => self.open(target, Page::Settings),
            Action::Menu => self.tray_action(target, tray::Event::Menu(false)),
            Action::Dismiss => self.set_bubble_visible(false),
            Action::Move(x, y) => {
                let config = settings::patch(
                    &self.config,
                    &json!({"bubblePosition":{"x":x,"y":y}}),
                    false,
                )?;
                self.store(config)
            }
        }
    }
    fn set_bubble_visible(&mut self, visible: bool) -> Result<()> {
        let config = settings::patch(&self.config, &json!({"showBubble":visible}), false)?;
        self.store(config)
    }

    fn preview_theme(&mut self, theme: &str) {
        self.broadcast("theme:update", json!({"preference":theme}));
        if let Some(bubble) = self.bubble.as_mut() {
            bubble.update(self.config.language == "en", theme);
        }
    }

    fn settings_payload(&self) -> Value {
        let mut payload = settings::public(&self.config, &self.meta, self.hotkey, &self.active_key);
        payload["updateState"] = self.update.clone().unwrap_or_else(|| update_state("idle"));
        payload
    }
    fn load_settings_metadata(&mut self) {
        if self.loading_settings {
            return;
        }
        self.loading_settings = true;
        let dir = self.dir.join("search-plugins");
        let proxy = self.proxy.clone();
        std::thread::spawn(move || {
            let (languages, ocr_error) = match ocr::languages() {
                Ok(languages) => (languages, None),
                Err(error) => (Vec::new(), Some(error.to_string())),
            };
            let (plugins, errors) = search::discover(&dir)
                .unwrap_or_else(|error| (Vec::new(), vec![error.to_string()]));
            let plugins: Vec<_> = plugins
                .into_iter()
                .map(|p| json!({"id":p.id,"name":p.name}))
                .collect();
            let _ = proxy.send_event(AppEvent::Meta(json!({
                "ocrLanguages":languages,"ocrLanguageError":ocr_error,
                "searchPlugins":plugins,"searchPluginErrors":errors
            })));
        });
    }
    fn register(&mut self, key: Option<&str>) -> bool {
        unsafe {
            for id in 1..=3 {
                UnregisterHotKey(std::ptr::null_mut(), id);
            }
            if self.recording {
                return true;
            }
        }
        self.install_hotkeys(key)
    }
    fn install_hotkeys(&mut self, key: Option<&str>) -> bool {
        let key = key.unwrap_or(&self.config.hotkey);
        unsafe {
            RegisterHotKey(
                std::ptr::null_mut(),
                2,
                MOD_ALT | MOD_SHIFT | MOD_NOREPEAT,
                u32::from(b'Q'),
            );
            RegisterHotKey(
                std::ptr::null_mut(),
                3,
                MOD_ALT | MOD_NOREPEAT,
                u32::from(b'T'),
            );
            for candidate in [key, "Alt+Q", "Ctrl+Alt+Q", "Ctrl+Shift+Space"] {
                if let Some((mods, code)) = platform::parse_hotkey(candidate)
                    && RegisterHotKey(std::ptr::null_mut(), 1, mods, code) != 0
                {
                    self.active_key = candidate.into();
                    return candidate == key;
                }
            }
        }
        self.active_key.clear();
        false
    }
    fn store(&mut self, config: data::Config) -> Result<()> {
        let key_changed = config.hotkey != self.config.hotkey;
        if key_changed {
            self.recording = false;
            if !self.register(Some(&config.hotkey)) {
                self.hotkey = self.register(None);
                bail!("快捷键已被占用");
            }
        }
        let auto_launch_changed = config.auto_launch != self.config.auto_launch;
        if auto_launch_changed
            && let Err(err) = platform::auto_launch(config.auto_launch, &self.dir)
        {
            if key_changed {
                self.hotkey = self.register(None);
            }
            return Err(err);
        }
        if let Err(err) = data::save(&self.dir.join("config.json"), &config) {
            if key_changed {
                self.hotkey = self.register(None);
            }
            if auto_launch_changed {
                let _ = platform::auto_launch(self.config.auto_launch, &self.dir);
            }
            return Err(err);
        }
        if key_changed {
            self.hotkey = true;
        }
        let old_language = self.config.language.clone();
        self.config = config;
        if let Some(tray) = &self.tray {
            tray.refresh(self.config.language == "en", &self.active_key);
        }
        let theme = self.config.theme.clone();
        self.preview_theme(&theme);
        if old_language != self.config.language {
            self.broadcast("language:update", json!({"language":self.config.language}));
        }
        self.broadcast("font:update", settings::font(&self.config, &self.dir));
        self.sync_bubble()
    }
    fn close(&mut self, page: Page) {
        if self.preparing_page == Some(page) {
            self.cancel_selection();
        }
        if page == Page::Result {
            self.guard = None;
            sessions::abort(&mut self.session);
        }
        if page == Page::Translate {
            sessions::abort(&mut self.translate);
        }
        if page == Page::Settings && self.recording {
            self.recording = false;
            self.hotkey = self.register(None);
        }
        self.views.remove(&page);
        self.waiting_settings
            .retain(|(waiting, _, _)| *waiting != page);
        if page == Page::Settings {
            self.meta = json!({});
            self.preview_theme(&self.config.theme.clone());
        }
        self.collapsed.remove(&page);
    }
    fn collapse(&mut self, page: Page, value: bool) {
        if let Some(v) = self.views.get(&page) {
            if value && !self.collapsed.contains_key(&page) {
                self.collapsed.insert(page, v.window.inner_size());
                v.window.set_min_inner_size(Some(LogicalSize::new(180, 55)));
                v.window.set_inner_size(LogicalSize::new(360, 72));
            }
            if !value && let Some(size) = self.collapsed.remove(&page) {
                v.window
                    .set_min_inner_size(Some(LogicalSize::new(520, 360)));
                v.window.set_inner_size(size);
            }
        }
        self.event(
            page,
            if page == Page::Result {
                "result:collapsed"
            } else {
                "translate:collapsed"
            },
            json!(value),
        );
    }
}
fn val(a: &Value) -> &str {
    a.as_str().unwrap_or("")
}
fn update_state(phase: &str) -> Value {
    json!({"phase":phase,"currentVersion":env!("CARGO_PKG_VERSION"),"canInstall":false,"available":null,"progress":0,"error":""})
}
fn update_check() -> Value {
    let result = (|| -> Result<Value> {
        let release: Value = search::client()?
            .get("https://api.github.com/repos/BingKuai332/floatask/releases/latest")
            .send()?
            .error_for_status()?
            .json()?;
        fn version(s: &str) -> Option<(u32, u32, u32)> {
            let mut parts = s.trim_start_matches('v').split('.');
            let v = (
                parts.next()?.parse().ok()?,
                parts.next()?.parse().ok()?,
                parts.next()?.parse().ok()?,
            );
            parts.next().is_none().then_some(v)
        }
        let mut state = update_state("current");
        let tag = val(&release["tag_name"]);
        if let (Some(remote), Some(current)) = (version(tag), version(env!("CARGO_PKG_VERSION")))
            && remote > current
            && release["prerelease"] != true
        {
            state["phase"] = json!("available");
            state["available"] = json!({"version":tag.trim_start_matches('v'),"releaseUrl":format!("https://github.com/BingKuai332/floatask/releases/tag/{tag}")});
        }
        Ok(state)
    })();
    result.unwrap_or_else(|_| {
        let mut v = update_state("error");
        v["error"] = json!("update.network");
        v
    })
}

impl App {
    fn dispatch(
        &mut self,
        target: &EventLoopWindowTarget<AppEvent>,
        page: Page,
        token: u64,
        call: Call,
    ) -> Result<Value> {
        let a = &call.arg;
        match call.channel.as_str() {
            "host:ready" => {
                self.ready(page);
            }
            #[cfg(feature = "ui-smoke")]
            "host:smoke-rendered" if page == Page::Result && self.smoke_endpoint.is_some() => {
                self.smoke_rendered = true;
            }
            #[cfg(feature = "ui-smoke")]
            "host:smoke-result" if page == Page::Settings && self.smoke_endpoint.is_some() => {
                if a["ok"] == true {
                    self.views.remove(&Page::Settings);
                    let backdrop = WindowBuilder::new()
                        .with_title("FloatAsk test backdrop")
                        .with_decorations(false)
                        .with_always_on_top(true)
                        .with_background_color((47, 103, 151, 255))
                        .with_visible(false)
                        .build(target)?;
                    let [x, y, w, h] = desktop::virtual_bounds();
                    backdrop.set_outer_position(PhysicalPosition::new(x, y));
                    backdrop.set_inner_size(PhysicalSize::new(w as u32, h as u32));
                    backdrop.set_visible(true);
                    backdrop.set_focus();
                    if let Some(bubble) = &self.bubble {
                        unsafe {
                            SetWindowPos(
                                bubble.hwnd(),
                                HWND_TOPMOST,
                                x + 60,
                                y + 100,
                                0,
                                0,
                                SWP_NOSIZE | SWP_NOACTIVATE,
                            );
                        }
                    }
                    self.smoke_backdrop = Some(backdrop);
                    self.config.model.vision = true;
                    self.config.web_enabled = false;
                    self.begin(target, Mode::Explain)?;
                    let overlay = self
                        .overlay
                        .as_ref()
                        .context("selection did not open")?
                        .hwnd();
                    unsafe {
                        let mut original = windows_sys::Win32::Foundation::POINT::default();
                        GetCursorPos(&mut original);
                        SetCursorPos(x + 250, y + 250);
                        SendMessageW(overlay, WM_LBUTTONDOWN, 0, 0);
                        SetCursorPos(x + 650, y + 450);
                        SendMessageW(overlay, WM_MOUSEMOVE, 0, 0);
                        SendMessageW(overlay, WM_LBUTTONUP, 0, 0);
                        SetCursorPos(original.x, original.y);
                    }
                    return Ok(Value::Null);
                }
                std::fs::write(self.dir.join("smoke-result.json"), serde_json::to_vec(a)?)?;
                self.quit = true;
            }
            "host:drag" => {
                if let Some(view) = self.views.get(&page) {
                    let _ = view.window.drag_window();
                }
            }
            "app:quit" => self.quit = true,
            "app:info" => {
                return Ok(
                    json!({"version":env!("CARGO_PKG_VERSION"),"hotkey":self.active_key,"hotkeyOk":self.hotkey,"platform":"win32"}),
                );
            }
            "app:diagnostics" => {
                return Ok(
                    json!({"version":env!("CARGO_PKG_VERSION"),"platform":"Windows","engine":"Rust / WebView2"}),
                );
            }
            "app:language" => return Ok(json!(self.config.language)),
            "app:set-language" => {
                let config = settings::patch(&self.config, &json!({"language":a}), false)?;
                self.store(config)?;
            }
            "app:open-external" => platform::open_external(val(a))?,
            "app:copy" => arboard::Clipboard::new()?.set_text(val(a))?,
            "app:read-clipboard" => {
                return Ok(json!(
                    arboard::Clipboard::new()?.get_text().unwrap_or_default()
                ));
            }
            "app:start-selection" => self.begin(target, Mode::Explain)?,
            "app:start-multi-selection" | "session:add-shot" => self.begin(target, Mode::Append)?,
            "app:start-translation" => self.begin(target, Mode::Translate)?,
            "app:clipboard-explain" => self.clipboard(target)?,
            "app:settings" => self.open(target, Page::Settings)?,
            "result:ocr-guard-response" if page == Page::Result => {
                if let Some(mode) = self.guard.take()
                    && a == true
                {
                    self.begin_unchecked(target, mode)?;
                }
            }
            "session:state" => {
                return Ok(self.session.as_ref().map_or_else(
                    || json!({}),
                    |s| {
                        json!({"historyId":s.record.id,"ocrRaw":s.raw,
                    "ocrCorrected":s.corrected.then_some(&s.record.selection_text)})
                    },
                ));
            }
            "session:ask" => self.ask(
                Page::Result,
                a.as_str()
                    .or_else(|| a["question"].as_str())
                    .unwrap_or("")
                    .to_owned(),
                a["searchOnly"] == true,
            )?,
            "session:stop" => self.stop(Page::Result),
            "session:retry" | "session:regenerate" => self.retry_result()?,
            "session:web" => {
                if let Some(s) = self.session.as_mut() {
                    s.web = a.as_bool().unwrap_or(false);
                }
            }
            "session:manual" => {
                let text = val(a).chars().take(24000).collect::<String>();
                sessions::abort(&mut self.session);
                self.session = Some(sessions::Session::new(
                    text,
                    "".into(),
                    "manual",
                    self.config.web_enabled,
                ));
                self.send_init(Page::Result);
                self.ask(Page::Result, String::new(), false)?;
            }
            "session:correct-ocr" => {
                if let Some(s) = self.session.as_mut() {
                    let text = if val(a).trim().is_empty() {
                        s.raw.clone()
                    } else {
                        val(a).chars().take(24000).collect()
                    };
                    s.corrected = text != s.raw;
                    s.record.selection_text = text.clone();
                    let payload = json!({"type":"ocr-corrected","raw":s.raw,"corrected":s.corrected.then_some(text)});
                    self.event(Page::Result, "result:event", payload);
                }
            }
            "result:pin" => {
                self.pinned = a.as_bool().unwrap_or(true);
                if let Some(v) = self.views.get(&Page::Result) {
                    v.window.set_always_on_top(self.pinned);
                }
            }
            "result:collapse" => self.collapse(Page::Result, a == true),
            "result:toggle-expand" => {
                self.expanded = !self.expanded;
                if let Some(v) = self.views.get(&Page::Result) {
                    v.window.set_inner_size(LogicalSize::new(
                        if self.expanded { 960 } else { 800 },
                        760,
                    ));
                }
                self.event(
                    Page::Result,
                    "result:mode",
                    json!({"expanded":self.expanded}),
                );
            }
            "result:close" => self.close(Page::Result),
            "translate:close" => self.close(Page::Translate),
            "translate:collapse" => self.collapse(Page::Translate, a == true),
            "translate:retry" => {
                let t = if a == "en" { "en" } else { "zh" };
                if let Some(s) = self.translate.as_mut() {
                    s.target = t.into();
                }
                self.event(
                    Page::Translate,
                    "translate:event",
                    json!({"type":"target","target":t}),
                );
                self.ask(Page::Translate, String::new(), false)?;
            }
            "translate:search" => self.ask(Page::Translate, val(a).into(), true)?,
            "settings:get" => {
                if page == Page::Settings
                    && self.meta.get("ocrLanguages").is_none()
                    && let Some(id) = call.id
                {
                    self.waiting_settings.push((page, token, id));
                    self.load_settings_metadata();
                    return Ok(Value::Null);
                }
                return Ok(self.settings_payload());
            }
            "settings:preview-theme" => {
                self.preview_theme(val(a));
            }
            "settings:close" => self.close(Page::Settings),
            "settings:save" => {
                let config = settings::patch(&self.config, a, true)?;
                self.store(config)?;
                return Ok(json!({"ok":true,"settings":self.settings_payload()}));
            }
            "settings:test" | "settings:test-profile" => {
                let profile = call.channel == "settings:test-profile";
                let draft = if profile { &a["patch"] } else { a };
                let config = settings::patch(&self.config, draft, false)?;
                let model = if profile {
                    config.model_for_profile_test(
                        a["task"].as_str().context("missing profile task")?,
                    )?
                } else {
                    config.model
                };
                if !sessions::model_ready(&model) {
                    bail!("请填写有效的 API 端点和模型，远程服务需要 API Key");
                }
                let id = call.id.context("missing request id")?;
                let proxy = self.proxy.clone();
                std::thread::spawn(move || {
                    let value = ai::test_connection(&model)
                        .unwrap_or_else(|e| json!({"ok":false,"message":format!("{e:#}")}));
                    let _ = proxy.send_event(AppEvent::Reply(page, token, id, value));
                });
                return Ok(Value::Null);
            }
            "hotkey:recording" => {
                self.recording = a == true;
                self.hotkey = self.register(None);
            }
            "history:open" => self.open(target, Page::History)?,
            "history:close" => self.close(Page::History),
            "history:list" => {
                let mut history = settings::records(&self.dir)?;
                history.maintain(self.config.history_retention_days);
                let query = val(&a["query"]).trim().to_lowercase();
                let records: Vec<_> = history
                    .records
                    .iter()
                    .filter(|r| {
                        (a["favorites"] != true || r.favorite)
                            && (query.is_empty()
                                || [&r.title, &r.selection_text, &r.window_title]
                                    .into_iter()
                                    .chain(r.messages.iter().map(|m| &m.content))
                                    .any(|s| s.to_lowercase().contains(&query)))
                    })
                    .map(settings::record_summary)
                    .collect();
                return Ok(json!({"ok":true,"records":records}));
            }
            "history:get" => {
                let history = settings::records(&self.dir)?;
                return Ok(
                    json!({"ok":true,"record":history.records.iter().find(|r|r.id==val(a))}),
                );
            }
            "history:favorite" | "history:delete" | "history:clear" => {
                let mut history = settings::records(&self.dir)?;
                let prior = history.records.len();
                let mut ok = true;
                match call.channel.as_str() {
                    "history:favorite" => {
                        if let Some(record) =
                            history.records.iter_mut().find(|r| r.id == val(&a["id"]))
                        {
                            record.favorite = a["favorite"] == true;
                        } else {
                            ok = false;
                        }
                    }
                    "history:delete" => history.records.retain(|r| r.id != val(a)),
                    _ => history.records.retain(|r| a != false && r.favorite),
                }
                data::save(&self.dir.join("history.json"), &history)?;
                if let Some(s) = self.session.as_mut() {
                    s.delete |= match call.channel.as_str() {
                        "history:delete" => s.record.id == val(a),
                        "history:clear" => !history.records.iter().any(|r| r.id == s.record.id),
                        _ => false,
                    };
                }
                self.event(Page::History, "history:update", Value::Null);
                return Ok(json!({"ok":ok,"removed":prior-history.records.len()}));
            }
            "history:resume" => {
                let mut history = settings::records(&self.dir)?;
                let index = history
                    .records
                    .iter()
                    .position(|r| r.id == val(a))
                    .context("找不到历史会话")?;
                let record = history.records.swap_remove(index);
                let mut session = sessions::Session::new(
                    record.selection_text.clone(),
                    record.window_title.clone(),
                    "selection",
                    self.config.web_enabled,
                );
                session.record = record;
                sessions::abort(&mut self.session);
                self.session = Some(session);
                self.open(target, Page::Result)?;
                self.send_init(Page::Result);
            }
            "font:open" => self.open(target, Page::Font)?,
            "font:close" => self.close(Page::Font),
            "font:get" => return Ok(settings::font(&self.config, &self.dir)),
            "fonts:list" => {
                return Ok(
                    json!({"ok":true,"fonts":platform::fonts(),"current":settings::font(&self.config,&self.dir)}),
                );
            }
            "font:import" => {
                let Some(imported) = settings::import_font(&self.dir)? else {
                    return Ok(json!({"ok":false,"canceled":true}));
                };
                let config = settings::with_font(&self.config, &Value::Null, Some(imported))?;
                self.store(config)?;
                return Ok(json!({"ok":true,"font":settings::font(&self.config,&self.dir)}));
            }
            "font:apply" => {
                let config = settings::with_font(&self.config, a, None)?;
                self.store(config)?;
                return Ok(json!({"ok":true,"font":settings::font(&self.config,&self.dir)}));
            }
            "updates:state" => {
                return Ok(self
                    .update
                    .get_or_insert_with(|| update_state("idle"))
                    .clone());
            }
            "updates:check" => {
                let id = call.id.context("missing request id")?;
                let proxy = self.proxy.clone();
                let state = update_state("checking");
                self.event(Page::Settings, "updates:state", state.clone());
                self.update = Some(state);
                std::thread::spawn(move || {
                    let _ = proxy.send_event(AppEvent::Reply(page, token, id, update_check()));
                });
                return Ok(Value::Null);
            }
            "updates:download" | "updates:install" => {
                bail!("当前版本请从 GitHub Releases 下载新版")
            }
            _ => bail!("Unsupported event: {}", call.channel),
        }
        Ok(json!({"ok":true}))
    }
    fn tray_action(
        &mut self,
        target: &EventLoopWindowTarget<AppEvent>,
        event: tray::Event,
    ) -> Result<()> {
        use tray::{Command, Event};
        let choice = match event {
            Event::Menu(from_tray) => self.tray.as_ref().and_then(|tray| {
                tray.menu(
                    self.config.language == "en",
                    self.config.show_bubble,
                    &self.active_key,
                    from_tray,
                )
            }),
            Event::Settings => Some(Command::Settings),
            Event::Capture => Some(Command::Capture),
        };
        let Some(choice) = choice else { return Ok(()) };
        match choice {
            Command::Capture => self.begin(target, Mode::Explain),
            Command::Append => self.begin(target, Mode::Append),
            Command::Translate => self.begin(target, Mode::Translate),
            Command::Clipboard => self.clipboard(target),
            Command::History => self.open(target, Page::History),
            Command::ToggleBubble => self.set_bubble_visible(!self.config.show_bubble),
            Command::Settings => self.open(target, Page::Settings),
            Command::Quit => {
                self.quit = true;
                Ok(())
            }
        }
    }
}
fn run() -> Result<()> {
    let dir = settings::dir();
    use std::os::windows::fs::OpenOptionsExt;
    let lock_path = dir.join("webview-host.lock");
    let open_lock = || {
        std::fs::OpenOptions::new()
            .create(true)
            .truncate(false)
            .write(true)
            .share_mode(0)
            .open(&lock_path)
    };
    let lock = match open_lock() {
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            std::fs::create_dir_all(&dir)?;
            open_lock()
        }
        lock => lock,
    };
    let _lock = match lock {
        Ok(lock) => lock,
        Err(err) if err.raw_os_error() == Some(32) => return Ok(()),
        Err(err) => return Err(err.into()),
    };
    let mut builder = EventLoopBuilder::<AppEvent>::with_user_event();
    let proxy_holder = std::rc::Rc::new(std::cell::RefCell::new(None::<EventLoopProxy<AppEvent>>));
    let hook = proxy_holder.clone();
    builder.with_msg_hook(move |msg| {
        let msg = unsafe { &*msg.cast::<MSG>() };
        if msg.message == WM_HOTKEY
            && let Some(proxy) = hook.borrow().as_ref()
        {
            let _ = proxy.send_event(AppEvent::Hotkey(msg.wParam));
            return true;
        }
        false
    });
    let event_loop = builder.build();
    let proxy = event_loop.create_proxy();
    *proxy_holder.borrow_mut() = Some(proxy.clone());
    let mut app = App::new(dir, proxy.clone())?;
    let mut repair_auto_launch = app.config.auto_launch;
    app.sync_bubble()?;
    #[cfg(feature = "ui-smoke")]
    {
        app.smoke_endpoint = std::env::args()
            .find_map(|arg| arg.strip_prefix("--test-endpoint=").map(str::to_owned))
            .filter(|url| {
                search::web_url(url)
                    .is_ok_and(|url| url.host_str() == Some("127.0.0.1") && url.scheme() == "http")
            });
    }
    app.hotkey = app.install_hotkeys(None);
    match tray::Tray::new(proxy, app.config.language == "en", &app.active_key) {
        Ok(tray) => app.tray = Some(tray),
        Err(error) => eprintln!("{error:#}"),
    }
    let show_settings = !app.config.onboarded()
        || std::env::args().any(|s| s == "--settings")
        || (!app.config.show_bubble && !app.tray.as_ref().is_some_and(tray::Tray::registered));
    #[cfg(feature = "ui-smoke")]
    let show_settings = if app.smoke_endpoint.is_some() {
        app.tray
            .as_ref()
            .context("missing tray")?
            .smoke_open_settings()?;
        false
    } else {
        show_settings
    };
    if show_settings {
        app.open(&event_loop, Page::Settings)?;
    }
    event_loop.run(move |event, target, flow| {
        *flow = ControlFlow::Wait;
        let result = match event {
            Event::UserEvent(AppEvent::Ipc(page, token, call))
                if app.views.get(&page).is_some_and(|v| v.token == token) =>
            {
                let id = call.id;
                let channel = call.channel.clone();
                match app.dispatch(target, page, token, call) {
                    Ok(value) => {
                        if !value.is_null() {
                            app.reply(page, token, id, &value);
                        }
                        Ok(())
                    }
                    Err(error) => {
                        if id.is_some() {
                            app.reply(
                                page,
                                token,
                                id,
                                &json!({"ok":false,"message":format!("{error:#}")}),
                            );
                        } else if matches!(page, Page::Result | Page::Translate) {
                            app.event(
                                page,
                                if page == Page::Result {
                                    "result:event"
                                } else {
                                    "translate:event"
                                },
                                json!({"type":"error","message":format!("{error:#}")}),
                            );
                        } else {
                            eprintln!("{channel}: {error:#}");
                        }
                        Ok(())
                    }
                }
            }
            Event::UserEvent(AppEvent::Tray(action)) => app.tray_action(target, action),
            Event::UserEvent(AppEvent::Hotkey(id)) => app.begin(
                target,
                match id {
                    2 => Mode::Append,
                    3 => Mode::Translate,
                    _ => Mode::Explain,
                },
            ),
            Event::UserEvent(AppEvent::Meta(meta)) => {
                app.loading_settings = false;
                app.meta = meta;
                if !app.waiting_settings.is_empty() {
                    let value = app.settings_payload();
                    for (page, token, id) in std::mem::take(&mut app.waiting_settings) {
                        app.reply(page, token, Some(id), &value);
                    }
                }
                Ok(())
            }
            Event::UserEvent(AppEvent::Bubble(action)) => app.bubble_action(target, action),
            Event::UserEvent(AppEvent::Selection(id, bounds))
                if app.capture_id == id && app.overlay.is_some() =>
            {
                if let Some(bounds) = bounds {
                    app.finish_selection(bounds)
                } else {
                    app.cancel_selection();
                    Ok(())
                }
            }
            Event::UserEvent(AppEvent::CapturedPixels(id)) => app.prepare_result(target, id),
            Event::UserEvent(AppEvent::Capture(id, shot)) => app.captured(target, id, shot),
            Event::UserEvent(AppEvent::Job(id, page, update)) => {
                app.progress(id, page, update);
                Ok(())
            }
            Event::UserEvent(AppEvent::Reply(page, token, id, value)) => {
                if value.get("phase").is_some() {
                    app.update = Some(value.clone());
                    app.event(Page::Settings, "updates:state", value.clone());
                }
                app.reply(page, token, Some(id), &value);
                Ok(())
            }
            Event::MainEventsCleared
                if repair_auto_launch
                    && app.views.get(&Page::Settings).is_none_or(|view| view.ready) =>
            {
                repair_auto_launch = false;
                // Keep registry repair ordered with Settings saves on the event thread.
                if app.config.auto_launch {
                    platform::repair_auto_launch(&app.dir)
                } else {
                    Ok(())
                }
            }
            #[cfg(feature = "ui-smoke")]
            Event::UserEvent(AppEvent::ProbeBorder) => {
                let probe = (|| -> Result<Value> {
                    let inspect = |hwnd| -> Result<Value> {
                        let mut r = windows_sys::Win32::Foundation::RECT::default();
                        anyhow::ensure!(unsafe { GetWindowRect(hwnd, &mut r) } != 0, "missing test window");
                        let x = (r.left + r.right) / 2;
                        let y = (r.top + r.bottom) / 2;
                        let pixel = |x, y| -> Result<[u8; 4]> {
                            Ok(desktop::capture_region([x, y, 1, 1])?.get_pixel(0, 0).0)
                        };
                        let gutter = pixel(x, r.top + 2)?;
                        let card = pixel(x, y)?;
                        let backdrop = pixel(r.left - 20, r.top + 2)?;
                        let distance = |a: [u8; 4], b: [u8; 4]| {
                            (0..3).map(|i| u32::from(a[i].abs_diff(b[i]))).sum::<u32>()
                        };
                        let outer = [pixel(x, r.top)?, pixel(r.left, y)?,
                            pixel(x, r.bottom - 1)?, pixel(r.right - 1, y)?];
                        let outer_clear = outer.iter().all(|&edge| distance(edge, backdrop) < 65);
                        Ok(json!({"ok":outer_clear && distance(gutter,backdrop)<65 && distance(card,backdrop)>85,
                            "gutter":gutter,"card":card,"backdrop":backdrop,"outer":outer}))
                    };
                    let result = inspect(app.views.get(&Page::Result).context("missing result")?.window.hwnd() as _)?;
                    let bubble = inspect(app.bubble.as_ref().context("missing bubble")?.hwnd())?;
                    let stream = app.session.as_ref().and_then(|s|s.record.messages.last())
                        .is_some_and(|m| m.role == "assistant" && m.content == "Screenshot stream OK");
                    Ok(json!({"ok":result["ok"]==true && bubble["ok"]==true && stream && app.smoke_rendered,
                        "result":result,"bubble":bubble,"stream":stream,"rendered":app.smoke_rendered}))
                })()
                .unwrap_or_else(|error| json!({"ok":false,"error":format!("{error:#}")}));
                let result = std::fs::write(app.dir.join("smoke-result.json"), probe.to_string());
                app.quit = true;
                result.map_err(Into::into)
            }
            Event::WindowEvent {
                window_id,
                event: WindowEvent::CloseRequested,
                ..
            } => {
                if let Some(page) = app
                    .views
                    .iter()
                    .find_map(|(p, v)| (v.window.id() == window_id).then_some(*p))
                {
                    app.close(page);
                }
                Ok(())
            }
            _ => Ok(()),
        };
        if let Err(e) = result {
            eprintln!("{e:#}");
        }
        if app.quit {
            app.views.clear();
            app.overlay.take();
            app.bubble.take();
            app.tray.take();
            *flow = ControlFlow::Exit;
        } else if let Some(deadline) = app.delta_deadline {
            if Instant::now() >= deadline {
                app.flush_deltas();
            } else {
                *flow = ControlFlow::WaitUntil(deadline);
            }
        }
    });
}
fn main() {
    if let Err(error) = run() {
        let message: Vec<_> = format!("{error:#}").encode_utf16().chain([0]).collect();
        let title: Vec<_> = "FloatAsk WebView2".encode_utf16().chain([0]).collect();
        unsafe {
            MessageBoxW(
                std::ptr::null_mut(),
                message.as_ptr(),
                title.as_ptr(),
                MB_ICONERROR,
            );
        }
    }
}
