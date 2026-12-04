#![allow(unsafe_op_in_unsafe_fn)]

pub fn suppress_window_outline(window: isize) {
    use windows_sys::Win32::Graphics::Dwm::*;

    // DWMWA_COLOR_NONE leaves the original renderer's rounded outline intact.
    let no_color: u32 = 0xffff_fffe;
    unsafe {
        // Older Windows builds ignore this unsupported attribute.
        DwmSetWindowAttribute(
            window as HWND,
            DWMWA_BORDER_COLOR as u32,
            (&raw const no_color).cast(),
            size_of::<u32>() as u32,
        );
    }
}
use std::{path::Path, sync::OnceLock};
use windows_sys::Win32::{
    Foundation::*,
    System::{Registry::*, Threading::*},
    UI::{Input::KeyboardAndMouse::*, WindowsAndMessaging::*},
};
pub fn parse_hotkey(text: &str) -> Option<(u32, u32)> {
    let mut modifiers = 0;
    let mut key = None;
    for part in text.split('+').map(str::trim) {
        modifiers |= match part {
            s if s.eq_ignore_ascii_case("alt") => MOD_ALT,
            s if ["ctrl", "control", "commandorcontrol"]
                .iter()
                .any(|alias| s.eq_ignore_ascii_case(alias)) =>
            {
                MOD_CONTROL
            }
            s if s.eq_ignore_ascii_case("shift") => MOD_SHIFT,
            s if s.eq_ignore_ascii_case("win") || s.eq_ignore_ascii_case("super") => MOD_WIN,
            _ => {
                if key.is_some() {
                    return None;
                }
                key = match part.as_bytes() {
                    [unit] if unit.is_ascii_alphanumeric() => {
                        Some(u32::from(unit.to_ascii_uppercase()))
                    }
                    _ if part.eq_ignore_ascii_case("space") => Some(VK_SPACE as u32),
                    _ if part.eq_ignore_ascii_case("tab") => Some(VK_TAB as u32),
                    [b'F' | b'f', ..] => part[1..]
                        .parse::<u32>()
                        .ok()
                        .filter(|f| (1..=24).contains(f))
                        .map(|f| VK_F1 as u32 + f - 1),
                    _ => None,
                };
                key?;
                0
            }
        };
    }
    if modifiers == 0 {
        return None;
    }
    Some((modifiers | MOD_NOREPEAT, key?))
}

pub unsafe fn foreground_context() -> String {
    let window = GetForegroundWindow();
    let mut title = [0u16; 256];
    let len = GetWindowTextW(window, title.as_mut_ptr(), title.len() as i32).max(0) as usize;
    let mut process_id = 0;
    GetWindowThreadProcessId(window, &mut process_id);
    if process_id == GetCurrentProcessId() {
        return String::new();
    }
    let mut title = String::from_utf16_lossy(&title[..len]);
    let process = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, process_id);
    if !process.is_null() {
        let mut buffer = [0u16; 1024];
        let mut len = buffer.len() as u32;
        if QueryFullProcessImageNameW(process, 0, buffer.as_mut_ptr(), &mut len) != 0 {
            let path = String::from_utf16_lossy(&buffer[..len as usize]);
            if let Some(name) = path.rsplit('\\').next() {
                title = format!("{title} ({name})");
            }
        }
        CloseHandle(process);
    }
    title
}

pub fn open_external(url: &str) -> anyhow::Result<()> {
    use std::os::windows::ffi::OsStrExt;
    use windows_sys::Win32::UI::Shell::ShellExecuteW;
    let url = crate::search::web_url(url)?;
    let text: Vec<_> = std::ffi::OsStr::new(url.as_str())
        .encode_wide()
        .chain([0])
        .collect();
    let result = unsafe {
        ShellExecuteW(
            std::ptr::null_mut(),
            std::ptr::null(),
            text.as_ptr(),
            std::ptr::null(),
            std::ptr::null(),
            SW_SHOWNORMAL,
        )
    };
    if result as usize <= 32 {
        anyhow::bail!("无法打开链接");
    }
    Ok(())
}

pub fn fonts() -> Vec<String> {
    use windows_sys::Win32::Graphics::Gdi::*;
    unsafe extern "system" fn font(
        log: *const LOGFONTW,
        _: *const TEXTMETRICW,
        _: u32,
        data: isize,
    ) -> i32 {
        let list = unsafe { &mut *(data as *mut Vec<String>) };
        let name = unsafe { &(*log).lfFaceName };
        let len = name.iter().position(|&x| x == 0).unwrap_or(name.len());
        let name = String::from_utf16_lossy(&name[..len]);
        if !name.starts_with('@') && !name.is_empty() {
            list.push(name);
        }
        1
    }
    let mut fonts = Vec::new();
    unsafe {
        let dc = GetDC(std::ptr::null_mut());
        if !dc.is_null() {
            let info = LOGFONTW {
                lfCharSet: DEFAULT_CHARSET as u8,
                ..Default::default()
            };
            EnumFontFamiliesExW(dc, &info, Some(font), &mut fonts as *mut _ as isize, 0);
            ReleaseDC(std::ptr::null_mut(), dc);
        }
    }
    fonts.sort();
    fonts.dedup();
    fonts
}

const RUN_KEY: *const u16 = windows_sys::w!(r"Software\Microsoft\Windows\CurrentVersion\Run");
const RUN_VALUE: *const u16 = windows_sys::w!("FloatAskWebView");
const PORTABLE_EXE: &str = "FloatAsk-WebView2-x64-native.exe";

fn run_command(exe: &Path, dir: &Path) -> Vec<u16> {
    use std::os::windows::ffi::OsStrExt;
    fn quote(command: &mut Vec<u16>, path: &Path) {
        command.push(u16::from(b'"'));
        let start = command.len();
        command.extend(path.as_os_str().encode_wide());
        // A backslash before a closing quote must be escaped on a Windows command line.
        let trailing = command[start..]
            .iter()
            .rev()
            .take_while(|&&unit| unit == u16::from(b'\\'))
            .count();
        command.extend(std::iter::repeat_n(u16::from(b'\\'), trailing));
        command.push(u16::from(b'"'));
    }
    let mut command = Vec::new();
    quote(&mut command, exe);
    command.extend(" --data-dir ".encode_utf16());
    quote(&mut command, dir);
    command.push(0);
    command
}

pub fn auto_launch(enable: bool, dir: &Path) -> anyhow::Result<()> {
    let command = if enable {
        Some(run_command(
            &std::env::current_exe()?,
            &std::path::absolute(dir)?,
        ))
    } else {
        None
    };
    unsafe {
        let mut handle = std::ptr::null_mut();
        let status = RegOpenKeyExW(HKEY_CURRENT_USER, RUN_KEY, 0, KEY_SET_VALUE, &mut handle);
        let status = if status == ERROR_SUCCESS {
            let status = match command {
                Some(command) => RegSetValueExW(
                    handle,
                    RUN_VALUE,
                    0,
                    REG_SZ,
                    command.as_ptr().cast(),
                    (command.len() * 2) as u32,
                ),
                None => RegDeleteValueW(handle, RUN_VALUE),
            };
            RegCloseKey(handle);
            status
        } else {
            status
        };
        if status != ERROR_SUCCESS && !(status == ERROR_FILE_NOT_FOUND && !enable) {
            return Err(std::io::Error::from_raw_os_error(status as i32).into());
        }
    }
    Ok(())
}

pub fn repair_auto_launch(dir: &Path) -> anyhow::Result<()> {
    // Keep a developer build from replacing a user's portable startup entry.
    if !is_portable_executable(&std::env::current_exe()?) {
        return Ok(());
    }
    let mut size = 0;
    let status = unsafe {
        RegGetValueW(
            HKEY_CURRENT_USER,
            RUN_KEY,
            RUN_VALUE,
            RRF_RT_REG_SZ,
            std::ptr::null_mut(),
            std::ptr::null_mut(),
            &mut size,
        )
    };
    match status {
        ERROR_FILE_NOT_FOUND | ERROR_PATH_NOT_FOUND | ERROR_UNSUPPORTED_TYPE => return Ok(()),
        ERROR_SUCCESS => {}
        status => return Err(std::io::Error::from_raw_os_error(status as i32).into()),
    }
    // Read only an existing value. Restrict the repair to the old packaged path and this profile.
    let mut command = vec![0u16; (size as usize).div_ceil(2) + 1];
    let status = unsafe {
        RegGetValueW(
            HKEY_CURRENT_USER,
            RUN_KEY,
            RUN_VALUE,
            RRF_RT_REG_SZ,
            std::ptr::null_mut(),
            command.as_mut_ptr().cast(),
            &mut size,
        )
    };
    if status != ERROR_SUCCESS {
        return Ok(());
    }
    if stale_run_command(&command, dir) {
        auto_launch(true, dir)?;
    }
    Ok(())
}

fn is_portable_executable(path: &Path) -> bool {
    path.file_name()
        .and_then(|name| name.to_str())
        .is_some_and(|name| name.eq_ignore_ascii_case(PORTABLE_EXE))
}

fn stale_run_command(command: &[u16], dir: &Path) -> bool {
    use std::{ffi::OsString, os::windows::ffi::OsStringExt};
    use windows_sys::Win32::UI::Shell::CommandLineToArgvW;
    if command.first().is_none_or(|&unit| unit == 0) || !command.contains(&0) {
        return false;
    }
    let mut count = 0;
    let argv = unsafe { CommandLineToArgvW(command.as_ptr(), &mut count) };
    if argv.is_null() {
        return false;
    }
    let read_arg = |i| {
        let ptr: *const u16 = unsafe { *argv.add(i) };
        let len = (0..)
            .take_while(|&pos| unsafe { *ptr.add(pos) } != 0)
            .count();
        OsString::from_wide(unsafe { std::slice::from_raw_parts(ptr, len) })
    };
    let stale = if count == 3 && read_arg(1) == "--data-dir" {
        let exe = read_arg(0);
        let profile = read_arg(2);
        let exe = Path::new(&exe);
        let profile = Path::new(&profile);
        is_portable_executable(exe)
            && exe.is_absolute()
            && profile.is_absolute()
            && (profile == dir
                || std::fs::canonicalize(profile).ok().is_some_and(|profile| {
                    std::fs::canonicalize(dir).is_ok_and(|dir| profile == dir)
                }))
            && std::fs::metadata(exe).is_err_and(|err| err.kind() == std::io::ErrorKind::NotFound)
    } else {
        false
    };
    unsafe { LocalFree(argv.cast()) };
    stale
}

#[cfg(test)]
#[test]
fn startup_repair_is_limited_to_a_missing_executable_and_matching_profile() -> anyhow::Result<()> {
    let tempfile = tempfile::tempdir()?;
    let exe = tempfile.path().join(PORTABLE_EXE);
    let profile = tempfile.path().join("测试 Profile");
    let another_profile = tempfile.path().join("Another Profile");
    std::fs::create_dir_all(&profile)?;
    std::fs::create_dir_all(&another_profile)?;
    let with_separator = profile.join("");
    let command = run_command(&exe, &with_separator);

    assert!(stale_run_command(&command, &profile));
    assert!(!stale_run_command(&command, &another_profile));
    let other_exe = tempfile.path().join("Other.exe");
    assert!(!stale_run_command(
        &run_command(&other_exe, &profile),
        &profile
    ));
    std::fs::write(exe, [])?;
    assert!(!stale_run_command(&command, &profile));
    Ok(())
}

const APP_ICON: usize = 101;
static SMALL_ICON: OnceLock<usize> = OnceLock::new();
static LARGE_ICON: OnceLock<usize> = OnceLock::new();

fn app_icon(cache: &OnceLock<usize>, metric: i32) -> HICON {
    // Keep one handle per size for the process lifetime. LR_SHARED reuses the first size loaded.
    *cache.get_or_init(|| unsafe {
        let module = windows_sys::Win32::System::LibraryLoader::GetModuleHandleW(std::ptr::null());
        let size = GetSystemMetrics(metric);
        LoadImageW(module, APP_ICON as *const u16, IMAGE_ICON, size, size, 0) as usize
    }) as HICON
}

pub(crate) fn small_app_icon() -> HICON {
    app_icon(&SMALL_ICON, SM_CXSMICON)
}

pub fn set_window_icon(window: isize) {
    unsafe {
        for (kind, icon) in [
            (ICON_SMALL, small_app_icon()),
            (ICON_BIG, app_icon(&LARGE_ICON, SM_CXICON)),
        ] {
            if !icon.is_null() {
                SendMessageW(window as HWND, WM_SETICON, kind as usize, icon as isize);
            }
        }
    }
}
