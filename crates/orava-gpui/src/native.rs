//! Windows 原生壳：热键、系统托盘、单实例唤醒、透明圆角与桌面悬浮红松鼠。原生回调仅投递事件，不在窗口过程内借用 GPUI。
#![allow(unsafe_code)]
use crate::{
    cards::{Event, Events, MASCOT, View},
    screenshot::geometry::{PixelRect, clip_window_bounds},
    settings_model::{
        DensityMode, EdgeDockEdge, EdgeDockStyle, GpuiSettings, PanelLayout, ParsedHotkey,
        parse_hotkey,
    },
    theme,
};
use orava_core::Paster;
use orava_platform::{
    screenshot::ScreenRect,
    window_selection::{FocusHistory, WindowTarget},
};
use raw_window_handle::{HasWindowHandle, RawWindowHandle};
use std::{cell::RefCell, ffi::OsString, os::windows::ffi::OsStringExt, path::PathBuf};
use windows::{
    Win32::{
        Foundation::*,
        Graphics::{Dwm::*, Gdi::*},
        System::{
            LibraryLoader::GetModuleHandleW,
            Registry::{HKEY_CURRENT_USER, RRF_RT_REG_DWORD, RegGetValueW},
            SystemServices::SS_NOTIFY,
            Threading::{AttachThreadInput, CreateMutexW, GetCurrentProcessId, GetCurrentThreadId},
        },
        UI::{
            Accessibility::{HWINEVENTHOOK, SetWinEventHook, UnhookWinEvent},
            Controls::{
                Dialogs::{
                    GetSaveFileNameW, OFN_DONTADDTORECENT, OFN_EXPLORER, OFN_NOCHANGEDIR,
                    OFN_OVERWRITEPROMPT, OFN_PATHMUSTEXIST, OPENFILENAMEW,
                },
                WM_MOUSELEAVE,
            },
            HiDpi::*,
            Input::KeyboardAndMouse::*,
            Shell::*,
            WindowsAndMessaging::*,
        },
    },
    core::{BOOL, HSTRING, PCWSTR, PWSTR, w},
};
pub(crate) mod bitmap;

pub fn system_english() -> bool {
    // SAFETY: 只查询当前用户的界面语言，低 10 位为主语言 ID。
    unsafe { (windows::Win32::Globalization::GetUserDefaultUILanguage() & 0x3ff) != 4 }
}

pub fn local_data_root() -> anyhow::Result<PathBuf> {
    // SAFETY: 系统返回以 NUL 结尾的已知文件夹路径，复制后用配套分配器释放。
    unsafe {
        let ptr = SHGetKnownFolderPath(&FOLDERID_LocalAppData, KF_FLAG_DEFAULT, None)?;
        let path = PathBuf::from(OsString::from_wide(ptr.as_wide()));
        windows::Win32::System::Com::CoTaskMemFree(Some(ptr.0.cast()));
        Ok(path)
    }
}

/// 返回当前用户 Roaming 应用数据根目录（`%APPDATA%`），对齐 Tauri `app.path().data_dir()`。
pub fn roaming_data_root() -> anyhow::Result<PathBuf> {
    // SAFETY: 系统返回以 NUL 结尾的已知文件夹路径，复制后用配套分配器释放。
    unsafe {
        let ptr = SHGetKnownFolderPath(&FOLDERID_RoamingAppData, KF_FLAG_DEFAULT, None)?;
        let path = PathBuf::from(OsString::from_wide(ptr.as_wide()));
        windows::Win32::System::Com::CoTaskMemFree(Some(ptr.0.cast()));
        Ok(path)
    }
}

/// 返回当前用户图片根目录（`FOLDERID_Pictures`，用于默认录屏保存目录 `Pictures\Orava Recordings`）。
pub fn pictures_root() -> anyhow::Result<PathBuf> {
    // SAFETY: 系统返回以 NUL 结尾的已知文件夹路径，复制后用配套分配器释放。
    unsafe {
        let ptr = SHGetKnownFolderPath(&FOLDERID_Pictures, KF_FLAG_DEFAULT, None)?;
        let path = PathBuf::from(OsString::from_wide(ptr.as_wide()));
        windows::Win32::System::Com::CoTaskMemFree(Some(ptr.0.cast()));
        Ok(path)
    }
}

pub const SINGLE_INSTANCE_MUTEX_PROD: &str = r"Local\io.github.xinqisong.orava.single-instance";
pub const SINGLE_INSTANCE_MUTEX_DEV: &str = r"Local\io.github.xinqisong.orava.dev.single-instance";
pub const SINGLE_INSTANCE_MSG_PROD: &str = "io.github.xinqisong.orava.activate";
pub const SINGLE_INSTANCE_MSG_DEV: &str = "io.github.xinqisong.orava.dev.activate";

pub const fn single_instance_mutex_name(is_dev: bool) -> &'static str {
    if is_dev {
        SINGLE_INSTANCE_MUTEX_DEV
    } else {
        SINGLE_INSTANCE_MUTEX_PROD
    }
}

pub const fn single_instance_msg_name(is_dev: bool) -> &'static str {
    if is_dev {
        SINGLE_INSTANCE_MSG_DEV
    } else {
        SINGLE_INSTANCE_MSG_PROD
    }
}

pub const fn main_window_title(is_dev: bool) -> &'static str {
    if is_dev { "Orava Dev" } else { "Orava" }
}

pub const fn tray_tooltip(is_dev: bool) -> &'static str {
    if is_dev { "Orava Dev" } else { "Orava" }
}

/// Windows 命名互斥锁守卫：持有期间阻止同模式双开，退出时自动释放句柄。
pub struct SingleInstanceGuard(HANDLE);

impl SingleInstanceGuard {
    pub fn acquire(is_dev: bool) -> anyhow::Result<Option<Self>> {
        Self::acquire_named(single_instance_mutex_name(is_dev))
    }

    pub(crate) fn acquire_named(name: &str) -> anyhow::Result<Option<Self>> {
        let wide = HSTRING::from(name);
        // SAFETY: CreateMutexW 接收有效以 NUL 结尾的宽字符串名称；立即读取线程最后错误码区分首次创建与已存在。
        unsafe {
            let handle = CreateMutexW(None, false, &wide)?;
            if GetLastError() == ERROR_ALREADY_EXISTS {
                let _ = CloseHandle(handle);
                return Ok(None);
            }
            Ok(Some(Self(handle)))
        }
    }
}

impl Drop for SingleInstanceGuard {
    fn drop(&mut self) {
        // SAFETY: 句柄由 CreateMutexW 创建且仅在此处释放一次。
        unsafe {
            let _ = CloseHandle(self.0);
        }
    }
}

fn activate_window_message(is_dev: bool) -> u32 {
    static PROD_MSG: std::sync::OnceLock<u32> = std::sync::OnceLock::new();
    static DEV_MSG: std::sync::OnceLock<u32> = std::sync::OnceLock::new();
    let slot = if is_dev { &DEV_MSG } else { &PROD_MSG };
    *slot.get_or_init(|| {
        let wide = HSTRING::from(single_instance_msg_name(is_dev));
        // SAFETY: RegisterWindowMessageW 接收有效宽字符串，返回系统全局唯一私有消息编号。
        unsafe { RegisterWindowMessageW(&wide) }
    })
}

struct EnumActivateCtx {
    target_title: Vec<u16>,
    current_pid: u32,
    msg: u32,
    notified: bool,
}

unsafe extern "system" fn enum_activate_window(hwnd: HWND, lp: LPARAM) -> BOOL {
    if lp.0 == 0 {
        return BOOL(0);
    }
    // SAFETY: lp 指向栈上存活于 EnumWindows 同步调用期间的 EnumActivateCtx。
    unsafe {
        let ctx = &mut *(lp.0 as *mut EnumActivateCtx);
        let mut pid = 0u32;
        let _ = GetWindowThreadProcessId(hwnd, Some(&mut pid));
        if pid == 0 || pid == ctx.current_pid {
            return BOOL(1);
        }
        let len = GetWindowTextLengthW(hwnd);
        if len <= 0 || len as usize != ctx.target_title.len() {
            return BOOL(1);
        }
        let mut buf = vec![0u16; (len as usize) + 1];
        let copied = GetWindowTextW(hwnd, &mut buf) as usize;
        if copied == ctx.target_title.len() && buf[..copied] == ctx.target_title[..] {
            let _ = AllowSetForegroundWindow(pid);
            if PostMessageW(Some(hwnd), ctx.msg, WPARAM(0), LPARAM(0)).is_ok() {
                ctx.notified = true;
            }
        }
        BOOL(1)
    }
}

/// 查找已运行的同模式 Orava 实例并投递私有激活消息唤醒主面板。
pub fn notify_existing_instance(is_dev: bool) -> bool {
    let msg = activate_window_message(is_dev);
    if msg == 0 {
        return false;
    }
    let target_title: Vec<u16> = main_window_title(is_dev).encode_utf16().collect();
    // SAFETY: GetCurrentProcessId 无前置条件。
    let current_pid = unsafe { GetCurrentProcessId() };
    for _ in 0..10 {
        let mut ctx = EnumActivateCtx {
            target_title: target_title.clone(),
            current_pid,
            msg,
            notified: false,
        };
        // SAFETY: 同步枚举顶层窗口，ctx 在调用返回前始终有效。
        unsafe {
            let _ = EnumWindows(Some(enum_activate_window), LPARAM((&raw mut ctx) as isize));
        }
        if ctx.notified {
            return true;
        }
        std::thread::sleep(std::time::Duration::from_millis(50));
    }
    false
}

pub fn single_link(path: &std::path::Path) -> std::io::Result<bool> {
    use std::os::windows::io::AsRawHandle;
    use windows::Win32::Storage::FileSystem::{
        BY_HANDLE_FILE_INFORMATION, GetFileInformationByHandle,
    };
    let file = std::fs::File::open(path)?;
    let mut info = BY_HANDLE_FILE_INFORMATION::default();
    // SAFETY: 文件持有有效句柄，输出缓冲在调用期间独占。
    unsafe { GetFileInformationByHandle(HANDLE(file.as_raw_handle()), &mut info) }?;
    Ok(info.nNumberOfLinks == 1)
}

#[cfg(test)]
#[test]
fn occupied_shortcut_leaves_old_registration_intact() {
    let old = parse_hotkey("Ctrl+Alt+Shift+V");
    let mut slot = (1, old);
    let mut calls = vec![];
    assert!(
        replace_hotkey(&mut slot, parse_hotkey("Ctrl+Alt+G"), |id, key| {
            calls.push((id, key));
            false
        })
        .is_err()
    );
    assert_eq!(slot, (1, old));
    assert_eq!(calls, vec![(1 ^ 2, parse_hotkey("Ctrl+Alt+G"))]);
}

const HOTKEY_PANEL: i32 = 0x4f56;
const HOTKEY_SCREENSHOT: i32 = 0x4f57;
const HOTKEY_COLOR_PICKER: i32 = 0x4f5a;
const SETTINGS_SUBCLASS_ID: usize = 0x4f58;
const PIN_SUBCLASS_ID: usize = 0x4f59;
const DOCK_ANIM_TIMER_ID: usize = 0x4f60;
const TOAST_SUBCLASS_ID: usize = 0x4f61;
const TOOL_SUBCLASS_ID: usize = 0x4f62;
const HOVER_SUBCLASS_ID: usize = 0x4f63;
const RECORDING_FRAME_SUBCLASS_ID: usize = 0x4f64;
const RECORDING_BAR_SUBCLASS_ID: usize = 0x4f65;
const RECORDING_DONE_SUBCLASS_ID: usize = 0x4f66;
const SCROLL_PREVIEW_SUBCLASS_ID: usize = 0x4f67;
/// 主应用图标资源 ID，与 `build.rs` 中 `tauri_winres::WindowsResource::set_icon` 默认写入的 ID 一致。
const APP_ICON_RES_ID: u16 = 32512;
const APP_ICON_ICO: &[u8] = include_bytes!("../assets/icon.ico");

thread_local! {static PIN_KEY:std::cell::Cell<bool>=const{std::cell::Cell::new(false)};}
pub fn consume_pin_key() {
    PIN_KEY.set(true);
}
const TRAY: u32 = WM_APP + 8;
const FIT: u32 = WM_APP + 9;
const START_DRAG: u32 = WM_APP + 10;
const DISMISS_OUTSIDE: u32 = WM_APP + 11;
const PIN_FIT: u32 = WM_APP + 12;
const TOAST_FIT: u32 = WM_APP + 13;
const TOOL_FIT: u32 = WM_APP + 14;
const HOVER_FIT: u32 = WM_APP + 15;
const RECORDING_FRAME_FIT: u32 = WM_APP + 16;
const RECORDING_BAR_FIT: u32 = WM_APP + 17;
const RECORDING_DONE_FIT: u32 = WM_APP + 18;
const SCROLL_PREVIEW_FIT: u32 = WM_APP + 19;
thread_local! {
    static DOCK: RefCell<Option<Dock>> = const { RefCell::new(None) };
    static FOCUS_HISTORY: RefCell<FocusHistory> = RefCell::new(FocusHistory::default());
    static SETTINGS_MODAL_OPEN: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
    static PIN_BOUNDS: RefCell<std::collections::HashMap<isize, (ScreenRect, bool)>> =
        RefCell::new(std::collections::HashMap::new());
    /// 仅在 EXE 未嵌入图标资源而走 `icon.ico` 回退创建时记录自有 HICON，确保窗口销毁时 DestroyIcon 零泄漏。
    static OWNED_WINDOW_ICONS: RefCell<std::collections::HashMap<isize, Vec<HICON>>> =
        RefCell::new(std::collections::HashMap::new());
}

/// 加载指定像素尺寸的应用图标：
/// 优先从当前 EXE 资源（ID 32512）以 `LR_SHARED` 加载（系统托管生命周期，不得 `DestroyIcon`，零泄漏）；
/// 若资源缺失（如测试二进制环境），回退到内嵌 `icon.ico` 创建自有 `HICON`（调用方负责销毁）。
fn load_app_icon_for_size(cx: i32, cy: i32) -> Option<(HICON, bool)> {
    let w = cx.max(16);
    let h = cy.max(16);
    // SAFETY: GetModuleHandleW(None) 返回当前 EXE 模块句柄（无需释放）；
    // LoadImageW 使用 LR_SHARED 从模块资源加载图标，返回句柄由系统托管生命周期，不会泄漏。
    unsafe {
        if let Ok(module) = GetModuleHandleW(None)
            && let Ok(handle) = LoadImageW(
                Some(module.into()),
                PCWSTR(APP_ICON_RES_ID as usize as *const u16),
                IMAGE_ICON,
                w,
                h,
                LR_DEFAULTCOLOR | LR_SHARED,
            )
            && !handle.is_invalid()
        {
            return Some((HICON(handle.0), false));
        }
    }
    bitmap::icon_from_ico(APP_ICON_ICO, w.max(h))
        .ok()
        .map(|icon| (icon, true))
}

fn destroy_owned_window_icons(hwnd: HWND) {
    let icons = OWNED_WINDOW_ICONS.with(|m| m.borrow_mut().remove(&(hwnd.0 as isize)));
    if let Some(icons) = icons {
        // SAFETY: 仅对回退路径创建的非 LR_SHARED 自有 HICON 调用 DestroyIcon。
        unsafe {
            for icon in icons {
                let _ = DestroyIcon(icon);
            }
        }
    }
}

/// 为指定窗口绑定系统 DPI 匹配的 `ICON_BIG` 与 `ICON_SMALL` 应用图标。
/// 正常打包的 `Orava.exe` 走 `LR_SHARED` 共享资源，无额外句柄分配；回退图标将在 `WM_NCDESTROY` 时释放。
fn apply_window_icons(hwnd: HWND) {
    // SAFETY: 查询系统 DPI 对应的大/小图标尺寸并向自有窗口投递 WM_SETICON。
    unsafe {
        let dpi = GetDpiForWindow(hwnd).max(96);
        let big_w = GetSystemMetricsForDpi(SM_CXICON, dpi);
        let big_h = GetSystemMetricsForDpi(SM_CYICON, dpi);
        let small_w = GetSystemMetricsForDpi(SM_CXSMICON, dpi);
        let small_h = GetSystemMetricsForDpi(SM_CYSMICON, dpi);

        let mut owned = Vec::new();
        if let Some((icon, is_owned)) = load_app_icon_for_size(big_w, big_h) {
            let _ = SendMessageW(
                hwnd,
                WM_SETICON,
                Some(WPARAM(ICON_BIG as usize)),
                Some(LPARAM(icon.0 as isize)),
            );
            if is_owned {
                owned.push(icon);
            }
        }
        if let Some((icon, is_owned)) = load_app_icon_for_size(small_w, small_h) {
            let _ = SendMessageW(
                hwnd,
                WM_SETICON,
                Some(WPARAM(ICON_SMALL as usize)),
                Some(LPARAM(icon.0 as isize)),
            );
            if is_owned {
                owned.push(icon);
            }
        }
        if !owned.is_empty() {
            destroy_owned_window_icons(hwnd);
            OWNED_WINDOW_ICONS.with(|m| {
                m.borrow_mut().insert(hwnd.0 as isize, owned);
            });
        }
    }
}

pub fn set_settings_modal_open(open: bool) {
    SETTINGS_MODAL_OPEN.with(|c| c.set(open));
}

pub fn remember_foreground() {
    FOCUS_HISTORY.with(|h| h.borrow_mut().remember());
}

pub fn entering_tray() {
    FOCUS_HISTORY.with(|h| h.borrow_mut().entering_tray());
}

pub fn resolve_foreground_target(from_tray: bool) -> Option<WindowTarget> {
    FOCUS_HISTORY.with(|h| h.borrow_mut().target(from_tray))
}

struct Dock {
    panel_hwnd: HWND,
    hwnd: HWND,
    events: Events,
    paster: std::sync::Arc<orava_platform::SystemPaster>,
    icon: HICON,
    base: Vec<u8>,
    size: i32,
    scale: f32,
    style: EdgeDockStyle,
    edge: EdgeDockEdge,
    docked: bool,
    enabled: bool,
    hide_fullscreen: bool,
    drawer_open: bool,
    dragging_window: bool,
    drag: Option<(POINT, RECT)>,
    moved: bool,
    hover: bool,
    hover_progress: f32,
    hover_from: f32,
    hover_target: f32,
    hover_started: Option<std::time::Instant>,
    hover_timer_active: bool,
    close: bool,
    dark: bool,
    panel_hotkey: (i32, Option<ParsedHotkey>),
    screenshot_hotkey: (i32, Option<ParsedHotkey>),
    color_picker_hotkey: (i32, Option<ParsedHotkey>),
    dock_hooks: [HWINEVENTHOOK; 2],
    outside_hook: HHOOK,
    outside_opened_at: Option<std::time::Instant>,
    fit: Option<(RECT, bool)>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum HookTransition {
    Install,
    Uninstall,
    Noop,
}

/// 纯函数：根据当前钩子安装态与目标监听态，决定安装、卸载还是保持不变。
pub(crate) const fn outside_hook_transition(has_hook: bool, want_watch: bool) -> HookTransition {
    match (has_hook, want_watch) {
        (false, true) => HookTransition::Install,
        (true, false) => HookTransition::Uninstall,
        _ => HookTransition::Noop,
    }
}

/// 纯函数：判断物理坐标点是否落在指定屏幕矩形内（左闭右开、上闭下开）。
pub(crate) const fn point_in_rect(pt: POINT, rect: RECT) -> bool {
    pt.x >= rect.left && pt.x < rect.right && pt.y >= rect.top && pt.y < rect.bottom
}

/// 纯函数：过滤全局低级鼠标钩子消息，仅响应鼠标按下事件。
pub(crate) const fn is_outside_dismiss_button(msg: u32) -> bool {
    matches!(
        msg,
        WM_LBUTTONDOWN | WM_RBUTTONDOWN | WM_MBUTTONDOWN | WM_XBUTTONDOWN
    )
}

/// 纯函数：判定全局鼠标按下事件是否应关闭当前可见悬浮窗（含拖动、截图、保护期与悬浮红松鼠豁免）。
pub(crate) fn should_dismiss_for_outside_click(
    pt: POINT,
    panel_rect: RECT,
    dock_rect: Option<RECT>,
    panel_visible: bool,
    dragging_window: bool,
    screenshot_busy: bool,
    elapsed_since_open_ms: Option<u64>,
) -> bool {
    if !panel_visible || dragging_window || screenshot_busy {
        return false;
    }
    if elapsed_since_open_ms.is_some_and(|ms| ms < crate::panel::DEACTIVATE_GRACE_MS) {
        return false;
    }
    if point_in_rect(pt, panel_rect) {
        return false;
    }
    if dock_rect.is_some_and(|r| point_in_rect(pt, r)) {
        return false;
    }
    true
}

/// 纯函数：仅抽屉模式拖动结束时同步红松鼠停靠坐标，主面板拖动结束不动红松鼠。
pub(crate) const fn should_sync_dock_after_drag(drawer_open: bool) -> bool {
    drawer_open
}

fn with_dock(f: impl FnOnce(&mut Dock)) {
    DOCK.with(|cell| {
        if let Ok(mut d) = cell.try_borrow_mut()
            && let Some(d) = d.as_mut()
        {
            f(d)
        }
    })
}

fn cursor() -> POINT {
    let (x, y) = orava_platform::dock::cursor_pos().unwrap_or_default();
    POINT { x, y }
}

fn screen(pt: POINT) -> (RECT, f32) {
    // SAFETY: 使用距离物理光标最近的有效监视器和定长输出结构。
    unsafe {
        let monitor = MonitorFromPoint(pt, MONITOR_DEFAULTTONEAREST);
        let mut info = MONITORINFO {
            cbSize: std::mem::size_of::<MONITORINFO>() as _,
            ..Default::default()
        };
        let _ = GetMonitorInfoW(monitor, &mut info);
        let (mut x, mut y) = (96, 96);
        let _ = GetDpiForMonitor(monitor, MDT_EFFECTIVE_DPI, &mut x, &mut y);
        (info.rcWork, x.max(96) as f32 / 96.)
    }
}

fn handle(window: &gpui::Window) -> anyhow::Result<HWND> {
    let RawWindowHandle::Win32(raw) = HasWindowHandle::window_handle(window)
        .map_err(|e| anyhow::anyhow!("{e}"))?
        .as_raw()
    else {
        anyhow::bail!("Win32 window required")
    };
    Ok(HWND(raw.hwnd.get() as *mut _))
}

pub fn hwnd_of(window: &gpui::Window) -> isize {
    handle(window).map(|h| h.0 as isize).unwrap_or(0)
}

fn style() -> WINDOW_STYLE {
    WS_POPUP | WINDOW_STYLE(SS_NOTIFY.0)
}

fn tray(hwnd: HWND, icon: HICON) -> NOTIFYICONDATAW {
    let mut data = NOTIFYICONDATAW {
        cbSize: std::mem::size_of::<NOTIFYICONDATAW>() as _,
        hWnd: hwnd,
        uID: 1,
        uFlags: NIF_ICON | NIF_MESSAGE | NIF_TIP,
        uCallbackMessage: TRAY,
        hIcon: icon,
        ..Default::default()
    };
    for (dst, src) in data
        .szTip
        .iter_mut()
        .zip(tray_tooltip(crate::is_dev_build()).encode_utf16())
    {
        *dst = src
    }
    data
}

fn hotkey_mods(hk: ParsedHotkey) -> HOT_KEY_MODIFIERS {
    let mut m = MOD_NOREPEAT;
    if hk.ctrl {
        m |= MOD_CONTROL;
    }
    if hk.alt {
        m |= MOD_ALT;
    }
    if hk.shift {
        m |= MOD_SHIFT;
    }
    if hk.win {
        m |= MOD_WIN;
    }
    m
}

/// 关闭 Windows DWM 矩形边框、系统圆角与非客户区矩形阴影，保证 DirectComposition 逐像素透明圆角在纯白背景下零拖影。
fn disable_dwm_frame_artifacts(hwnd: HWND) {
    // SAFETY: 仅对本进程自有窗口设置 DWM 标量属性，失败安全忽略（如旧版 Windows 不支持某属性）。
    unsafe {
        let ncrp: u32 = DWMNCRP_DISABLED.0 as u32;
        let _ = DwmSetWindowAttribute(
            hwnd,
            DWMWA_NCRENDERING_POLICY,
            (&raw const ncrp).cast(),
            std::mem::size_of::<u32>() as u32,
        );
        let corner: u32 = DWMWCP_DONOTROUND.0 as u32;
        let _ = DwmSetWindowAttribute(
            hwnd,
            DWMWA_WINDOW_CORNER_PREFERENCE,
            (&raw const corner).cast(),
            std::mem::size_of::<u32>() as u32,
        );
        let border_none: u32 = DWMWA_COLOR_NONE;
        let _ = DwmSetWindowAttribute(
            hwnd,
            DWMWA_BORDER_COLOR,
            (&raw const border_none).cast(),
            std::mem::size_of::<u32>() as u32,
        );
    }
}

/// 将无边框弹窗窗口切换为纯 `WS_POPUP` 并关闭 DWM 矩形阴影/边框，保留 GPUI 的 DirectComposition 抗锯齿透明通道。
fn configure_transparent_popup(hwnd: HWND) {
    // SAFETY: 仅修改本进程自有窗口样式并触发框架重算。
    unsafe {
        let cur = GetWindowLongPtrW(hwnd, GWL_STYLE);
        let strip = (WS_CAPTION | WS_THICKFRAME | WS_BORDER | WS_DLGFRAME).0 as isize;
        let next = (cur & !strip) | (WS_POPUP.0 as isize);
        if next != cur {
            let _ = SetWindowLongPtrW(hwnd, GWL_STYLE, next);
        }
        disable_dwm_frame_artifacts(hwnd);
        let _ = SetWindowPos(
            hwnd,
            None,
            0,
            0,
            0,
            0,
            SWP_FRAMECHANGED | SWP_NOMOVE | SWP_NOSIZE | SWP_NOZORDER | SWP_NOACTIVATE,
        );
    }
}

/// 可靠地将自有窗口置前并激活焦点（必要时短暂附加前台线程输入队列以突破后台进程前景锁，绝不模拟按键）。
fn bring_hwnd_to_foreground(hwnd: HWND) {
    // SAFETY: 仅激活本进程自有窗口；AttachThreadInput 仅在线程不同时成对附加与分离。
    unsafe {
        let _ = AllowSetForegroundWindow(ASFW_ANY);
        if IsIconic(hwnd).as_bool() {
            let _ = ShowWindow(hwnd, SW_RESTORE);
        } else {
            let _ = ShowWindow(hwnd, SW_SHOW);
        }
        let fg = GetForegroundWindow();
        let cur_tid = GetCurrentThreadId();
        let fg_tid = if fg.0.is_null() {
            0
        } else {
            GetWindowThreadProcessId(fg, None)
        };
        let attached =
            fg_tid != 0 && fg_tid != cur_tid && AttachThreadInput(fg_tid, cur_tid, true).as_bool();
        let _ = BringWindowToTop(hwnd);
        let _ = SetForegroundWindow(hwnd);
        let _ = SetActiveWindow(hwnd);
        let _ = SetFocus(Some(hwnd));
        if attached {
            let _ = AttachThreadInput(fg_tid, cur_tid, false);
        }
    }
}

pub fn register(
    window: &gpui::Window,
    events: Events,
    settings: &GpuiSettings,
    dark: bool,
    paster: std::sync::Arc<orava_platform::SystemPaster>,
) -> anyhow::Result<()> {
    let panel = handle(window)?;
    orava_platform::disable_window_transitions(panel.0 as isize);
    configure_transparent_popup(panel);
    apply_window_icons(panel);
    let (area, scale) = screen(cursor());
    let logical = std::env::args()
        .find_map(|a| a.strip_prefix("--size=")?.parse::<u16>().ok())
        .unwrap_or(settings.edge_dock_size)
        .clamp(40, 96);
    let size = (logical as f32 * scale).round() as i32;
    let base = match settings.edge_dock_style {
        EdgeDockStyle::Squirrel => bitmap::pixels(MASCOT, size)?,
        EdgeDockStyle::Minimal => bitmap::minimal_edge_pixels(size, settings.edge_dock_edge, dark),
    };

    let x = match settings.edge_dock_edge {
        EdgeDockEdge::Left => area.left,
        EdgeDockEdge::Right => area.right - size,
    };
    // SAFETY: STATIC 属于系统，窗口、子类、图标和线程局部状态均由当前 UI 线程独占。
    unsafe {
        let hwnd = CreateWindowExW(
            WS_EX_LAYERED | WS_EX_TOOLWINDOW | WS_EX_TOPMOST | WS_EX_NOACTIVATE,
            w!("STATIC"),
            w!("Orava Squirrel"),
            style(),
            x,
            (area.bottom + area.top - size) / 2,
            size,
            size,
            None,
            None,
            None,
            None,
        )?;
        let icon = match bitmap::tray_icon() {
            Ok(icon) => icon,
            Err(err) => {
                let _ = DestroyWindow(hwnd);
                return Err(err);
            }
        };
        if !SetWindowSubclass(hwnd, Some(squirrel), 1, 0).as_bool()
            || !SetWindowSubclass(panel, Some(messages), HOTKEY_PANEL as usize, 0).as_bool()
        {
            let _ = DestroyWindow(hwnd);
            let _ = DestroyIcon(icon);
            anyhow::bail!("failed to install window subclass");
        }
        let parsed_panel = parse_hotkey(&settings.shortcut);
        let registered_panel = parsed_panel.filter(|hk| {
            RegisterHotKey(Some(panel), HOTKEY_PANEL, hotkey_mods(*hk), hk.vk).is_ok()
        });
        let registered_shot = settings
            .screenshot_shortcut
            .as_deref()
            .and_then(parse_hotkey)
            .filter(|hk| {
                RegisterHotKey(Some(panel), HOTKEY_SCREENSHOT, hotkey_mods(*hk), hk.vk).is_ok()
            });
        let registered_picker = settings
            .color_picker_shortcut
            .as_deref()
            .and_then(parse_hotkey)
            .filter(|hk| {
                RegisterHotKey(Some(panel), HOTKEY_COLOR_PICKER, hotkey_mods(*hk), hk.vk).is_ok()
            });
        let dock = Dock {
            panel_hwnd: panel,
            hwnd,
            events,
            paster,
            icon,
            base,
            size,
            scale,
            style: settings.edge_dock_style,
            edge: settings.edge_dock_edge,
            docked: true,
            enabled: settings.edge_dock_enabled,
            hide_fullscreen: settings.edge_dock_hide_fullscreen,
            drawer_open: false,
            dragging_window: false,
            drag: None,
            moved: false,
            hover: false,
            hover_progress: 0.0,
            hover_from: 0.0,
            hover_target: 0.0,
            hover_started: None,
            hover_timer_active: false,
            close: false,
            dark,
            panel_hotkey: (HOTKEY_PANEL, registered_panel),
            screenshot_hotkey: (HOTKEY_SCREENSHOT, registered_shot),
            color_picker_hotkey: (HOTKEY_COLOR_PICKER, registered_picker),
            dock_hooks: [EVENT_SYSTEM_FOREGROUND, EVENT_OBJECT_LOCATIONCHANGE].map(|event| {
                let hook = SetWinEventHook(
                    event,
                    event,
                    None,
                    Some(foreground_changed),
                    0,
                    0,
                    WINEVENT_OUTOFCONTEXT,
                );
                if hook.is_invalid() {
                    tracing::warn!(event, "dock event hook unavailable");
                }
                hook
            }),
            outside_hook: HHOOK::default(),
            outside_opened_at: None,
            fit: None,
        };
        dock.paint();
        DOCK.with(|d| d.replace(Some(dock)));
        refresh_dock();
        Shell_NotifyIconW(NIM_ADD, &tray(panel, icon)).ok()?;
    }
    Ok(())
}

// 两个 ID 交替使用，先申请新组合键再交还原来的，避免冲突时丢失旧热键。
fn replace_hotkey(
    slot: &mut (i32, Option<ParsedHotkey>),
    next: Option<ParsedHotkey>,
    mut change: impl FnMut(i32, Option<ParsedHotkey>) -> bool,
) -> Result<(), String> {
    if slot.1 == next {
        return Ok(());
    }
    let other = slot.0 ^ 2;
    if next.is_some() && !change(other, next) {
        return Err("注册失败，该组合键可能已被其他应用占用".into());
    }
    if slot.1.is_some() && !change(slot.0, None) {
        if next.is_some() {
            change(other, None);
        }
        return Err("无法注销已绑定的快捷键".into());
    }
    *slot = (other, next);
    Ok(())
}

#[derive(Clone, Copy)]
enum HotkeySlot {
    Panel,
    Screenshot,
    ColorPicker,
}

fn bind_shortcut(target: HotkeySlot, chord: Option<&str>) -> Result<(), String> {
    let next = chord
        .map(|s| parse_hotkey(s).ok_or_else(|| "快捷键格式无效".to_owned()))
        .transpose()?;
    let mut result = Err("主窗口尚未初始化".into());
    with_dock(|d| {
        let slot = match target {
            HotkeySlot::Panel => &mut d.panel_hotkey,
            HotkeySlot::Screenshot => &mut d.screenshot_hotkey,
            HotkeySlot::ColorPicker => &mut d.color_picker_hotkey,
        };
        // SAFETY: HWND 由本 UI 线程持有，ID 只使用三组互不重叠的固定值（0x4f56/54, 0x4f57/55, 0x4f5a/58）。
        result = replace_hotkey(slot, next, |id, key| unsafe {
            match key {
                Some(hk) => RegisterHotKey(Some(d.panel_hwnd), id, hotkey_mods(hk), hk.vk).is_ok(),
                None => UnregisterHotKey(Some(d.panel_hwnd), id).is_ok(),
            }
        });
    });
    result
}
pub fn update_panel_hotkey(chord: &str) -> Result<(), String> {
    bind_shortcut(HotkeySlot::Panel, Some(chord))
}
pub fn update_screenshot_hotkey(chord: Option<&str>) -> Result<(), String> {
    bind_shortcut(HotkeySlot::Screenshot, chord)
}
pub fn update_color_picker_hotkey(chord: Option<&str>) -> Result<(), String> {
    bind_shortcut(HotkeySlot::ColorPicker, chord)
}

/// 读取 Windows 系统浅/深色应用主题（`AppsUseLightTheme == 0` 表示深色）。
pub fn system_prefers_dark() -> bool {
    SYSTEM_DARK.load(std::sync::atomic::Ordering::Acquire)
}
static SYSTEM_DARK: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// 读取 Windows 系统「减少动态效果」设置（`SPI_GETCLIENTAREAANIMATION == FALSE` 表示关闭动画）。
pub fn prefers_reduced_motion() -> bool {
    REDUCED_MOTION.load(std::sync::atomic::Ordering::Acquire)
}
static REDUCED_MOTION: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

pub fn refresh_reduced_motion() {
    let mut client_area_animation = BOOL(1);
    // SAFETY: 只读查询系统客户区动画开关，输出指向栈上 BOOL。
    let ok = unsafe {
        SystemParametersInfoW(
            SPI_GETCLIENTAREAANIMATION,
            0,
            Some((&raw mut client_area_animation).cast()),
            SYSTEM_PARAMETERS_INFO_UPDATE_FLAGS(0),
        )
    }
    .is_ok();
    REDUCED_MOTION.store(
        ok && !client_area_animation.as_bool(),
        std::sync::atomic::Ordering::Release,
    );
}

pub fn refresh_system_theme() {
    let mut val: u32 = 1;
    let mut len: u32 = std::mem::size_of::<u32>() as u32;
    // SAFETY: HKCU 为预定义句柄，读取只读 DWORD 主题键。
    let err = unsafe {
        RegGetValueW(
            HKEY_CURRENT_USER,
            w!(r"Software\Microsoft\Windows\CurrentVersion\Themes\Personalize"),
            w!("AppsUseLightTheme"),
            RRF_RT_REG_DWORD,
            None,
            Some((&mut val as *mut u32).cast()),
            Some(&mut len),
        )
    };
    SYSTEM_DARK.store(
        err == ERROR_SUCCESS && val == 0,
        std::sync::atomic::Ordering::Release,
    );
}

/// 配置独立设置窗口的无边框透明圆角外壳（保留 8 边缩放与最小尺寸约束，关闭 DWM 矩形边框/阴影避免纯白底拖影）。
pub fn configure_settings_window(window: &gpui::Window) {
    let Ok(hwnd) = handle(window) else { return };
    orava_platform::disable_window_transitions(hwnd.0 as isize);
    // SAFETY: 仅作用于本进程自建的 GPUI 设置窗句柄。
    unsafe {
        let cur_style = GetWindowLongPtrW(hwnd, GWL_STYLE);
        let strip_style = (WS_CAPTION | WS_BORDER | WS_DLGFRAME).0 as isize;
        let next_style = (cur_style & !strip_style)
            | (WS_POPUP | WS_THICKFRAME | WS_SYSMENU | WS_MINIMIZEBOX | WS_MAXIMIZEBOX).0 as isize;
        if next_style != cur_style {
            let _ = SetWindowLongPtrW(hwnd, GWL_STYLE, next_style);
        }
        let ex = GetWindowLongPtrW(hwnd, GWL_EXSTYLE);
        let clear =
            (WS_EX_NOACTIVATE | WS_EX_TOPMOST | WS_EX_WINDOWEDGE | WS_EX_CLIENTEDGE).0 as isize;
        let next_ex = (ex & !clear) | (WS_EX_APPWINDOW.0 as isize);
        if next_ex != ex {
            let _ = SetWindowLongPtrW(hwnd, GWL_EXSTYLE, next_ex);
        }
        let _ = SetWindowSubclass(hwnd, Some(settings_wndproc), SETTINGS_SUBCLASS_ID, 0);
        apply_window_icons(hwnd);
        disable_dwm_frame_artifacts(hwnd);
        // 触发一次框架重算，立即去掉原生标题栏非客户区。
        let _ = SetWindowPos(
            hwnd,
            None,
            0,
            0,
            0,
            0,
            SWP_FRAMECHANGED | SWP_NOMOVE | SWP_NOSIZE | SWP_NOZORDER | SWP_NOACTIVATE,
        );
    }
}

pub fn bring_to_front(window: &gpui::Window) {
    let Ok(hwnd) = handle(window) else { return };
    bring_hwnd_to_foreground(hwnd);
}

pub fn toggle_maximize(window: &gpui::Window) {
    let Ok(hwnd) = handle(window) else { return };
    // SAFETY: 仅切换本进程自有设置窗的最大化/还原状态。
    unsafe {
        let cmd = if IsZoomed(hwnd).as_bool() {
            SW_RESTORE
        } else {
            SW_MAXIMIZE
        };
        let _ = ShowWindow(hwnd, cmd);
    }
}

pub fn open_url(url: &str) -> bool {
    if !url::Url::parse(url).is_ok_and(|u| {
        u.scheme() == "https"
            && u.host_str() == Some("github.com")
            && u.username().is_empty()
            && u.password().is_none()
            && u.port().is_none()
            && (u.path() == "/xinqisong/orava"
                || u.path().starts_with("/xinqisong/orava/releases/"))
    }) {
        return false;
    }
    let wide = HSTRING::from(url);
    // SAFETY: 仅用 ShellExecuteW 打开经校验的 GitHub 项目链接。
    let res = unsafe { ShellExecuteW(None, w!("open"), &wide, None, None, SW_SHOWNORMAL) };
    (res.0 as isize) > 32
}

/// 在严格校验为 `http://` 或 `https://` 链接后，调用系统默认浏览器打开。
pub fn open_external_url(url: &str) -> bool {
    let Some(safe_url) = crate::smart_actions::validate_openable_url(url) else {
        return false;
    };
    let wide = HSTRING::from(safe_url.as_str());
    // SAFETY: 仅在 `validate_openable_url` 确认 scheme 为 http/https 且 host 非空后调用 ShellExecuteW。
    let res = unsafe { ShellExecuteW(None, w!("open"), &wide, None, None, SW_SHOWNORMAL) };
    (res.0 as isize) > 32
}

/// 在当前后台线程内安全初始化 WinRT/COM MTA（如已初始化 STA 则不强行反初始化），供离线 OCR 调用。
pub fn run_in_winrt_mta<T>(f: impl FnOnce() -> T) -> T {
    use windows::Win32::System::Com::{COINIT_MULTITHREADED, CoInitializeEx, CoUninitialize};

    struct ComMtaGuard(bool);
    impl Drop for ComMtaGuard {
        fn drop(&mut self) {
            if self.0 {
                // SAFETY: 仅在与本次 `CoInitializeEx` 成功配对时调用 `CoUninitialize`。
                unsafe { CoUninitialize() };
            }
        }
    }

    // SAFETY: 在专用后台线程中按 Win32 规范初始化 COM MTA；返回 S_OK/S_FALSE 时由 RAII 守卫释放。
    let hr = unsafe { CoInitializeEx(None, COINIT_MULTITHREADED) };
    let _guard = ComMtaGuard(hr.is_ok());
    f()
}

pub fn hide(window: &gpui::Window) {
    if let Ok(hwnd) = handle(window) {
        with_dock(|d| {
            if d.panel_hwnd == hwnd {
                d.fit = None;
                d.dragging_window = false;
                d.set_outside_watch(false);
            }
        });
        // SAFETY: GPUI 窗口存活期间使用借用句柄。
        unsafe {
            let _ = ShowWindow(hwnd, SW_HIDE);
        }
    }
}

pub fn set_outside_click_watch(enable: bool) {
    with_dock(|d| d.set_outside_watch(enable));
}

pub fn visible(window: &gpui::Window) -> bool {
    // SAFETY: 只查询借用窗口的可见性。
    handle(window).is_ok_and(|h| unsafe { IsWindowVisible(h).as_bool() })
}

fn needs_dock_refresh(event: u32, object: i32, is_foreground: impl FnOnce() -> bool) -> bool {
    event == EVENT_SYSTEM_FOREGROUND
        || (event == EVENT_OBJECT_LOCATIONCHANGE && object == 0 && is_foreground())
}

#[test]
fn dock_tracks_fullscreen_without_a_focus_change() {
    assert!(needs_dock_refresh(EVENT_SYSTEM_FOREGROUND, 0, || false));
    assert!(needs_dock_refresh(EVENT_OBJECT_LOCATIONCHANGE, 0, || true));
    assert!(!needs_dock_refresh(EVENT_OBJECT_LOCATIONCHANGE, 0, || {
        false
    }));
    assert!(!needs_dock_refresh(
        EVENT_OBJECT_LOCATIONCHANGE,
        -8,
        || unreachable!()
    ));
}

pub(crate) const fn should_remember_drawer_target(
    event: u32,
    drawer_open: bool,
    window_pid: u32,
    current_pid: u32,
) -> bool {
    event == EVENT_SYSTEM_FOREGROUND && drawer_open && window_pid != 0 && window_pid != current_pid
}

unsafe extern "system" fn foreground_changed(
    _: HWINEVENTHOOK,
    event: u32,
    hwnd: HWND,
    object: i32,
    _: i32,
    _: u32,
    _: u32,
) {
    // SAFETY: 仅比较前台窗口句柄，忽略光标、控件和非前台窗口的位置变化。
    if needs_dock_refresh(event, object, || unsafe { hwnd == GetForegroundWindow() }) {
        if event == EVENT_SYSTEM_FOREGROUND && !hwnd.0.is_null() {
            let mut pid = 0u32;
            // SAFETY: 查询前台窗口进程 ID；仅在抽屉打开且切到其他进程窗口时更新粘贴目标。
            let current_pid = unsafe {
                GetWindowThreadProcessId(hwnd, Some(&mut pid));
                GetCurrentProcessId()
            };
            if should_remember_drawer_target(event, true, pid, current_pid) {
                let paster = DOCK.with(|cell| {
                    let Ok(guard) = cell.try_borrow() else {
                        return None;
                    };
                    let d = guard.as_ref()?;
                    should_remember_drawer_target(event, d.drawer_open, pid, current_pid)
                        .then(|| d.paster.clone())
                });
                if let Some(paster) = paster {
                    paster.remember_target();
                }
            }
        }
        refresh_dock();
    }
}

pub fn refresh_dock() {
    with_dock(|d| {
        let show = should_show_dock(
            d.enabled,
            d.drawer_open,
            crate::screenshot::is_busy(),
            d.hide_fullscreen && orava_platform::dock::foreground_fullscreen(),
        );
        if !show {
            d.snap_hover(false, false);
        }
        // SAFETY: 前台事件在注册线程派发，更新自有悬浮窗且不抢焦点。
        unsafe {
            if IsWindowVisible(d.hwnd).as_bool() != show {
                let _ = ShowWindow(d.hwnd, if show { SW_SHOWNOACTIVATE } else { SW_HIDE });
            }
        }
    });
}

pub(crate) fn should_show_dock(
    enabled: bool,
    drawer_open: bool,
    screenshot_busy: bool,
    hidden_for_fullscreen: bool,
) -> bool {
    enabled && !drawer_open && !screenshot_busy && !hidden_for_fullscreen
}

pub fn set_drawer_open(open: bool) {
    with_dock(|d| {
        d.drawer_open = open;
        if !open {
            d.dragging_window = false;
        }
    });
    refresh_dock();
}

pub fn is_dragging_window() -> bool {
    let mut dragging = false;
    with_dock(|d| dragging = d.dragging_window);
    dragging
}

/// 异步触发当前窗口的原生 Windows 拖动（通过 PostMessage 避免重入 GPUI 绘制借用，覆盖主面板、抽屉与设置窗）。
pub fn start_window_drag(window: &gpui::Window) {
    let Ok(hwnd) = handle(window) else { return };
    with_dock(|d| {
        if d.panel_hwnd == hwnd {
            d.dragging_window = true;
        }
    });
    // SAFETY: 投递本进程自定义消息到自有窗口消息队列，不阻塞当前回调。
    unsafe {
        let _ = PostMessageW(Some(hwnd), START_DRAG, WPARAM(0), LPARAM(0));
    }
}

pub fn set_dock_enabled(enabled: bool) {
    with_dock(|d| d.enabled = enabled);
    refresh_dock();
}

pub fn dock_visible() -> bool {
    let mut shown = false;
    // SAFETY: 仅查询当前线程拥有的分层窗。
    with_dock(|d| shown = unsafe { IsWindowVisible(d.hwnd).as_bool() });
    shown
}

pub fn set_dock_hide_fullscreen(hide: bool) {
    with_dock(|d| {
        d.hide_fullscreen = hide;
    });
    refresh_dock();
}

pub fn set_dock_style(style: EdgeDockStyle) {
    with_dock(|d| {
        if d.style == style {
            return;
        }
        d.style = style;
        let next_base = match style {
            EdgeDockStyle::Squirrel => bitmap::pixels(MASCOT, d.size).ok(),
            EdgeDockStyle::Minimal => Some(bitmap::minimal_edge_pixels(d.size, d.edge, d.dark)),
        };
        if let Some(pixels) = next_base {
            d.base = pixels;
            d.paint();
        }
    });
}

pub fn set_dock_edge(edge: EdgeDockEdge) {
    with_dock(|d| {
        d.edge = edge;
        d.docked = true;
        if d.style == EdgeDockStyle::Minimal {
            d.base = bitmap::minimal_edge_pixels(d.size, d.edge, d.dark);
        }
        d.paint();
        let mut r = RECT::default();
        // SAFETY: 贴边吸附仅读取并移动自有分层窗。
        unsafe {
            if GetWindowRect(d.hwnd, &mut r).is_err() {
                return;
            }
            let center = POINT {
                x: (r.left + r.right) / 2,
                y: (r.top + r.bottom) / 2,
            };
            let (area, _) = screen(center);
            let x = match edge {
                EdgeDockEdge::Left => area.left,
                EdgeDockEdge::Right => area.right - d.size,
            };
            let y = r.top.clamp(area.top, (area.bottom - d.size).max(area.top));
            let _ = SetWindowPos(
                d.hwnd,
                None,
                x,
                y,
                0,
                0,
                SWP_NOZORDER | SWP_NOSIZE | SWP_NOACTIVATE,
            );
        }
    });
}

pub fn set_dock_size(logical: i32) {
    let logical = logical.clamp(40, 96);
    with_dock(|d| {
        let size = (logical as f32 * d.scale).round() as i32;
        if size == d.size {
            return;
        }
        let pixels = match d.style {
            EdgeDockStyle::Squirrel => {
                let Ok(p) = bitmap::pixels(MASCOT, size) else {
                    return;
                };
                p
            }
            EdgeDockStyle::Minimal => bitmap::minimal_edge_pixels(size, d.edge, d.dark),
        };
        let mut r = RECT::default();
        // SAFETY: 仅调整自有分层窗的位置，UpdateLayeredWindow 负责同步位图和客户区尺寸。
        unsafe {
            if GetWindowRect(d.hwnd, &mut r).is_err() {
                return;
            }
            let center = POINT {
                x: (r.left + r.right) / 2,
                y: (r.top + r.bottom) / 2,
            };
            let (area, _) = screen(center);
            let x = if d.docked {
                match d.edge {
                    EdgeDockEdge::Left => area.left,
                    EdgeDockEdge::Right => area.right - size,
                }
            } else if r.right == area.right {
                d.docked = true;
                d.edge = EdgeDockEdge::Right;
                area.right - size
            } else if r.left == area.left {
                d.docked = true;
                d.edge = EdgeDockEdge::Left;
                area.left
            } else {
                center.x - size / 2
            };
            let y = (center.y - size / 2).clamp(area.top, (area.bottom - size).max(area.top));
            d.size = size;
            d.base = pixels;
            d.paint();
            let _ = SetWindowPos(
                d.hwnd,
                None,
                x.clamp(area.left, (area.right - size).max(area.left)),
                y,
                0,
                0,
                SWP_NOZORDER | SWP_NOSIZE | SWP_NOACTIVATE,
            );
        }
    });
}

pub fn dark(value: bool) {
    with_dock(|d| {
        d.dark = value;
        if d.style == EdgeDockStyle::Minimal {
            d.base = bitmap::minimal_edge_pixels(d.size, d.edge, value);
        }
        d.paint()
    })
}

#[derive(Clone, Copy)]
pub struct Anchor {
    area: RECT,
    at: RECT,
    scale: f32,
    pub compact: bool,
}
impl Anchor {
    pub fn new(view: View) -> Self {
        let pt = cursor();
        let mut at = RECT {
            left: pt.x,
            top: pt.y,
            right: pt.x,
            bottom: pt.y,
        };
        if matches!(view, View::Drawer | View::Menu) {
            with_dock(|d| {
                // SAFETY: 输出指向栈上 RECT。
                unsafe {
                    let _ = GetWindowRect(d.hwnd, &mut at);
                }
            });
        }
        let (area, scale) = screen(POINT {
            x: (at.left + at.right) / 2,
            y: (at.top + at.bottom) / 2,
        });
        Self {
            area,
            at,
            scale,
            compact: (area.bottom - area.top) as f32 / scale < 800.
                || (area.right - area.left) as f32 / scale <= 924.,
        }
    }
    pub fn limit(self, width: f32) -> f32 {
        width.min(
            (self.area.right - self.area.left) as f32 / self.scale - 2. * theme::SHELL_SHADOW_INSET,
        )
    }
    pub fn fit(
        self,
        window: &gpui::Window,
        view: View,
        layout: PanelLayout,
        density: DensityMode,
        width: f32,
        show: bool,
    ) {
        let Ok(hwnd) = handle(window) else { return };
        let Self {
            area: a,
            scale: s,
            at,
            compact,
        } = self;
        let px = |x: f32| (x * s).round() as i32;
        let work_w_logical = (a.right - a.left) as f32 / s;
        let work_h_logical = (a.bottom - a.top) as f32 / s;
        let shell_inset = px(theme::SHELL_SHADOW_INSET);
        let menu_inset = px(theme::MENU_SHADOW_INSET);
        let (x, y, w, h) = match view {
            View::Panel => match layout {
                PanelLayout::BottomCards => {
                    let h =
                        px(theme::height_for(density, compact) + 2. * theme::SHELL_SHADOW_INSET)
                            .min((a.bottom - a.top).max(1));
                    let w = (a.right - a.left).max(1);
                    (a.left, a.bottom - h, w, h)
                }
                PanelLayout::CenteredList => {
                    let list_w = theme::LIST_WINDOW_WIDTH.min((work_w_logical - 24.).max(320.));
                    let list_h = 580.0_f32.min((work_h_logical * 0.72).max(360.));
                    let w =
                        px(list_w + 2. * theme::SHELL_SHADOW_INSET).min((a.right - a.left).max(1));
                    let h =
                        px(list_h + 2. * theme::SHELL_SHADOW_INSET).min((a.bottom - a.top).max(1));
                    ((a.left + a.right - w) / 2, (a.top + a.bottom - h) / 2, w, h)
                }
            },
            View::Drawer => {
                let w = px(384. + 2. * theme::SHELL_SHADOW_INSET).min((a.right - a.left).max(1));
                let h = px(510. + 2. * theme::SHELL_SHADOW_INSET).min((a.bottom - a.top).max(1));
                let vx = if at.right + px(8.) + (w - 2 * shell_inset) <= a.right {
                    at.right + px(8.) - shell_inset
                } else {
                    at.left - (w - shell_inset) - px(8.)
                };
                let x = vx.clamp(a.left, (a.right - w).max(a.left));
                let y = ((at.top + at.bottom - h) / 2).clamp(a.top, (a.bottom - h).max(a.top));
                (x, y, w, h)
            }
            View::Menu | View::Tray => {
                let extra_rows = if view == View::Tray {
                    tray_recording_extra_rows(
                        crate::recording_overlay::is_active(),
                        crate::recording_overlay::is_recording(),
                    ) + tray_scroll_extra_rows(crate::scroll_overlay::is_active())
                } else {
                    0
                };
                let base_h = menu_window_base_height(view, extra_rows);
                let w = px(252. + 2. * theme::MENU_SHADOW_INSET).min((a.right - a.left).max(1));
                let h = px(base_h + 2. * theme::MENU_SHADOW_INSET).min((a.bottom - a.top).max(1));
                let vx = if at.right + px(8.) + (w - 2 * menu_inset) <= a.right {
                    at.right + px(8.) - menu_inset
                } else {
                    at.left - (w - menu_inset) - px(8.)
                };
                let x = vx.clamp(a.left, (a.right - w).max(a.left));
                let y = ((at.top + at.bottom - h) / 2).clamp(a.top, (a.bottom - h).max(a.top));
                (x, y, w, h)
            }
        };
        let _ = width;
        with_dock(|d| {
            d.fit = Some((
                RECT {
                    left: x,
                    top: y,
                    right: x + w,
                    bottom: y + h,
                },
                show || d.fit.is_some_and(|f| f.1),
            ))
        });
        // SAFETY: 延后到消息循环调整尺寸，避免重入 GPUI 的更新。
        unsafe {
            let _ = PostMessageW(Some(hwnd), FIT, WPARAM(0), LPARAM(0));
        }
    }
}

/// 纯几何命中测试：判断光标是否落在设置窗口的 8 条缩放边缘/角上（覆盖透明阴影边距 + 内部 6px 抓取带）。
pub(crate) fn settings_resize_hit_test(x: i32, y: i32, rect: RECT, edge: i32) -> Option<u32> {
    let left = x < rect.left + edge;
    let right = x >= rect.right - edge;
    let top = y < rect.top + edge;
    let bottom = y >= rect.bottom - edge;
    match (left, right, top, bottom) {
        (true, _, true, _) => Some(HTTOPLEFT),
        (_, true, true, _) => Some(HTTOPRIGHT),
        (true, _, _, true) => Some(HTBOTTOMLEFT),
        (_, true, _, true) => Some(HTBOTTOMRIGHT),
        (true, _, _, _) => Some(HTLEFT),
        (_, true, _, _) => Some(HTRIGHT),
        (_, _, true, _) => Some(HTTOP),
        (_, _, _, true) => Some(HTBOTTOM),
        _ => None,
    }
}

/// 纯几何命中测试：判断光标是否落在设置窗口顶部标题栏可拖动区域（排除右侧 3 个窗口控制按钮及弹窗遮罩）。
pub(crate) fn settings_titlebar_hit_test(
    x: i32,
    y: i32,
    rect: RECT,
    inset: i32,
    title_h: i32,
    caption_buttons_w: i32,
    modal_open: bool,
) -> Option<u32> {
    if modal_open {
        return None;
    }
    let inner_left = rect.left + inset;
    let inner_top = rect.top + inset;
    let inner_right = rect.right - inset;
    let drag_right = (inner_right - caption_buttons_w).max(inner_left);
    if x >= inner_left && x < drag_right && y >= inner_top && y < inner_top + title_h {
        Some(HTCAPTION)
    } else {
        None
    }
}

/// 抽屉拖动结束后，根据抽屉可见外壳坐标计算悬浮红松鼠的新停靠坐标、贴边方向与是否处于贴边半藏态。
pub(crate) fn dock_pos_for_drawer_rect(
    visual: RECT,
    area: RECT,
    dock_size: i32,
    scale: f32,
    current_edge: EdgeDockEdge,
) -> (i32, i32, EdgeDockEdge, bool) {
    let snap = (orava_platform::dock::EDGE_SNAP_DISTANCE_LOGICAL_PX * scale as f64).round() as i32;
    let max_x = (area.right - dock_size).max(area.left);
    let max_y = (area.bottom - dock_size).max(area.top);
    let (x, edge, docked) = if visual.left <= area.left + snap {
        (area.left, EdgeDockEdge::Left, true)
    } else if visual.right >= area.right - snap {
        (max_x, EdgeDockEdge::Right, true)
    } else {
        let edge = if (visual.left + visual.right) / 2 >= (area.left + area.right) / 2 {
            EdgeDockEdge::Right
        } else {
            current_edge
        };
        (visual.left.clamp(area.left, max_x), edge, false)
    };
    let y = visual.top.clamp(area.top, max_y);
    (x, y, edge, docked)
}

unsafe extern "system" fn settings_wndproc(
    hwnd: HWND,
    msg: u32,
    wp: WPARAM,
    lp: LPARAM,
    id: usize,
    _: usize,
) -> LRESULT {
    // SAFETY: 仅处理自有设置窗的无边框客户区计算、最小尺寸限制与 8 边缩放命中。
    unsafe {
        match msg {
            WM_NCCALCSIZE => {
                if wp.0 != 0 && IsZoomed(hwnd).as_bool() {
                    let params = &mut *(lp.0 as *mut NCCALCSIZE_PARAMS);
                    let monitor = MonitorFromWindow(hwnd, MONITOR_DEFAULTTONEAREST);
                    let mut info = MONITORINFO {
                        cbSize: std::mem::size_of::<MONITORINFO>() as _,
                        ..Default::default()
                    };
                    if GetMonitorInfoW(monitor, &mut info).as_bool() {
                        params.rgrc[0] = info.rcWork;
                    }
                }
                return LRESULT(0);
            }
            WM_GETMINMAXINFO => {
                let dpi = GetDpiForWindow(hwnd).max(96) as f32;
                let scale = dpi / 96.0;
                let pad = 2.0 * theme::SETTINGS_SHADOW_INSET;
                let info = &mut *(lp.0 as *mut MINMAXINFO);
                info.ptMinTrackSize.x = ((theme::SETTINGS_MIN_W + pad) * scale).round() as i32;
                info.ptMinTrackSize.y = ((theme::SETTINGS_MIN_H + pad) * scale).round() as i32;
                return LRESULT(0);
            }
            WM_NCHITTEST => {
                let mut rect = RECT::default();
                if GetWindowRect(hwnd, &mut rect).is_ok() {
                    let x = (lp.0 & 0xFFFF) as i16 as i32;
                    let y = ((lp.0 >> 16) & 0xFFFF) as i16 as i32;
                    let dpi = GetDpiForWindow(hwnd).max(96) as f32;
                    let scale = dpi / 96.0;
                    let zoomed = IsZoomed(hwnd).as_bool();
                    if !zoomed {
                        let edge = ((theme::SETTINGS_SHADOW_INSET + 6.0) * scale).round() as i32;
                        if let Some(code) = settings_resize_hit_test(x, y, rect, edge) {
                            return LRESULT(code as isize);
                        }
                    }
                    let inset = if zoomed {
                        0
                    } else {
                        (theme::SETTINGS_SHADOW_INSET * scale).round() as i32
                    };
                    let title_h = (theme::SETTINGS_TITLE_H * scale).round() as i32;
                    let caption_w = (theme::SETTINGS_CAPTION_W * 3.0 * scale).round() as i32;
                    let modal_open = SETTINGS_MODAL_OPEN.with(std::cell::Cell::get);
                    if let Some(code) = settings_titlebar_hit_test(
                        x, y, rect, inset, title_h, caption_w, modal_open,
                    ) {
                        return LRESULT(code as isize);
                    }
                }
            }
            START_DRAG => {
                if (GetAsyncKeyState(VK_LBUTTON.0 as i32) as u16 & 0x8000) != 0 {
                    let _ = ReleaseCapture();
                    let _ = DefWindowProcW(
                        hwnd,
                        WM_SYSCOMMAND,
                        WPARAM((SC_MOVE as usize) | 0x0002),
                        LPARAM(0),
                    );
                }
                return LRESULT(0);
            }
            WM_NCDESTROY => {
                destroy_owned_window_icons(hwnd);
                let _ = RemoveWindowSubclass(hwnd, Some(settings_wndproc), id);
            }
            _ => {}
        }
        DefSubclassProc(hwnd, msg, wp, lp)
    }
}

unsafe extern "system" fn messages(
    hwnd: HWND,
    msg: u32,
    wp: WPARAM,
    lp: LPARAM,
    id: usize,
    _: usize,
) -> LRESULT {
    // SAFETY: 系统在窗口所属线程回调，仅操作本进程自有窗口句柄。
    unsafe {
        let activate_msg = activate_window_message(crate::is_dev_build());
        if activate_msg != 0 && msg == activate_msg {
            let _ = AllowSetForegroundWindow(GetCurrentProcessId());
            with_dock(|d| {
                let _ = d.events.send(Event::Show(View::Panel));
            });
            return LRESULT(0);
        }
        match msg {
            WM_SETTINGCHANGE | WM_THEMECHANGED => with_dock(|d| {
                let _ = d.events.send(Event::SystemThemeChanged);
            }),
            WM_KEYDOWN => PIN_KEY.set(false),
            WM_CHAR if matches!(wp.0, 80 | 112) && PIN_KEY.replace(false) => return LRESULT(0),
            WM_NCCALCSIZE => return LRESULT(0),
            WM_ENTERSIZEMOVE => {
                with_dock(|d| {
                    d.dragging_window = true;
                });
            }
            WM_EXITSIZEMOVE => {
                with_dock(|d| {
                    d.dragging_window = false;
                    if should_sync_dock_after_drag(d.drawer_open) {
                        d.sync_dock_to_drawer_hwnd();
                    }
                });
            }
            START_DRAG => {
                if (GetAsyncKeyState(VK_LBUTTON.0 as i32) as u16 & 0x8000) != 0 {
                    let _ = ReleaseCapture();
                    let _ = DefWindowProcW(
                        hwnd,
                        WM_SYSCOMMAND,
                        WPARAM((SC_MOVE as usize) | 0x0002),
                        LPARAM(0),
                    );
                }
                with_dock(|d| {
                    d.dragging_window = false;
                    if should_sync_dock_after_drag(d.drawer_open) {
                        d.sync_dock_to_drawer_hwnd();
                    }
                });
                return LRESULT(0);
            }
            DISMISS_OUTSIDE => {
                with_dock(|d| {
                    if !d.dragging_window && !crate::screenshot::is_capture_busy() {
                        let _ = d.events.send(Event::DismissOutside);
                    }
                });
                return LRESULT(0);
            }
            FIT => {
                if crate::screenshot::is_capture_busy() {
                    with_dock(|d| d.fit = None);
                    return LRESULT(0);
                }
                let mut fit = None;
                with_dock(|d| fit = d.fit.take());
                if let Some((r, show)) = fit {
                    let (w, h) = (r.right - r.left, r.bottom - r.top);
                    orava_platform::set_borderless_bounds(hwnd.0 as isize, r.left, r.top, w, h);
                    if show {
                        with_dock(|d| d.set_outside_watch(true));
                        bring_hwnd_to_foreground(hwnd);
                    }
                }
                return LRESULT(0);
            }
            WM_HOTKEY => {
                let _ = AllowSetForegroundWindow(GetCurrentProcessId());
                with_dock(|d| {
                    if wp.0 == d.panel_hotkey.0 as usize && d.panel_hotkey.1.is_some() {
                        let _ = d.events.send(Event::Toggle);
                    } else if wp.0 == d.screenshot_hotkey.0 as usize
                        && d.screenshot_hotkey.1.is_some()
                    {
                        let _ = d.events.send(Event::ScreenshotHotkey);
                    } else if wp.0 == d.color_picker_hotkey.0 as usize
                        && d.color_picker_hotkey.1.is_some()
                    {
                        let _ = d.events.send(Event::ColorPickerHotkey);
                    }
                });
                return LRESULT(0);
            }
            TRAY => {
                let _ = AllowSetForegroundWindow(GetCurrentProcessId());
                with_dock(|d| match lp.0 as u32 {
                    WM_LBUTTONUP => {
                        let _ = d.events.send(Event::Show(View::Panel));
                    }
                    WM_RBUTTONUP => {
                        entering_tray();
                        let _ = d.events.send(Event::Show(View::Tray));
                    }
                    _ => {}
                });
                return LRESULT(0);
            }
            WM_NCDESTROY => {
                let _ = RemoveWindowSubclass(hwnd, Some(messages), id);
                cleanup(hwnd);
            }
            _ => {}
        }
        DefSubclassProc(hwnd, msg, wp, lp)
    }
}

fn cleanup(panel: HWND) {
    destroy_owned_window_icons(panel);
    if let Some(d) = DOCK.with(|d| d.take()) {
        // SAFETY: 先移出线程局部状态，确保每个自有句柄和钩子只销毁一次。
        unsafe {
            if !d.outside_hook.is_invalid() {
                let _ = UnhookWindowsHookEx(d.outside_hook);
            }
            for hook in d.dock_hooks {
                if !hook.is_invalid() {
                    let _ = UnhookWinEvent(hook);
                }
            }
            for (id, key) in [d.panel_hotkey, d.screenshot_hotkey, d.color_picker_hotkey] {
                if key.is_some() {
                    let _ = UnregisterHotKey(Some(panel), id);
                }
            }
            if d.hover_timer_active {
                let _ = KillTimer(Some(d.hwnd), DOCK_ANIM_TIMER_ID);
            }
            let _ = Shell_NotifyIconW(NIM_DELETE, &tray(panel, d.icon));
            let _ = DestroyIcon(d.icon);
            let _ = DestroyWindow(d.hwnd);
        }
    }
}

unsafe extern "system" fn outside_mouse_hook(code: i32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    // SAFETY: 仅在 HC_ACTION 且按下鼠标按键时读取只读 MSLLHOOKSTRUCT，绝不阻塞、不吞点击，始终转发 CallNextHookEx。
    unsafe {
        if code == HC_ACTION as i32 && is_outside_dismiss_button(wp.0 as u32) && lp.0 != 0 {
            let pt = (*(lp.0 as *const MSLLHOOKSTRUCT)).pt;
            let snapshot = DOCK.with(|cell| {
                let Ok(guard) = cell.try_borrow() else {
                    return None;
                };
                let d = guard.as_ref()?;
                Some((
                    d.panel_hwnd,
                    d.hwnd,
                    d.dragging_window,
                    d.outside_opened_at.map(|t| t.elapsed().as_millis() as u64),
                ))
            });
            if let Some((panel_hwnd, dock_hwnd, dragging_window, elapsed_ms)) = snapshot {
                let _dpi = PhysicalDpiGuard::enter();
                let visible = IsWindowVisible(panel_hwnd).as_bool();
                let mut panel_rect = RECT::default();
                if visible && GetWindowRect(panel_hwnd, &mut panel_rect).is_ok() {
                    let dock_rect = if IsWindowVisible(dock_hwnd).as_bool() {
                        let mut r = RECT::default();
                        GetWindowRect(dock_hwnd, &mut r).ok().map(|()| r)
                    } else {
                        None
                    };
                    if should_dismiss_for_outside_click(
                        pt,
                        panel_rect,
                        dock_rect,
                        visible,
                        dragging_window,
                        crate::screenshot::is_capture_busy(),
                        elapsed_ms,
                    ) {
                        let _ =
                            PostMessageW(Some(panel_hwnd), DISMISS_OUTSIDE, WPARAM(0), LPARAM(0));
                    }
                }
            }
        }
        CallNextHookEx(None, code, wp, lp)
    }
}

pub fn quit(window: &gpui::Window) {
    if let Ok(panel) = handle(window) {
        cleanup(panel)
    }
}

fn hit(msg: u32) -> Option<isize> {
    match msg {
        WM_NCHITTEST => Some(HTCLIENT as _),
        WM_MOUSEACTIVATE => Some(MA_NOACTIVATE as _),
        WM_RBUTTONDOWN => Some(0),
        WM_SETCURSOR => Some(1),
        _ => None,
    }
}

unsafe extern "system" fn squirrel(
    hwnd: HWND,
    msg: u32,
    wp: WPARAM,
    lp: LPARAM,
    _: usize,
    _: usize,
) -> LRESULT {
    // SAFETY: 手形光标由系统所有，未处理消息按原参数转发。
    unsafe {
        if let Some(result) = hit(msg) {
            if msg == WM_SETCURSOR
                && let Ok(hand) = LoadCursorW(None, IDC_HAND)
            {
                SetCursor(Some(hand));
            }
            return LRESULT(result);
        }
        if msg == WM_TIMER && wp.0 == DOCK_ANIM_TIMER_ID {
            with_dock(|d| d.tick_hover_anim());
            return LRESULT(0);
        }
        if matches!(
            msg,
            WM_LBUTTONDOWN
                | WM_LBUTTONUP
                | WM_MOUSEMOVE
                | WM_MOUSELEAVE
                | WM_RBUTTONUP
                | WM_CAPTURECHANGED
        ) {
            with_dock(|d| d.mouse(msg));
            return LRESULT(0);
        }
        DefSubclassProc(hwnd, msg, wp, lp)
    }
}

impl Dock {
    fn set_outside_watch(&mut self, enable: bool) {
        if enable {
            self.outside_opened_at = Some(std::time::Instant::now());
        } else {
            self.outside_opened_at = None;
        }
        match outside_hook_transition(!self.outside_hook.is_invalid(), enable) {
            HookTransition::Install => {
                // SAFETY: 仅在悬浮窗可见期间安装轻量低级鼠标钩子，隐藏/退出时立刻卸载。
                match unsafe { SetWindowsHookExW(WH_MOUSE_LL, Some(outside_mouse_hook), None, 0) } {
                    Ok(hook) => self.outside_hook = hook,
                    Err(err) => tracing::warn!(?err, "outside-click mouse hook unavailable"),
                }
            }
            HookTransition::Uninstall => {
                let hook = std::mem::take(&mut self.outside_hook);
                if !hook.is_invalid() {
                    // SAFETY: 卸载本线程此前安装的 WH_MOUSE_LL 钩子。
                    unsafe {
                        let _ = UnhookWindowsHookEx(hook);
                    }
                }
            }
            HookTransition::Noop => {}
        }
    }

    fn sync_dock_to_drawer_hwnd(&mut self) {
        let mut rect = RECT::default();
        // SAFETY: 读取自有抽屉窗口当前屏幕坐标并同步更新隐藏中的红松鼠停靠坐标。
        unsafe {
            if GetWindowRect(self.panel_hwnd, &mut rect).is_err() {
                return;
            }
            let center = POINT {
                x: (rect.left + rect.right) / 2,
                y: (rect.top + rect.bottom) / 2,
            };
            let (area, scale) = screen(center);
            let inset = (theme::SHELL_SHADOW_INSET * scale).round() as i32;
            let visual = RECT {
                left: rect.left + inset,
                top: rect.top + inset,
                right: (rect.right - inset).max(rect.left + inset + 1),
                bottom: (rect.bottom - inset).max(rect.top + inset + 1),
            };
            let (x, y, new_edge, new_docked) =
                dock_pos_for_drawer_rect(visual, area, self.size, scale, self.edge);
            let visual_changed = new_edge != self.edge || new_docked != self.docked;
            self.edge = new_edge;
            self.docked = new_docked;
            if visual_changed {
                if self.style == EdgeDockStyle::Minimal {
                    self.base = bitmap::minimal_edge_pixels(self.size, self.edge, self.dark);
                }
                self.paint();
            }
            let _ = SetWindowPos(
                self.hwnd,
                None,
                x,
                y,
                0,
                0,
                SWP_NOSIZE | SWP_NOZORDER | SWP_NOACTIVATE,
            );
        }
    }

    fn paint(&self) {
        let mut frame = match self.style {
            EdgeDockStyle::Squirrel => bitmap::compose_squirrel_frame(
                &self.base,
                self.size,
                self.edge,
                self.docked,
                self.hover_progress,
            ),
            EdgeDockStyle::Minimal => self.base.clone(),
        };
        if self.hover_progress > 0.02 {
            let (cx, cy) = bitmap::close_badge_center(
                self.size,
                self.scale,
                self.style,
                self.edge,
                self.docked,
            );
            bitmap::badge_with_opacity(
                &mut frame,
                self.size,
                self.scale,
                self.dark,
                self.close,
                cx,
                cy,
                self.hover_progress,
            );
        }
        if bitmap::draw(self.hwnd, self.size, &frame).is_err() {
            eprintln!("Dock render failed")
        }
    }

    fn stop_hover_timer(&mut self) {
        if self.hover_timer_active {
            self.hover_timer_active = false;
            self.hover_started = None;
            // SAFETY: 仅销毁本线程自有悬浮窗上此前创建的动画定时器。
            unsafe {
                let _ = KillTimer(Some(self.hwnd), DOCK_ANIM_TIMER_ID);
            }
        }
    }

    fn snap_hover(&mut self, hover: bool, close: bool) {
        self.stop_hover_timer();
        let target = if hover { 1.0 } else { 0.0 };
        let changed = self.hover != hover
            || self.close != close
            || (self.hover_progress - target).abs() > 1e-4;
        self.hover = hover;
        self.close = close;
        self.hover_from = target;
        self.hover_target = target;
        self.hover_progress = target;
        if changed {
            self.paint();
        }
    }

    fn tick_hover_anim(&mut self) {
        let Some(started) = self.hover_started else {
            self.stop_hover_timer();
            return;
        };
        let elapsed_ms = started.elapsed().as_secs_f32() * 1000.0;
        let raw_t = (elapsed_ms / crate::motion::DURATION_BASE_MS).clamp(0.0, 1.0);
        let eased = crate::motion::ease_standard(raw_t);
        self.hover_progress = self.hover_from + (self.hover_target - self.hover_from) * eased;
        if raw_t >= 1.0 {
            self.hover_progress = self.hover_target;
            self.stop_hover_timer();
        }
        self.paint();
    }

    fn hover(&mut self, hover: bool, close: bool) {
        if prefers_reduced_motion() {
            self.snap_hover(hover, close);
            return;
        }
        let target = if hover { 1.0 } else { 0.0 };
        if self.hover != hover {
            self.hover = hover;
            self.close = close;
            self.hover_from = self.hover_progress;
            self.hover_target = target;
            self.hover_started = Some(std::time::Instant::now());
            if !self.hover_timer_active {
                // SAFETY: 挂在自有红松鼠分层窗上的轻量 16ms 动画定时器，到达目标、隐藏、拖动或销毁时立即 KillTimer。
                let id = unsafe { SetTimer(Some(self.hwnd), DOCK_ANIM_TIMER_ID, 16, None) };
                if id != 0 {
                    self.hover_timer_active = true;
                } else {
                    self.snap_hover(hover, close);
                    return;
                }
            }
            self.paint();
        } else if self.close != close {
            self.close = close;
            self.paint();
        }
    }
    fn mouse(&mut self, msg: u32) {
        let pt = cursor();
        let mut rect = RECT::default();
        // SAFETY: 仅在分层窗口的事件线程跟踪鼠标，坐标和句柄按值传入。
        unsafe {
            let _ = GetWindowRect(self.hwnd, &mut rect);
            let close = bitmap::hit_close_badge(
                (pt.x - rect.left) as f32,
                (pt.y - rect.top) as f32,
                self.size,
                self.scale,
                self.style,
                self.edge,
                self.docked,
            );
            match msg {
                WM_MOUSEMOVE => {
                    if let Some((start, r)) = self.drag {
                        let (dx, dy) = (pt.x - start.x, pt.y - start.y);
                        if self.moved || dx.abs().max(dy.abs()) > 3 {
                            self.moved = true;
                            self.snap_hover(false, false);
                            let (a, s) = screen(pt);
                            let mut x = r.left + dx;
                            let y = (r.top + dy).clamp(a.top, (a.bottom - self.size).max(a.top));
                            let distance = (orava_platform::dock::EDGE_SNAP_DISTANCE_LOGICAL_PX
                                * s as f64)
                                .round() as i32;
                            let prev_edge = self.edge;
                            let prev_docked = self.docked;
                            if x <= a.left + distance {
                                x = a.left;
                                self.edge = EdgeDockEdge::Left;
                                self.docked = true;
                            } else if x + self.size >= a.right - distance {
                                x = a.right - self.size;
                                self.edge = EdgeDockEdge::Right;
                                self.docked = true;
                            } else {
                                self.docked = false;
                            }
                            if self.edge != prev_edge || self.docked != prev_docked {
                                if self.style == EdgeDockStyle::Minimal && self.edge != prev_edge {
                                    self.base = bitmap::minimal_edge_pixels(
                                        self.size, self.edge, self.dark,
                                    );
                                }
                                self.paint();
                            }
                            let _ = SetWindowPos(
                                self.hwnd,
                                None,
                                x,
                                y,
                                0,
                                0,
                                SWP_NOSIZE | SWP_NOACTIVATE | SWP_NOZORDER,
                            );
                        }
                    } else {
                        if !self.hover {
                            let _ = TrackMouseEvent(&mut TRACKMOUSEEVENT {
                                cbSize: std::mem::size_of::<TRACKMOUSEEVENT>() as _,
                                dwFlags: TME_LEAVE,
                                hwndTrack: self.hwnd,
                                ..Default::default()
                            });
                        }
                        self.hover(true, close);
                    }
                }
                WM_MOUSELEAVE => self.hover(false, false),
                WM_LBUTTONDOWN => {
                    self.moved = false;
                    self.drag = Some((pt, rect));
                    SetCapture(self.hwnd);
                }
                WM_CAPTURECHANGED => self.drag = None,
                WM_LBUTTONUP => {
                    if self.drag.take().is_some() && !self.moved {
                        if self.close && close {
                            self.snap_hover(false, false);
                            self.enabled = false;
                            let _ = ShowWindow(self.hwnd, SW_HIDE);
                            let _ = self.events.send(Event::DockHidden);
                        } else {
                            self.snap_hover(false, false);
                            self.drawer_open = true;
                            let _ = AllowSetForegroundWindow(GetCurrentProcessId());
                            let _ = ShowWindow(self.hwnd, SW_HIDE);
                            let _ = self.events.send(Event::Show(View::Drawer));
                        }
                    }
                    let _ = ReleaseCapture();
                }
                WM_RBUTTONUP => {
                    let _ = AllowSetForegroundWindow(GetCurrentProcessId());
                    entering_tray();
                    let _ = self.events.send(Event::Show(View::Menu));
                }
                _ => {}
            }
        }
    }
}

struct PhysicalDpiGuard(DPI_AWARENESS_CONTEXT);

impl PhysicalDpiGuard {
    fn enter() -> Option<Self> {
        // SAFETY: 线程局部 DPI 感知切换，Drop 恢复原值。
        let prev =
            unsafe { SetThreadDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2) };
        (!prev.0.is_null()).then_some(Self(prev))
    }
}

impl Drop for PhysicalDpiGuard {
    fn drop(&mut self) {
        // SAFETY: 恢复同一线程此前返回的 DPI 感知上下文。
        unsafe {
            SetThreadDpiAwarenessContext(self.0);
        }
    }
}

pub fn panel_hwnd() -> isize {
    let mut raw = 0isize;
    with_dock(|d| raw = d.panel_hwnd.0 as isize);
    raw
}

pub fn hide_hwnd(raw: isize) {
    if raw == 0 {
        return;
    }
    with_dock(|d| {
        if d.panel_hwnd.0 as isize == raw {
            d.fit = None;
            d.dragging_window = false;
            d.set_outside_watch(false);
        }
    });
    // SAFETY: 仅作用于本进程的自有窗口句柄。
    unsafe {
        let _ = ShowWindow(HWND(raw as *mut _), SW_HIDE);
    }
}

pub fn show_hwnd(raw: isize) {
    if raw == 0 {
        return;
    }
    bring_hwnd_to_foreground(HWND(raw as *mut _));
}

pub fn is_hwnd_visible(raw: isize) -> bool {
    if raw == 0 {
        return false;
    }
    // SAFETY: 只读查询本进程窗口可见性。
    unsafe { IsWindowVisible(HWND(raw as *mut _)).as_bool() }
}

/// 读取当前 Shift 修饰键物理按下状态，避免全局热键（如 `Ctrl+Shift+C`）触发取色器后松开 `Ctrl` 时误触 `HEX/RGB` 切换。
pub fn is_shift_key_down() -> bool {
    // SAFETY: GetAsyncKeyState 只读查询系统虚拟键状态，无内存副作用。
    unsafe { (GetAsyncKeyState(VK_SHIFT.0 as i32) as u16 & 0x8000) != 0 }
}

pub fn cursor_physical_pos() -> (i32, i32) {
    let _dpi = PhysicalDpiGuard::enter();
    let mut pt = POINT::default();
    // SAFETY: GetPhysicalCursorPos 仅写入栈上 POINT。
    if unsafe { GetPhysicalCursorPos(&mut pt) }.is_ok() {
        (pt.x, pt.y)
    } else {
        orava_platform::dock::cursor_pos().unwrap_or_default()
    }
}

pub fn monitor_work_area_for_point(x: i32, y: i32) -> (ScreenRect, f32) {
    let _dpi = PhysicalDpiGuard::enter();
    let (rc, scale) = screen(POINT { x, y });
    let rect = ScreenRect::from_edges(rc.left, rc.top, rc.right, rc.bottom).unwrap_or(ScreenRect {
        x: 0,
        y: 0,
        width: 1920,
        height: 1080,
    });
    (rect, scale)
}

pub fn window_physical_rect(window: &gpui::Window) -> Option<ScreenRect> {
    let _dpi = PhysicalDpiGuard::enter();
    let hwnd = handle(window).ok()?;
    let mut rc = RECT::default();
    // SAFETY: 只读查询自有窗口的物理外接矩形。
    unsafe { GetWindowRect(hwnd, &mut rc) }.ok()?;
    ScreenRect::from_edges(rc.left, rc.top, rc.right, rc.bottom).ok()
}

/// 枚举当前冻结显示器上按 Z 序自前向后排列的可见窗口候选矩形。
/// `include_own_windows` 为 `true`（仅全局热键截图）时，允许纳入本进程可见的主面板/抽屉与设置窗（仍排除贴边小红松鼠、编辑覆盖窗、隐身/最小化与系统壳窗）。
pub fn enumerate_window_candidates(frame: ScreenRect, include_own_windows: bool) -> Vec<PixelRect> {
    struct EnumCtx {
        frame: ScreenRect,
        own_pid: u32,
        include_own_windows: bool,
        own_panel: Option<HWND>,
        own_settings: Option<HWND>,
        desktop: HWND,
        shell: HWND,
        out: Vec<PixelRect>,
    }

    unsafe extern "system" fn callback(hwnd: HWND, lp: LPARAM) -> BOOL {
        if lp.0 == 0 {
            return BOOL(0);
        }
        // SAFETY: 同步枚举回调期间 `EnumCtx` 位于调用栈且独占可变引用。
        let ctx = unsafe { &mut *(lp.0 as *mut EnumCtx) };
        // SAFETY: 句柄来自 EnumWindows，只查询窗口属性，输出缓冲均为按接口尺寸传入的局部变量。
        unsafe {
            if hwnd == ctx.desktop
                || hwnd == ctx.shell
                || !IsWindowVisible(hwnd).as_bool()
                || IsIconic(hwnd).as_bool()
            {
                return BOOL(1);
            }
            let mut pid = 0u32;
            let tid = GetWindowThreadProcessId(hwnd, Some(&mut pid));
            if tid == 0 || pid == 0 {
                return BOOL(1);
            }
            let is_own = pid == ctx.own_pid;
            if is_own {
                if !ctx.include_own_windows {
                    return BOOL(1);
                }
                let allowed = ctx.own_panel.is_some_and(|p| p == hwnd)
                    || ctx.own_settings.is_some_and(|s| s == hwnd);
                if !allowed {
                    return BOOL(1);
                }
            } else {
                let ex_style = GetWindowLongW(hwnd, GWL_EXSTYLE) as u32;
                if ex_style & WS_EX_NOACTIVATE.0 != 0 {
                    return BOOL(1);
                }
            }
            let mut class_buf = [0u16; 128];
            let n = GetClassNameW(hwnd, &mut class_buf);
            if n <= 0 {
                return BOOL(1);
            }
            let class = String::from_utf16_lossy(&class_buf[..n as usize]);
            if matches!(
                class.as_str(),
                "Progman"
                    | "WorkerW"
                    | "Shell_TrayWnd"
                    | "Shell_SecondaryTrayWnd"
                    | "NotifyIconOverflowWindow"
                    | "TopLevelWindowForOverflowXamlIsland"
                    | "Windows.UI.Core.CoreWindow"
                    | "#32768"
            ) {
                return BOOL(1);
            }
            let mut cloaked = 0u32;
            if DwmGetWindowAttribute(
                hwnd,
                DWMWA_CLOAKED,
                (&raw mut cloaked).cast(),
                std::mem::size_of::<u32>() as u32,
            )
            .is_ok()
                && cloaked != 0
            {
                return BOOL(1);
            }
            let mut rc = RECT::default();
            if DwmGetWindowAttribute(
                hwnd,
                DWMWA_EXTENDED_FRAME_BOUNDS,
                (&raw mut rc).cast(),
                std::mem::size_of::<RECT>() as u32,
            )
            .is_err()
                && GetWindowRect(hwnd, &mut rc).is_err()
            {
                return BOOL(1);
            }
            if let Some(local) = clip_window_bounds(rc.left, rc.top, rc.right, rc.bottom, ctx.frame)
                && !ctx.out.contains(&local)
            {
                ctx.out.push(local);
            }
        }
        BOOL(1)
    }

    let own_panel = (panel_hwnd() != 0).then(|| HWND(panel_hwnd() as *mut _));
    let own_settings = crate::settings_window::current_hwnd()
        .filter(|&h| h != 0)
        .map(|h| HWND(h as *mut _));
    let _dpi = PhysicalDpiGuard::enter();
    // SAFETY: 仅查询桌面/壳句柄与当前进程 PID，EnumWindows 同步执行完才返回。
    let mut ctx = unsafe {
        EnumCtx {
            frame,
            own_pid: GetCurrentProcessId(),
            include_own_windows,
            own_panel,
            own_settings,
            desktop: GetDesktopWindow(),
            shell: GetShellWindow(),
            out: Vec::with_capacity(24),
        }
    };
    // SAFETY: 同步回调期间 ctx 始终存活，回调独占访问且不保留地址。
    unsafe {
        let _ = EnumWindows(Some(callback), LPARAM((&raw mut ctx) as isize));
    }
    ctx.out
}

/// 准备并精确置顶对齐全屏截图覆盖窗（复用 `orava-platform` 的防闪烁覆盖窗原语）。
pub fn configure_screenshot_overlay(window: &gpui::Window, rect: ScreenRect) {
    let Ok(hwnd) = handle(window) else { return };
    let (Ok(w), Ok(h)) = (i32::try_from(rect.width), i32::try_from(rect.height)) else {
        return;
    };
    let owner = hwnd.0 as isize;
    let _ = orava_platform::prepare_screenshot_overlay(owner, rect.x, rect.y, w, h);
    let _ = orava_platform::reveal_screenshot_overlay(owner, rect.x, rect.y, w, h);
    // SAFETY: 将本进程刚创建的截图覆盖窗前置并获取键盘焦点。
    unsafe {
        let _ = ShowWindow(hwnd, SW_SHOW);
        let _ = SetForegroundWindow(hwnd);
    }
}

unsafe extern "system" fn pin_wndproc(
    hwnd: HWND,
    msg: u32,
    wp: WPARAM,
    lp: LPARAM,
    id: usize,
    _: usize,
) -> LRESULT {
    // SAFETY: 在独立消息循环帧内执行钉图尺寸变更，绝不重入 GPUI 的 App 借用。
    unsafe {
        match msg {
            WM_NCCALCSIZE => return LRESULT(0),
            PIN_FIT => {
                let pending = PIN_BOUNDS.with(|m| m.borrow_mut().remove(&(hwnd.0 as isize)));
                if let Some((rect, show_and_focus)) = pending
                    && let (Ok(w), Ok(h)) = (i32::try_from(rect.width), i32::try_from(rect.height))
                {
                    let _dpi = PhysicalDpiGuard::enter();
                    let flags = if show_and_focus {
                        SWP_FRAMECHANGED | SWP_SHOWWINDOW
                    } else {
                        SWP_NOACTIVATE | SWP_NOOWNERZORDER
                    };
                    let _ = SetWindowPos(hwnd, Some(HWND_TOPMOST), rect.x, rect.y, w, h, flags);
                    if show_and_focus {
                        bring_hwnd_to_foreground(hwnd);
                    }
                }
                return LRESULT(0);
            }
            WM_NCDESTROY => {
                PIN_BOUNDS.with(|m| {
                    m.borrow_mut().remove(&(hwnd.0 as isize));
                });
                let _ = RemoveWindowSubclass(hwnd, Some(pin_wndproc), id);
            }
            _ => {}
        }
        DefSubclassProc(hwnd, msg, wp, lp)
    }
}

fn schedule_pin_bounds_inner(hwnd: HWND, rect: ScreenRect, show_and_focus: bool) {
    let key = hwnd.0 as isize;
    PIN_BOUNDS.with(|m| {
        let mut map = m.borrow_mut();
        let prev_show = map.get(&key).is_some_and(|(_, s)| *s);
        map.insert(key, (rect, show_and_focus || prev_show));
    });
    // SAFETY: 异步投递自定义消息到自有钉图窗口消息队列，脱离 GPUI 回调借用栈。
    unsafe {
        let _ = PostMessageW(Some(hwnd), PIN_FIT, WPARAM(0), LPARAM(0));
    }
}

thread_local! {
    static TOAST_BOUNDS: RefCell<std::collections::HashMap<isize, ScreenRect>> =
        RefCell::new(std::collections::HashMap::new());
    static HOVER_BOUNDS: RefCell<std::collections::HashMap<isize, ScreenRect>> =
        RefCell::new(std::collections::HashMap::new());
    static RECORDING_FRAME_BOUNDS: RefCell<std::collections::HashMap<isize, ScreenRect>> =
        RefCell::new(std::collections::HashMap::new());
    static RECORDING_BAR_BOUNDS: RefCell<std::collections::HashMap<isize, (ScreenRect, bool)>> =
        RefCell::new(std::collections::HashMap::new());
    static RECORDING_DONE_HOVER: std::cell::Cell<isize> = const {std::cell::Cell::new(0)};
    static RECORDING_DONE_BOUNDS: RefCell<std::collections::HashMap<isize, ScreenRect>> =
        RefCell::new(std::collections::HashMap::new());
    static SCROLL_PREVIEW_BOUNDS: RefCell<std::collections::HashMap<isize, ScreenRect>> =
        RefCell::new(std::collections::HashMap::new());
    static TOOL_WINDOWS: RefCell<std::collections::HashMap<isize, ToolWindowState>> =
        RefCell::new(std::collections::HashMap::new());
}

struct ToolWindowState {
    pending_rect: Option<ScreenRect>,
    topmost: bool,
    resizable: bool,
    min_w: f32,
    min_h: f32,
}

unsafe extern "system" fn tool_wndproc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
    id: usize,
    _ref_data: usize,
) -> LRESULT {
    // SAFETY: 仅处理本进程自建独立工具浮窗（OCR 选字窗 / 大图预览窗）的无边框拖动、缩放与异步定位，绝不重入 GPUI 借用。
    unsafe {
        match msg {
            WM_NCCALCSIZE => return LRESULT(0),
            WM_GETMINMAXINFO => {
                let bounds_cfg = TOOL_WINDOWS.with(|m| {
                    m.borrow()
                        .get(&(hwnd.0 as isize))
                        .map(|s| (s.resizable, s.min_w, s.min_h))
                });
                if let Some((true, min_w, min_h)) = bounds_cfg {
                    let dpi = GetDpiForWindow(hwnd).max(96) as f32;
                    let scale = dpi / 96.0;
                    let info = &mut *(lparam.0 as *mut MINMAXINFO);
                    info.ptMinTrackSize.x = (min_w * scale).round() as i32;
                    info.ptMinTrackSize.y = (min_h * scale).round() as i32;
                    return LRESULT(0);
                }
            }
            WM_NCHITTEST => {
                let resizable = TOOL_WINDOWS.with(|m| {
                    m.borrow()
                        .get(&(hwnd.0 as isize))
                        .is_some_and(|s| s.resizable)
                });
                if resizable && !IsZoomed(hwnd).as_bool() {
                    let mut rect = RECT::default();
                    if GetWindowRect(hwnd, &mut rect).is_ok() {
                        let x = (lparam.0 & 0xFFFF) as i16 as i32;
                        let y = ((lparam.0 >> 16) & 0xFFFF) as i16 as i32;
                        let dpi = GetDpiForWindow(hwnd).max(96) as f32;
                        let scale = dpi / 96.0;
                        let edge = ((theme::SETTINGS_SHADOW_INSET + 6.0) * scale).round() as i32;
                        if let Some(code) = settings_resize_hit_test(x, y, rect, edge) {
                            return LRESULT(code as isize);
                        }
                    }
                }
            }
            START_DRAG => {
                if (GetAsyncKeyState(VK_LBUTTON.0 as i32) as u16 & 0x8000) != 0 {
                    let _ = ReleaseCapture();
                    let _ = DefWindowProcW(
                        hwnd,
                        WM_SYSCOMMAND,
                        WPARAM((SC_MOVE as usize) | 0x0002),
                        LPARAM(0),
                    );
                }
                return LRESULT(0);
            }
            TOOL_FIT => {
                let pending = TOOL_WINDOWS.with(|m| {
                    let mut map = m.borrow_mut();
                    map.get_mut(&(hwnd.0 as isize))
                        .and_then(|s| s.pending_rect.take().map(|r| (r, s.topmost)))
                });
                if let Some((rect, topmost)) = pending
                    && let (Ok(w), Ok(h)) = (i32::try_from(rect.width), i32::try_from(rect.height))
                {
                    let _dpi = PhysicalDpiGuard::enter();
                    let insert_after = if topmost { Some(HWND_TOPMOST) } else { None };
                    let _ = SetWindowPos(
                        hwnd,
                        insert_after,
                        rect.x,
                        rect.y,
                        w,
                        h,
                        SWP_FRAMECHANGED | SWP_SHOWWINDOW,
                    );
                    bring_hwnd_to_foreground(hwnd);
                }
                return LRESULT(0);
            }
            WM_NCDESTROY => {
                TOOL_WINDOWS.with(|m| {
                    m.borrow_mut().remove(&(hwnd.0 as isize));
                });
                destroy_owned_window_icons(hwnd);
                let _ = RemoveWindowSubclass(hwnd, Some(tool_wndproc), id);
            }
            _ => {}
        }
        DefSubclassProc(hwnd, msg, wparam, lparam)
    }
}

/// 配置独立透明圆角悬浮工具窗（供 OCR「识别结果」选字浮窗与「大图预览窗」复用）：
/// - 绑定 Orava 红松鼠应用图标、去除 DWM 矩形残影、支持标题栏 `start_window_drag` 拖动与可选 8 边缩放；
/// - 通过 `TOOL_FIT` 异步对齐物理像素矩形，避免在 GPUI 回调中重入 `WM_SIZE` 并兼容多屏异 DPI / 负坐标。
pub fn configure_tool_window(
    window: &gpui::Window,
    rect: ScreenRect,
    topmost: bool,
    resizable: bool,
    min_w: f32,
    min_h: f32,
) {
    let Ok(hwnd) = handle(window) else { return };
    orava_platform::disable_window_transitions(hwnd.0 as isize);
    // SAFETY: 仅设置本进程自建独立工具浮窗的样式、图标与子类，位置/尺寸由 TOOL_FIT 异步执行。
    unsafe {
        let cur_style = GetWindowLongPtrW(hwnd, GWL_STYLE);
        let strip_style = (WS_CAPTION | WS_BORDER | WS_DLGFRAME | WS_THICKFRAME).0 as isize;
        let mut add_style = (WS_POPUP | WS_SYSMENU).0 as isize;
        if resizable {
            add_style |= WS_THICKFRAME.0 as isize;
        }
        let _ = SetWindowLongPtrW(hwnd, GWL_STYLE, (cur_style & !strip_style) | add_style);

        let ex = GetWindowLongPtrW(hwnd, GWL_EXSTYLE);
        let clear = (WS_EX_NOACTIVATE
            | WS_EX_WINDOWEDGE
            | WS_EX_CLIENTEDGE
            | WS_EX_LAYERED
            | WS_EX_TOOLWINDOW
            | WS_EX_TOPMOST)
            .0 as isize;
        let mut add_ex = WS_EX_APPWINDOW.0 as isize;
        if topmost {
            add_ex |= WS_EX_TOPMOST.0 as isize;
        }
        let _ = SetWindowLongPtrW(hwnd, GWL_EXSTYLE, (ex & !clear) | add_ex);

        let _ = SetWindowSubclass(hwnd, Some(tool_wndproc), TOOL_SUBCLASS_ID, 0);
        apply_window_icons(hwnd);
        disable_dwm_frame_artifacts(hwnd);
    }
    TOOL_WINDOWS.with(|m| {
        m.borrow_mut().insert(
            hwnd.0 as isize,
            ToolWindowState {
                pending_rect: Some(rect),
                topmost,
                resizable,
                min_w,
                min_h,
            },
        );
    });
    // SAFETY: 异步投递自定义消息到自有工具窗消息队列，脱离 GPUI 回调借用栈。
    unsafe {
        let _ = PostMessageW(Some(hwnd), TOOL_FIT, WPARAM(0), LPARAM(0));
    }
}

/// 异步更新独立工具浮窗的物理像素位置与尺寸（如大图预览窗切换到另一张不同比例图片时重新居中）。
pub fn schedule_tool_window_bounds(window: &gpui::Window, rect: ScreenRect) {
    let Ok(hwnd) = handle(window) else { return };
    TOOL_WINDOWS.with(|m| {
        if let Some(state) = m.borrow_mut().get_mut(&(hwnd.0 as isize)) {
            state.pending_rect = Some(rect);
        }
    });
    // SAFETY: 异步投递自定义消息到自有工具窗消息队列，脱离 GPUI 回调借用栈。
    unsafe {
        let _ = PostMessageW(Some(hwnd), TOOL_FIT, WPARAM(0), LPARAM(0));
    }
}

unsafe extern "system" fn toast_wndproc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
    _uid: usize,
    _ref_data: usize,
) -> LRESULT {
    // SAFETY: 仅处理本进程自建轻提示窗口的穿透命中、防激活与异步物理定位，不借用任何 GPUI 状态。
    unsafe {
        match msg {
            WM_NCCALCSIZE => return LRESULT(0),
            WM_NCHITTEST => return LRESULT(HTTRANSPARENT as isize),
            WM_MOUSEACTIVATE => return LRESULT(MA_NOACTIVATE as isize),
            TOAST_FIT => {
                let pending = TOAST_BOUNDS.with(|m| m.borrow_mut().remove(&(hwnd.0 as isize)));
                if let Some(rect) = pending
                    && let (Ok(w), Ok(h)) = (i32::try_from(rect.width), i32::try_from(rect.height))
                {
                    let _dpi = PhysicalDpiGuard::enter();
                    let _ = SetWindowPos(
                        hwnd,
                        Some(HWND_TOPMOST),
                        rect.x,
                        rect.y,
                        w,
                        h,
                        SWP_NOACTIVATE | SWP_SHOWWINDOW | SWP_FRAMECHANGED | SWP_NOOWNERZORDER,
                    );
                }
                return LRESULT(0);
            }
            WM_NCDESTROY => {
                TOAST_BOUNDS.with(|m| {
                    m.borrow_mut().remove(&(hwnd.0 as isize));
                });
                let _ = RemoveWindowSubclass(hwnd, Some(toast_wndproc), TOAST_SUBCLASS_ID);
            }
            _ => {}
        }
        DefSubclassProc(hwnd, msg, wparam, lparam)
    }
}

/// 配置独立全局轻提示窗口：无边框、置顶、不抢焦点、不进任务栏、点击穿透且无 DWM 阴影残影；
/// 经 `TOAST_FIT` 异步对齐目标显示器的精确物理像素坐标，兼容多屏异 DPI 与副屏负坐标且不重入 `WM_SIZE`。
pub fn configure_toast_window(window: &gpui::Window, rect: ScreenRect) {
    let Ok(hwnd) = handle(window) else { return };
    orava_platform::disable_window_transitions(hwnd.0 as isize);
    // SAFETY: 仅设置本进程自建轻提示窗口的样式与子类，改位置/尺寸延后到 TOAST_FIT 执行。
    unsafe {
        let style = GetWindowLongPtrW(hwnd, GWL_STYLE);
        let strip = (WS_CAPTION | WS_THICKFRAME | WS_BORDER | WS_DLGFRAME).0 as isize;
        let _ = SetWindowLongPtrW(hwnd, GWL_STYLE, (style & !strip) | (WS_POPUP.0 as isize));

        let ex = GetWindowLongPtrW(hwnd, GWL_EXSTYLE);
        let add =
            (WS_EX_TOPMOST | WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE | WS_EX_TRANSPARENT).0 as isize;
        let remove = (WS_EX_APPWINDOW | WS_EX_LAYERED).0 as isize;
        let _ = SetWindowLongPtrW(hwnd, GWL_EXSTYLE, (ex & !remove) | add);

        let _ = SetWindowSubclass(hwnd, Some(toast_wndproc), TOAST_SUBCLASS_ID, 0);
        disable_dwm_frame_artifacts(hwnd);
    }
    TOAST_BOUNDS.with(|m| {
        m.borrow_mut().insert(hwnd.0 as isize, rect);
    });
    // SAFETY: 异步投递自定义消息到自有轻提示窗口消息队列，脱离 GPUI 回调借用栈。
    unsafe {
        let _ = PostMessageW(Some(hwnd), TOAST_FIT, WPARAM(0), LPARAM(0));
    }
}

unsafe extern "system" fn hover_preview_wndproc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
    _uid: usize,
    _ref_data: usize,
) -> LRESULT {
    // SAFETY: 仅处理本进程自建悬停预览气泡的点击穿透、防激活与异步物理定位，不借用任何 GPUI 状态。
    unsafe {
        match msg {
            WM_NCCALCSIZE => return LRESULT(0),
            WM_NCHITTEST => return LRESULT(HTTRANSPARENT as isize),
            WM_MOUSEACTIVATE => return LRESULT(MA_NOACTIVATE as isize),
            HOVER_FIT => {
                let pending = HOVER_BOUNDS.with(|m| m.borrow_mut().remove(&(hwnd.0 as isize)));
                if let Some(rect) = pending
                    && let (Ok(w), Ok(h)) = (i32::try_from(rect.width), i32::try_from(rect.height))
                {
                    let _dpi = PhysicalDpiGuard::enter();
                    let _ = SetWindowPos(
                        hwnd,
                        Some(HWND_TOPMOST),
                        rect.x,
                        rect.y,
                        w,
                        h,
                        SWP_NOACTIVATE | SWP_SHOWWINDOW | SWP_FRAMECHANGED | SWP_NOOWNERZORDER,
                    );
                }
                return LRESULT(0);
            }
            WM_NCDESTROY => {
                HOVER_BOUNDS.with(|m| {
                    m.borrow_mut().remove(&(hwnd.0 as isize));
                });
                let _ = RemoveWindowSubclass(hwnd, Some(hover_preview_wndproc), HOVER_SUBCLASS_ID);
            }
            _ => {}
        }
        DefSubclassProc(hwnd, msg, wparam, lparam)
    }
}

/// 配置独立点击穿透悬停预览气泡窗口：
/// - 无边框、置顶、不抢焦点、不进任务栏、全窗口点击穿透（`WS_EX_NOACTIVATE | WS_EX_TRANSPARENT`）；
/// - 通过 `HOVER_FIT` 异步对齐多屏异 DPI 与负坐标物理矩形，绝不重入 `WM_SIZE`。
pub fn configure_hover_preview_window(window: &gpui::Window, rect: ScreenRect) {
    let Ok(hwnd) = handle(window) else { return };
    orava_platform::disable_window_transitions(hwnd.0 as isize);
    // SAFETY: 仅设置本进程自建悬停预览气泡窗口的样式与子类，改位置/尺寸延后到 HOVER_FIT 执行。
    unsafe {
        let style = GetWindowLongPtrW(hwnd, GWL_STYLE);
        let strip = (WS_CAPTION | WS_THICKFRAME | WS_BORDER | WS_DLGFRAME).0 as isize;
        let _ = SetWindowLongPtrW(hwnd, GWL_STYLE, (style & !strip) | (WS_POPUP.0 as isize));

        let ex = GetWindowLongPtrW(hwnd, GWL_EXSTYLE);
        let add =
            (WS_EX_TOPMOST | WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE | WS_EX_TRANSPARENT).0 as isize;
        let remove = (WS_EX_APPWINDOW | WS_EX_LAYERED).0 as isize;
        let _ = SetWindowLongPtrW(hwnd, GWL_EXSTYLE, (ex & !remove) | add);

        let _ = SetWindowSubclass(hwnd, Some(hover_preview_wndproc), HOVER_SUBCLASS_ID, 0);
        disable_dwm_frame_artifacts(hwnd);
    }
    schedule_hover_preview_bounds(window, rect);
}

/// 异步更新悬停预览气泡的物理像素矩形（复用窗口切换到另一张图片卡时使用）。
pub fn schedule_hover_preview_bounds(window: &gpui::Window, rect: ScreenRect) {
    let Ok(hwnd) = handle(window) else { return };
    HOVER_BOUNDS.with(|m| {
        m.borrow_mut().insert(hwnd.0 as isize, rect);
    });
    // SAFETY: 异步投递自定义消息到自有悬停预览气泡窗口消息队列，脱离 GPUI 回调借用栈。
    unsafe {
        let _ = PostMessageW(Some(hwnd), HOVER_FIT, WPARAM(0), LPARAM(0));
    }
}

/// 取消尚未执行的 `HOVER_FIT` 显示并立即隐藏悬停预览气泡窗口，防止关闭竞态下出现幽灵闪现。
pub fn cancel_hover_preview_bounds(window: &gpui::Window) {
    let Ok(hwnd) = handle(window) else { return };
    HOVER_BOUNDS.with(|m| {
        m.borrow_mut().remove(&(hwnd.0 as isize));
    });
    // SAFETY: 仅立即隐藏本进程自建悬停预览气泡窗口，不触发激活或重入布局。
    unsafe {
        let _ = ShowWindow(hwnd, SW_HIDE);
    }
}

/// 仅配置悬停预览气泡窗口样式与点击穿透子类（不立即显示，用于待定新请求接管前准备窗口）。
pub fn configure_hover_preview_window_hidden(window: &gpui::Window) {
    let Ok(hwnd) = handle(window) else { return };
    orava_platform::disable_window_transitions(hwnd.0 as isize);
    // SAFETY: 仅设置本进程自建悬停预览气泡窗口的点击穿透样式与子类，不调用 ShowWindow。
    unsafe {
        let style = GetWindowLongPtrW(hwnd, GWL_STYLE);
        let strip = (WS_CAPTION | WS_THICKFRAME | WS_BORDER | WS_DLGFRAME).0 as isize;
        let _ = SetWindowLongPtrW(hwnd, GWL_STYLE, (style & !strip) | (WS_POPUP.0 as isize));

        let ex = GetWindowLongPtrW(hwnd, GWL_EXSTYLE);
        let add =
            (WS_EX_TOPMOST | WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE | WS_EX_TRANSPARENT).0 as isize;
        let remove = (WS_EX_APPWINDOW | WS_EX_LAYERED).0 as isize;
        let _ = SetWindowLongPtrW(hwnd, GWL_EXSTYLE, (ex & !remove) | add);

        let _ = SetWindowSubclass(hwnd, Some(hover_preview_wndproc), HOVER_SUBCLASS_ID, 0);
        disable_dwm_frame_artifacts(hwnd);
    }
}

/// 配置桌面钉图窗口：无边框、置顶、不进任务栏、纯 DirectComposition 透明圆角（延后到消息循环对齐物理尺寸避免重入 WM_SIZE）。
pub fn configure_pin_window(window: &gpui::Window, rect: ScreenRect, _opacity: f32) {
    let Ok(hwnd) = handle(window) else { return };
    orava_platform::disable_window_transitions(hwnd.0 as isize);
    // SAFETY: 仅设置本进程自建钉图窗口的样式与子类，改尺寸延后到 PIN_FIT 执行。
    unsafe {
        let style = GetWindowLongPtrW(hwnd, GWL_STYLE);
        let strip = (WS_CAPTION | WS_THICKFRAME | WS_BORDER | WS_DLGFRAME).0 as isize;
        let _ = SetWindowLongPtrW(hwnd, GWL_STYLE, (style & !strip) | (WS_POPUP.0 as isize));

        let ex = GetWindowLongPtrW(hwnd, GWL_EXSTYLE);
        let add = (WS_EX_TOPMOST | WS_EX_TOOLWINDOW).0 as isize;
        let remove = (WS_EX_APPWINDOW | WS_EX_LAYERED).0 as isize;
        let _ = SetWindowLongPtrW(hwnd, GWL_EXSTYLE, (ex & !remove) | add);

        let _ = SetWindowSubclass(hwnd, Some(pin_wndproc), PIN_SUBCLASS_ID, 0);
        disable_dwm_frame_artifacts(hwnd);
    }
    schedule_pin_bounds_inner(hwnd, rect, true);
}

/// 异步调整桌面钉图窗口的物理像素位置与尺寸（经 `PIN_FIT` 脱离 GPUI 借用，保证 `WM_SIZE` 正常刷新视口）。
pub fn schedule_pin_bounds(window: &gpui::Window, rect: ScreenRect) {
    let Ok(hwnd) = handle(window) else { return };
    schedule_pin_bounds_inner(hwnd, rect, false);
}

pub fn has_pending_pin_bounds(window: &gpui::Window) -> bool {
    handle(window)
        .is_ok_and(|hwnd| PIN_BOUNDS.with(|m| m.borrow().contains_key(&(hwnd.0 as isize))))
}

/// 纯移动桌面钉图窗口位置（带 `SWP_NOSIZE`，不触发 `WM_SIZE`，拖动跟手无重入）。
pub fn move_pin_pos(window: &gpui::Window, x: i32, y: i32) {
    let Ok(hwnd) = handle(window) else { return };
    PIN_BOUNDS.with(|m| {
        if let Some((rect, _)) = m.borrow_mut().get_mut(&(hwnd.0 as isize)) {
            rect.x = x;
            rect.y = y;
        }
    });
    let _dpi = PhysicalDpiGuard::enter();
    // SAFETY: 仅移动本进程自建的置顶钉图窗口（SWP_NOSIZE 不触发 WM_SIZE）。
    unsafe {
        let _ = SetWindowPos(
            hwnd,
            Some(HWND_TOPMOST),
            x,
            y,
            0,
            0,
            SWP_NOSIZE | SWP_NOACTIVATE | SWP_NOOWNERZORDER,
        );
    }
}

/// 调整窗口全局不透明度（DirectComposition 钉图窗口在渲染树内控制透明度，避免与 `WS_EX_NOREDIRECTIONBITMAP` 冲突）。
pub fn set_window_opacity(_window: &gpui::Window, _opacity: f32) {}

thread_local! {
    static SCROLL_PICKER_CANCEL: RefCell<Option<std::sync::Arc<std::sync::atomic::AtomicBool>>> = const { RefCell::new(None) };
}

/// owner=0 的系统对话框没有父窗随之关闭。只在模态消息循环期间检查本次会话的取消标志。
pub fn pick_scroll_png_save_path(
    default_name: &str,
    cancelled: std::sync::Arc<std::sync::atomic::AtomicBool>,
) -> Option<PathBuf> {
    unsafe extern "system" fn cancel_dialog(_: HWND, _: u32, _: usize, _: u32) {
        if !SCROLL_PICKER_CANCEL.with(|c| {
            c.borrow()
                .as_ref()
                .is_some_and(|flag| flag.load(std::sync::atomic::Ordering::Acquire))
        }) {
            return;
        }
        // SAFETY: 仅向运行当前模态对话框的工作线程上的活动系统对话框投递关闭消息。
        unsafe {
            let hwnd = GetActiveWindow();
            let mut class = [0u16; 16];
            if !hwnd.0.is_null()
                && GetWindowThreadProcessId(hwnd, None) == GetCurrentThreadId()
                && GetClassNameW(hwnd, &mut class) == 6
                && class[..6].iter().copied().eq("#32770".encode_utf16())
            {
                let _ = PostMessageW(Some(hwnd), WM_CLOSE, WPARAM(0), LPARAM(0));
            }
        }
    }
    if cancelled.load(std::sync::atomic::Ordering::Acquire) {
        return None;
    }
    // SAFETY: 系统分配线程定时器 ID，回调使用线程局部状态，对话框退出立即撤销。
    let timer = unsafe { SetTimer(None, 0, 100, Some(cancel_dialog)) };
    if timer == 0 {
        return None;
    }
    SCROLL_PICKER_CANCEL.with(|c| *c.borrow_mut() = Some(cancelled));
    let path = pick_png_save_path(0, default_name);
    SCROLL_PICKER_CANCEL.with(|c| c.borrow_mut().take());
    // SAFETY: 仅注销本线程创建的定时器。
    unsafe {
        let _ = KillTimer(None, timer);
    }
    path
}

/// 打开 Windows 原生「另存为 PNG」文件保存对话框。
pub fn pick_png_save_path(owner: isize, default_name: &str) -> Option<PathBuf> {
    let mut buffer = vec![0u16; 32_768];
    for (dst, src) in buffer.iter_mut().zip(default_name.encode_utf16()) {
        *dst = src;
    }
    let mut input = OPENFILENAMEW {
        lStructSize: std::mem::size_of::<OPENFILENAMEW>() as u32,
        hwndOwner: HWND(owner as *mut core::ffi::c_void),
        lpstrFilter: w!("PNG Image (*.png)\0*.png\0\0"),
        lpstrFile: PWSTR(buffer.as_mut_ptr()),
        nMaxFile: buffer.len() as u32,
        lpstrDefExt: w!("png"),
        Flags: OFN_DONTADDTORECENT
            | OFN_EXPLORER
            | OFN_NOCHANGEDIR
            | OFN_OVERWRITEPROMPT
            | OFN_PATHMUSTEXIST,
        ..Default::default()
    };
    // SAFETY: `buffer` 在同步对话框返回前保持有效，owner 为自有窗口句柄或 0。
    let ok = unsafe { GetSaveFileNameW(&mut input) }.as_bool();
    if !ok {
        return None;
    }
    let end = buffer.iter().position(|&c| c == 0)?;
    let path = PathBuf::from(OsString::from_wide(&buffer[..end]));
    if path
        .extension()
        .and_then(|s| s.to_str())
        .is_none_or(|ext| !ext.eq_ignore_ascii_case("png"))
    {
        return None;
    }
    if !crate::runtime::safe_user_file(&path) {
        return None;
    }
    Some(path)
}

/// 打开 Windows 原生「另存为 GIF」文件保存对话框，供 1A 极简结果轻条「另存为...」按钮调用。
pub fn save_gif_dialog(owner_hwnd: isize, default_name: &str) -> Option<PathBuf> {
    let mut buffer = vec![0u16; 32_768];
    for (dst, src) in buffer.iter_mut().zip(default_name.encode_utf16()) {
        *dst = src;
    }
    let mut input = OPENFILENAMEW {
        lStructSize: std::mem::size_of::<OPENFILENAMEW>() as u32,
        hwndOwner: HWND(owner_hwnd as *mut core::ffi::c_void),
        lpstrFilter: w!("GIF Animation (*.gif)\0*.gif\0\0"),
        lpstrFile: PWSTR(buffer.as_mut_ptr()),
        nMaxFile: buffer.len() as u32,
        lpstrDefExt: w!("gif"),
        Flags: OFN_DONTADDTORECENT
            | OFN_EXPLORER
            | OFN_NOCHANGEDIR
            | OFN_OVERWRITEPROMPT
            | OFN_PATHMUSTEXIST,
        ..Default::default()
    };
    // SAFETY: `buffer` 在同步对话框返回前保持有效，owner_hwnd 为自有窗口句柄或 0。
    let ok = unsafe { GetSaveFileNameW(&mut input) }.as_bool();
    if !ok {
        return None;
    }
    let end = buffer.iter().position(|&c| c == 0)?;
    let path = PathBuf::from(OsString::from_wide(&buffer[..end]));
    if path
        .extension()
        .and_then(|s| s.to_str())
        .is_none_or(|ext| !ext.eq_ignore_ascii_case("gif"))
    {
        return None;
    }
    if !crate::runtime::safe_user_file(&path) {
        return None;
    }
    Some(path)
}

/// 在 Windows 资源管理器中打开并高亮选中指定本地文件（调用 `explorer.exe /select,"<path>"`）。
pub fn reveal_file_in_explorer(path: &std::path::Path) -> bool {
    use std::os::windows::process::CommandExt;
    if !path.is_absolute() || !crate::runtime::safe_user_file(path) || !path.exists() {
        return false;
    }
    let Some(raw) = path.to_str() else {
        return false;
    };
    if raw.contains(['"', '\r', '\n', '\0']) {
        return false;
    }
    std::process::Command::new("explorer.exe")
        .raw_arg(format!("/select,\"{raw}\""))
        .spawn()
        .is_ok()
}

/// 在 Windows 资源管理器中直接打开指定本地目录（若不存在则尝试创建）。
pub fn open_directory_in_explorer(path: &std::path::Path) -> bool {
    if crate::settings_model::ensure_recordings_dir(path).is_err() {
        return false;
    }
    let Some(raw) = path.to_str() else {
        return false;
    };
    if raw.contains(['"', '\r', '\n', '\0']) {
        return false;
    }
    std::process::Command::new("explorer.exe")
        .arg(raw)
        .spawn()
        .is_ok()
}

pub fn local_recording_drive(path: &std::path::Path) -> bool {
    let Some(root) = path.ancestors().last() else {
        return false;
    };
    let root = HSTRING::from(root.as_os_str());
    // SAFETY: 仅查询已校验的盘符根目录，UTF-16 缓冲区覆盖整个调用。只接受可移动、本地固定盘、RAM 盘。
    matches!(
        unsafe { windows::Win32::Storage::FileSystem::GetDriveTypeW(&root) },
        2 | 3 | 6
    )
}

/// 打开 Windows 原生只读文件夹选择对话框（`IFileOpenDialog` + `FOS_PICKFOLDERS`），返回用户选中的绝对路径。
pub fn pick_folder_dialog(
    owner_hwnd: isize,
    initial_dir: Option<&std::path::Path>,
    title: &str,
) -> anyhow::Result<Option<PathBuf>> {
    use windows::Win32::System::Com::{
        CLSCTX_INPROC_SERVER, COINIT_APARTMENTTHREADED, COINIT_DISABLE_OLE1DDE, CoCreateInstance,
        CoInitializeEx, CoTaskMemFree, CoUninitialize,
    };

    struct ComStaGuard;
    impl Drop for ComStaGuard {
        fn drop(&mut self) {
            // SAFETY: 仅在当前线程成功调用 CoInitializeEx 后构造本守卫。
            unsafe { CoUninitialize() };
        }
    }

    // SAFETY: 后台阻塞线程以 STA 初始化 COM 并调用标准 Windows Shell 文件对话框。
    unsafe {
        let init_hr = CoInitializeEx(None, COINIT_APARTMENTTHREADED | COINIT_DISABLE_OLE1DDE);
        init_hr.ok()?;
        let _guard = ComStaGuard;
        let dialog: IFileOpenDialog =
            CoCreateInstance(&FileOpenDialog, None, CLSCTX_INPROC_SERVER)?;
        let mut opts = dialog.GetOptions()?;
        opts |= FOS_PICKFOLDERS | FOS_FORCEFILESYSTEM | FOS_PATHMUSTEXIST | FOS_DONTADDTORECENT;
        dialog.SetOptions(opts)?;

        if !title.is_empty() {
            let h_title = HSTRING::from(title);
            let _ = dialog.SetTitle(&h_title);
        }
        if let Some(dir) = initial_dir
            && crate::settings_model::safe_recordings_dir(dir)
            && dir.is_dir()
            && let Some(dir_str) = dir.to_str()
        {
            let h_dir = HSTRING::from(dir_str);
            if let Ok(item) = SHCreateItemFromParsingName::<_, _, IShellItem>(&h_dir, None) {
                let _ = dialog.SetFolder(&item);
            }
        }

        let owner = HWND(owner_hwnd as *mut core::ffi::c_void);
        if let Err(error) = dialog.Show(Some(owner)) {
            if error.code() == windows::core::HRESULT::from_win32(ERROR_CANCELLED.0) {
                return Ok(None);
            }
            return Err(error.into());
        }
        let result = dialog.GetResult()?;
        let raw_ptr = result.GetDisplayName(SIGDN_FILESYSPATH)?;
        let path = PathBuf::from(OsString::from_wide(raw_ptr.as_wide()));
        CoTaskMemFree(Some(raw_ptr.0.cast()));
        anyhow::ensure!(
            crate::settings_model::safe_recordings_dir(&path) && path.is_dir(),
            "unsafe recording folder"
        );
        Ok(Some(path))
    }
}

unsafe extern "system" fn recording_frame_wndproc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
    _uid: usize,
    _ref_data: usize,
) -> LRESULT {
    // SAFETY: 仅处理本进程自建录屏隐身边框窗的点击穿透、防激活与异步物理定位，不借用 GPUI 状态。
    unsafe {
        match msg {
            WM_NCCALCSIZE => return LRESULT(0),
            WM_NCHITTEST => return LRESULT(HTTRANSPARENT as isize),
            WM_MOUSEACTIVATE => return LRESULT(MA_NOACTIVATE as isize),
            RECORDING_FRAME_FIT => {
                let pending =
                    RECORDING_FRAME_BOUNDS.with(|m| m.borrow_mut().remove(&(hwnd.0 as isize)));
                if let Some(rect) = pending
                    && let (Ok(w), Ok(h)) = (i32::try_from(rect.width), i32::try_from(rect.height))
                {
                    let _dpi = PhysicalDpiGuard::enter();
                    let _ = SetWindowPos(
                        hwnd,
                        Some(HWND_TOPMOST),
                        rect.x,
                        rect.y,
                        w,
                        h,
                        SWP_NOACTIVATE | SWP_SHOWWINDOW | SWP_FRAMECHANGED | SWP_NOOWNERZORDER,
                    );
                }
                return LRESULT(0);
            }
            WM_NCDESTROY => {
                RECORDING_FRAME_BOUNDS.with(|m| {
                    m.borrow_mut().remove(&(hwnd.0 as isize));
                });
                let _ = RemoveWindowSubclass(
                    hwnd,
                    Some(recording_frame_wndproc),
                    RECORDING_FRAME_SUBCLASS_ID,
                );
            }
            _ => {}
        }
        DefSubclassProc(hwnd, msg, wparam, lparam)
    }
}

/// 配置录屏选区细边框窗口：
/// - 无边框、置顶、不进任务栏、全窗口点击穿透（`WS_EX_NOACTIVATE | WS_EX_TRANSPARENT`）；
/// - 细框画在选区外扩 `3px` 处，天然不在 WGC/GDI 裁剪区内，默认不启用 `WDA_EXCLUDEFROMCAPTURE` 以兼容远程桌面与会议投屏；
/// - 经 `RECORDING_FRAME_FIT` 异步对齐物理像素选区外缘，防止同步 `WM_SIZE` 重入。
pub fn configure_recording_frame_window(
    window: &gpui::Window,
    rect: ScreenRect,
    border: i32,
) -> bool {
    let Ok(hwnd) = handle(window) else {
        return false;
    };
    orava_platform::disable_window_transitions(hwnd.0 as isize);
    // SAFETY: 仅设置本进程自建录屏边框窗的样式与子类，定位延后到 RECORDING_FRAME_FIT。
    unsafe {
        let style = GetWindowLongPtrW(hwnd, GWL_STYLE);
        let strip = (WS_CAPTION | WS_THICKFRAME | WS_BORDER | WS_DLGFRAME).0 as isize;
        let _ = SetWindowLongPtrW(hwnd, GWL_STYLE, (style & !strip) | (WS_POPUP.0 as isize));

        let ex = GetWindowLongPtrW(hwnd, GWL_EXSTYLE);
        let add =
            (WS_EX_TOPMOST | WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE | WS_EX_TRANSPARENT).0 as isize;
        let remove = (WS_EX_APPWINDOW | WS_EX_LAYERED).0 as isize;
        let _ = SetWindowLongPtrW(hwnd, GWL_EXSTYLE, (ex & !remove) | add);

        if !SetWindowSubclass(
            hwnd,
            Some(recording_frame_wndproc),
            RECORDING_FRAME_SUBCLASS_ID,
            0,
        )
        .as_bool()
        {
            return false;
        }
        disable_dwm_frame_artifacts(hwnd);
    }
    if !orava_platform::recording::hollow_recording_frame(
        hwnd.0 as isize,
        rect.width,
        rect.height,
        border,
    ) {
        return false;
    }
    RECORDING_FRAME_BOUNDS.with(|m| {
        m.borrow_mut().insert(hwnd.0 as isize, rect);
    });
    // SAFETY: 异步投递自定义消息到自有录屏边框窗消息队列，脱离 GPUI 回调借用栈。
    unsafe { PostMessageW(Some(hwnd), RECORDING_FRAME_FIT, WPARAM(0), LPARAM(0)).is_ok() }
}

unsafe extern "system" fn recording_bar_wndproc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
    _uid: usize,
    _ref_data: usize,
) -> LRESULT {
    // SAFETY: 仅处理本进程自建录屏控制条窗口的无边框、拖动与异步物理定位，不借用 GPUI 状态。
    unsafe {
        match msg {
            WM_NCCALCSIZE => return LRESULT(0),
            START_DRAG => {
                if (GetAsyncKeyState(VK_LBUTTON.0 as i32) as u16 & 0x8000) != 0 {
                    let _ = ReleaseCapture();
                    let _ = DefWindowProcW(
                        hwnd,
                        WM_SYSCOMMAND,
                        WPARAM((SC_MOVE as usize) | 0x0002),
                        LPARAM(0),
                    );
                }
                return LRESULT(0);
            }
            RECORDING_BAR_FIT => {
                let pending =
                    RECORDING_BAR_BOUNDS.with(|m| m.borrow_mut().remove(&(hwnd.0 as isize)));
                if let Some((rect, activate)) = pending
                    && let (Ok(w), Ok(h)) = (i32::try_from(rect.width), i32::try_from(rect.height))
                {
                    let _dpi = PhysicalDpiGuard::enter();
                    let mut flags = SWP_SHOWWINDOW | SWP_FRAMECHANGED | SWP_NOOWNERZORDER;
                    if !activate {
                        flags |= SWP_NOACTIVATE;
                    }
                    let _ = SetWindowPos(hwnd, Some(HWND_TOPMOST), rect.x, rect.y, w, h, flags);
                    if activate {
                        bring_hwnd_to_foreground(hwnd);
                    }
                }
                return LRESULT(0);
            }
            WM_NCDESTROY => {
                RECORDING_BAR_BOUNDS.with(|m| {
                    m.borrow_mut().remove(&(hwnd.0 as isize));
                });
                let _ = RemoveWindowSubclass(
                    hwnd,
                    Some(recording_bar_wndproc),
                    RECORDING_BAR_SUBCLASS_ID,
                );
            }
            _ => {}
        }
        DefSubclassProc(hwnd, msg, wparam, lparam)
    }
}

/// 配置框外迷你录屏控制条窗口：
/// - 无边框、置顶、不进任务栏、可正常点击与空白区拖动；
/// - 默认位于选区外 `10px`，不启用 `WDA_EXCLUDEFROMCAPTURE`，确保远程桌面与会议投屏下始终可见；
/// - 经 `RECORDING_BAR_FIT` 异步对齐物理像素矩形，避免同步 `WM_SIZE` 重入。
pub fn configure_recording_bar_window(window: &gpui::Window, rect: ScreenRect) -> bool {
    let Ok(hwnd) = handle(window) else {
        return false;
    };
    orava_platform::disable_window_transitions(hwnd.0 as isize);
    // SAFETY: 仅设置本进程自建录屏控制条窗口的样式与子类，定位延后到 RECORDING_BAR_FIT。
    unsafe {
        let style = GetWindowLongPtrW(hwnd, GWL_STYLE);
        let strip = (WS_CAPTION | WS_THICKFRAME | WS_BORDER | WS_DLGFRAME).0 as isize;
        let _ = SetWindowLongPtrW(hwnd, GWL_STYLE, (style & !strip) | (WS_POPUP.0 as isize));

        let ex = GetWindowLongPtrW(hwnd, GWL_EXSTYLE);
        let add = (WS_EX_TOPMOST | WS_EX_TOOLWINDOW).0 as isize;
        let remove =
            (WS_EX_APPWINDOW | WS_EX_LAYERED | WS_EX_NOACTIVATE | WS_EX_TRANSPARENT).0 as isize;
        let _ = SetWindowLongPtrW(hwnd, GWL_EXSTYLE, (ex & !remove) | add);

        if !SetWindowSubclass(
            hwnd,
            Some(recording_bar_wndproc),
            RECORDING_BAR_SUBCLASS_ID,
            0,
        )
        .as_bool()
        {
            return false;
        }
        disable_dwm_frame_artifacts(hwnd);
    }
    RECORDING_BAR_BOUNDS.with(|m| {
        m.borrow_mut().insert(hwnd.0 as isize, (rect, true));
    });
    // SAFETY: 异步投递自定义消息到自有录屏控制条消息队列，脱离 GPUI 回调借用栈。
    unsafe { PostMessageW(Some(hwnd), RECORDING_BAR_FIT, WPARAM(0), LPARAM(0)).is_ok() }
}

/// 异步调整录屏控制条窗口的物理像素矩形（切换就绪态 / 录制中 / 编码中紧凑尺寸时调用，不抢前台焦点）。
pub fn schedule_recording_bar_bounds(window: &gpui::Window, rect: ScreenRect) {
    let Ok(hwnd) = handle(window) else { return };
    RECORDING_BAR_BOUNDS.with(|m| {
        m.borrow_mut().insert(hwnd.0 as isize, (rect, false));
    });
    // SAFETY: 异步投递自定义消息到自有录屏控制条消息队列，脱离 GPUI 回调借用栈。
    unsafe {
        let _ = PostMessageW(Some(hwnd), RECORDING_BAR_FIT, WPARAM(0), LPARAM(0));
    }
}

#[cfg(test)]
pub(crate) fn request_test_window_close(window: &gpui::Window) {
    let hwnd = handle(window).unwrap();
    // SAFETY: 仅向隔离测试进程自己创建的窗口异步投递系统关闭请求。
    unsafe {
        PostMessageW(Some(hwnd), WM_CLOSE, WPARAM(0), LPARAM(0)).unwrap();
    }
}

/// 配置滚动长截图选区细边框窗（与录屏细框同源：3px 外扩 + 跨进程挖空穿透，不设 WDA_EXCLUDEFROMCAPTURE）。
pub fn configure_scroll_frame_window(window: &gpui::Window, rect: ScreenRect, border: i32) -> bool {
    configure_recording_frame_window(window, rect, border)
}

/// 配置滚动长截图框外控制条窗（无边框、置顶、空白区拖动、不设 WDA_EXCLUDEFROMCAPTURE、异步定位防 WM_SIZE 重入）。
pub fn configure_scroll_bar_window(window: &gpui::Window, rect: ScreenRect) -> bool {
    configure_recording_bar_window(window, rect)
}

/// 异步调整滚动长截图控制条窗口的物理像素矩形（不抢前台焦点）。
pub fn schedule_scroll_bar_bounds(window: &gpui::Window, rect: ScreenRect) {
    schedule_recording_bar_bounds(window, rect);
}

unsafe extern "system" fn scroll_preview_wndproc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
    _uid: usize,
    _ref_data: usize,
) -> LRESULT {
    // SAFETY: 仅处理本进程自建滚动长截图侧边预览条的无边框、防激活与异步物理定位，不借用 GPUI 状态。
    unsafe {
        match msg {
            WM_NCCALCSIZE => return LRESULT(0),
            WM_MOUSEACTIVATE => return LRESULT(MA_NOACTIVATE as isize),
            SCROLL_PREVIEW_FIT => {
                let pending =
                    SCROLL_PREVIEW_BOUNDS.with(|m| m.borrow_mut().remove(&(hwnd.0 as isize)));
                if let Some(rect) = pending
                    && let (Ok(w), Ok(h)) = (i32::try_from(rect.width), i32::try_from(rect.height))
                {
                    let _dpi = PhysicalDpiGuard::enter();
                    let _ = SetWindowPos(
                        hwnd,
                        Some(HWND_TOPMOST),
                        rect.x,
                        rect.y,
                        w,
                        h,
                        SWP_NOACTIVATE | SWP_SHOWWINDOW | SWP_FRAMECHANGED | SWP_NOOWNERZORDER,
                    );
                }
                return LRESULT(0);
            }
            WM_NCDESTROY => {
                SCROLL_PREVIEW_BOUNDS.with(|m| {
                    m.borrow_mut().remove(&(hwnd.0 as isize));
                });
                let _ = RemoveWindowSubclass(
                    hwnd,
                    Some(scroll_preview_wndproc),
                    SCROLL_PREVIEW_SUBCLASS_ID,
                );
            }
            _ => {}
        }
        DefSubclassProc(hwnd, msg, wparam, lparam)
    }
}

/// 配置滚动长截图侧边实时缩略预览条窗口：
/// - 无边框、置顶、不进任务栏、不抢焦点（`WS_EX_TOPMOST | WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE`）；
/// - 严格遵守远程桌面可见性红线，不启用 `WDA_EXCLUDEFROMCAPTURE`；
/// - 经 `SCROLL_PREVIEW_FIT` 异步对齐物理像素矩形，避免同步 `WM_SIZE` 重入。
pub fn configure_scroll_preview_window(window: &gpui::Window, rect: ScreenRect) -> bool {
    let Ok(hwnd) = handle(window) else {
        return false;
    };
    orava_platform::disable_window_transitions(hwnd.0 as isize);
    // SAFETY: 仅设置本进程自建长截屏侧边预览条窗口的样式与子类，定位延后到 SCROLL_PREVIEW_FIT。
    unsafe {
        let style = GetWindowLongPtrW(hwnd, GWL_STYLE);
        let strip = (WS_CAPTION | WS_THICKFRAME | WS_BORDER | WS_DLGFRAME).0 as isize;
        let _ = SetWindowLongPtrW(hwnd, GWL_STYLE, (style & !strip) | (WS_POPUP.0 as isize));

        let ex = GetWindowLongPtrW(hwnd, GWL_EXSTYLE);
        let add = (WS_EX_TOPMOST | WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE).0 as isize;
        let remove = (WS_EX_APPWINDOW | WS_EX_LAYERED | WS_EX_TRANSPARENT).0 as isize;
        let _ = SetWindowLongPtrW(hwnd, GWL_EXSTYLE, (ex & !remove) | add);

        if !SetWindowSubclass(
            hwnd,
            Some(scroll_preview_wndproc),
            SCROLL_PREVIEW_SUBCLASS_ID,
            0,
        )
        .as_bool()
        {
            return false;
        }
        disable_dwm_frame_artifacts(hwnd);
    }
    SCROLL_PREVIEW_BOUNDS.with(|m| {
        m.borrow_mut().insert(hwnd.0 as isize, rect);
    });
    // SAFETY: 异步投递自定义消息到自有长截屏预览条消息队列，脱离 GPUI 回调借用栈。
    unsafe { PostMessageW(Some(hwnd), SCROLL_PREVIEW_FIT, WPARAM(0), LPARAM(0)).is_ok() }
}

pub fn recording_done_hovered() -> bool {
    RECORDING_DONE_HOVER.get() != 0
}

unsafe extern "system" fn recording_done_wndproc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
    _uid: usize,
    _ref_data: usize,
) -> LRESULT {
    // SAFETY: 仅处理本进程自建 1A 录屏结果轻条的防激活与异步物理定位，允许按钮点击但不抢焦点。
    unsafe {
        match msg {
            WM_NCCALCSIZE => return LRESULT(0),
            WM_MOUSEACTIVATE => return LRESULT(MA_NOACTIVATE as isize),
            // GPUI 的元素 hover 在鼠标直接离开 HWND 时可能没有下一次移动事件。
            // 后端已通过 TrackMouseEvent 注册 WM_MOUSELEAVE，按窗口句柄配对以免旧窗干扰新窗。
            WM_MOUSEMOVE => RECORDING_DONE_HOVER.set(hwnd.0 as isize),
            WM_MOUSELEAVE if RECORDING_DONE_HOVER.get() == hwnd.0 as isize => {
                RECORDING_DONE_HOVER.set(0)
            }
            RECORDING_DONE_FIT => {
                let pending =
                    RECORDING_DONE_BOUNDS.with(|m| m.borrow_mut().remove(&(hwnd.0 as isize)));
                if let Some(rect) = pending
                    && let (Ok(w), Ok(h)) = (i32::try_from(rect.width), i32::try_from(rect.height))
                {
                    let _dpi = PhysicalDpiGuard::enter();
                    let _ = SetWindowPos(
                        hwnd,
                        Some(HWND_TOPMOST),
                        rect.x,
                        rect.y,
                        w,
                        h,
                        SWP_NOACTIVATE | SWP_SHOWWINDOW | SWP_FRAMECHANGED | SWP_NOOWNERZORDER,
                    );
                }
                return LRESULT(0);
            }
            WM_NCDESTROY => {
                if RECORDING_DONE_HOVER.get() == hwnd.0 as isize {
                    RECORDING_DONE_HOVER.set(0);
                }
                RECORDING_DONE_BOUNDS.with(|m| {
                    m.borrow_mut().remove(&(hwnd.0 as isize));
                });
                let _ = RemoveWindowSubclass(
                    hwnd,
                    Some(recording_done_wndproc),
                    RECORDING_DONE_SUBCLASS_ID,
                );
            }
            _ => {}
        }
        DefSubclassProc(hwnd, msg, wparam, lparam)
    }
}

/// 配置 1A 极简可交互录屏结果轻条窗口：
/// - 无边框、置顶、不进任务栏、`WS_EX_NOACTIVATE` + `MA_NOACTIVATE` 允许点击「另存为」「打开目录」但不抢前台焦点。
pub fn configure_recording_done_toast_window(window: &gpui::Window, rect: ScreenRect) {
    let Ok(hwnd) = handle(window) else { return };
    orava_platform::disable_window_transitions(hwnd.0 as isize);
    // SAFETY: 仅设置本进程自建录屏结果轻条的样式与子类，定位延后到 RECORDING_DONE_FIT。
    unsafe {
        let style = GetWindowLongPtrW(hwnd, GWL_STYLE);
        let strip = (WS_CAPTION | WS_THICKFRAME | WS_BORDER | WS_DLGFRAME).0 as isize;
        let _ = SetWindowLongPtrW(hwnd, GWL_STYLE, (style & !strip) | (WS_POPUP.0 as isize));

        let ex = GetWindowLongPtrW(hwnd, GWL_EXSTYLE);
        let add = (WS_EX_TOPMOST | WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE).0 as isize;
        let remove = (WS_EX_APPWINDOW | WS_EX_LAYERED | WS_EX_TRANSPARENT).0 as isize;
        let _ = SetWindowLongPtrW(hwnd, GWL_EXSTYLE, (ex & !remove) | add);

        let _ = SetWindowSubclass(
            hwnd,
            Some(recording_done_wndproc),
            RECORDING_DONE_SUBCLASS_ID,
            0,
        );
        disable_dwm_frame_artifacts(hwnd);
    }
    RECORDING_DONE_BOUNDS.with(|m| {
        m.borrow_mut().insert(hwnd.0 as isize, rect);
    });
    // SAFETY: 异步投递自定义消息到自有录屏结果轻条消息队列，脱离 GPUI 回调借用栈。
    unsafe {
        let _ = PostMessageW(Some(hwnd), RECORDING_DONE_FIT, WPARAM(0), LPARAM(0));
    }
}

/// 离屏 GDI 抗锯齿文字栅格化：返回 `(width, height, alpha_mask)`，支持中英文及多行，不依赖桌面会话或解锁状态。
pub fn rasterize_text_alpha(text: &str, font_size: u32) -> Option<(u32, u32, Vec<u8>)> {
    rasterize_text_alpha_with_weight(text, font_size, FW_SEMIBOLD.0 as i32)
}

/// 离屏 GDI 加粗抗锯齿文字栅格化（用于截图序号标注 ①②③ 离屏数字居中渲染）。
pub fn rasterize_bold_text_alpha(text: &str, font_size: u32) -> Option<(u32, u32, Vec<u8>)> {
    rasterize_text_alpha_with_weight(text, font_size, FW_BOLD.0 as i32)
}

fn rasterize_text_alpha_with_weight(
    text: &str,
    font_size: u32,
    weight: i32,
) -> Option<(u32, u32, Vec<u8>)> {
    if text.trim().is_empty() {
        return None;
    }
    let mut wide: Vec<u16> = text.encode_utf16().collect();
    if wide.is_empty() {
        return None;
    }
    let height_px = -(font_size.clamp(8, 160) as i32);

    // SAFETY: 全部 GDI 句柄（内存 DC、字体、DIB）均在当前线程创建并在返回前完整释放。
    unsafe {
        let dc = CreateCompatibleDC(None);
        if dc.0.is_null() {
            return None;
        }
        let font = CreateFontW(
            height_px,
            0,
            0,
            0,
            weight,
            0,
            0,
            0,
            DEFAULT_CHARSET,
            OUT_DEFAULT_PRECIS,
            CLIP_DEFAULT_PRECIS,
            ANTIALIASED_QUALITY,
            (FF_DONTCARE.0 | DEFAULT_PITCH.0) as u32,
            w!("Microsoft YaHei UI"),
        );
        if font.0.is_null() {
            let _ = DeleteDC(dc);
            return None;
        }
        let old_font = SelectObject(dc, font.into());

        let mut measure = RECT {
            left: 0,
            top: 0,
            right: 2048,
            bottom: 0,
        };
        let _ = DrawTextW(
            dc,
            &mut wide,
            &mut measure,
            DT_CALCRECT | DT_LEFT | DT_NOPREFIX | DT_WORDBREAK,
        );
        let w = (measure.right - measure.left + 8).clamp(1, 2048);
        let h = (measure.bottom - measure.top + 8).clamp(1, 1024);

        let info = BITMAPINFO {
            bmiHeader: BITMAPINFOHEADER {
                biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
                biWidth: w,
                biHeight: -h,
                biPlanes: 1,
                biBitCount: 32,
                biCompression: BI_RGB.0,
                ..Default::default()
            },
            ..Default::default()
        };
        let mut bits = std::ptr::null_mut();
        let result = (|| {
            let bmp = CreateDIBSection(Some(dc), &info, DIB_RGB_COLORS, &mut bits, None, 0).ok()?;
            if bits.is_null() {
                let _ = DeleteObject(bmp.into());
                return None;
            }
            let old_bmp = SelectObject(dc, bmp.into());
            let byte_len = (w as usize) * (h as usize) * 4;
            std::ptr::write_bytes(bits.cast::<u8>(), 0, byte_len);

            let _ = SetBkMode(dc, TRANSPARENT);
            let _ = SetTextColor(dc, COLORREF(0x00FF_FFFF));
            let mut draw_rect = RECT {
                left: 4,
                top: 4,
                right: w,
                bottom: h,
            };
            let _ = DrawTextW(
                dc,
                &mut wide,
                &mut draw_rect,
                DT_LEFT | DT_NOPREFIX | DT_WORDBREAK,
            );
            let _ = GdiFlush();

            let raw = std::slice::from_raw_parts(bits.cast::<u8>(), byte_len);
            let mut alpha = Vec::with_capacity((w as usize) * (h as usize));
            for px in raw.as_chunks::<4>().0 {
                alpha.push(px[0].max(px[1]).max(px[2]));
            }
            SelectObject(dc, old_bmp);
            let _ = DeleteObject(bmp.into());
            Some((w as u32, h as u32, alpha))
        })();

        SelectObject(dc, old_font);
        let _ = DeleteObject(font.into());
        let _ = DeleteDC(dc);
        result
    }
}

#[test]
fn layered_static_routes_clicks_without_activation() {
    assert!(style().contains(WS_POPUP | WINDOW_STYLE(SS_NOTIFY.0)));
    assert_eq!(hit(WM_NCHITTEST), Some(HTCLIENT as _));
    assert_eq!(hit(WM_MOUSEACTIVATE), Some(MA_NOACTIVATE as _));
    assert_eq!(hit(WM_RBUTTONDOWN), Some(0));
    assert_eq!(hit(WM_SETCURSOR), Some(1));
}

#[test]
fn offscreen_gdi_text_rasterizes_cjk_and_latin() {
    let (w, h, alpha) = rasterize_text_alpha("Orava 截图标注", 22).unwrap_or_else(|| {
        panic!("expected non-empty rasterized text mask");
    });
    assert!(w > 40 && h >= 20);
    let lit = alpha.iter().filter(|&&a| a > 32).count();
    assert!(lit > 50, "expected lit glyph pixels, got {lit}");
}

#[test]
fn drawer_open_hides_dock_and_closing_restores_it() {
    assert!(!should_show_dock(true, true, false, false));
    assert!(should_show_dock(true, false, false, false));
    assert!(!should_show_dock(false, false, false, false));
    assert!(!should_show_dock(true, false, true, false));
    assert!(!should_show_dock(true, false, false, true));
}

#[test]
fn drawer_drag_syncs_dock_position_and_edge_snapping() {
    let area = RECT {
        left: 0,
        top: 0,
        right: 1920,
        bottom: 1040,
    };
    let size = 64;

    // 拖到左边缘吸附区：贴左边并切换为 Left
    let near_left = RECT {
        left: 12,
        top: 240,
        right: 396,
        bottom: 750,
    };
    assert_eq!(
        dock_pos_for_drawer_rect(near_left, area, size, 1.0, EdgeDockEdge::Right),
        (0, 240, EdgeDockEdge::Left, true)
    );

    // 拖到右边缘吸附区：贴右边并切换为 Right 贴边半藏态
    let near_right = RECT {
        left: 1524,
        top: 300,
        right: 1908,
        bottom: 810,
    };
    assert_eq!(
        dock_pos_for_drawer_rect(near_right, area, size, 1.0, EdgeDockEdge::Left),
        (1920 - size, 300, EdgeDockEdge::Right, true)
    );

    // 拖到屏幕中间自由坐标：跟随抽屉新坐标并进入自由悬浮完整态（docked = false）
    let middle = RECT {
        left: 620,
        top: 180,
        right: 1004,
        bottom: 690,
    };
    assert_eq!(
        dock_pos_for_drawer_rect(middle, area, size, 1.0, EdgeDockEdge::Left),
        (620, 180, EdgeDockEdge::Left, false)
    );
}

#[test]
fn settings_resize_hit_test_covers_all_eight_edges_and_excludes_interior() {
    let rect = RECT {
        left: 100,
        top: 100,
        right: 1000,
        bottom: 700,
    };
    let edge = 18;
    assert_eq!(
        settings_resize_hit_test(105, 105, rect, edge),
        Some(HTTOPLEFT)
    );
    assert_eq!(
        settings_resize_hit_test(995, 105, rect, edge),
        Some(HTTOPRIGHT)
    );
    assert_eq!(
        settings_resize_hit_test(105, 695, rect, edge),
        Some(HTBOTTOMLEFT)
    );
    assert_eq!(
        settings_resize_hit_test(995, 695, rect, edge),
        Some(HTBOTTOMRIGHT)
    );
    assert_eq!(settings_resize_hit_test(105, 400, rect, edge), Some(HTLEFT));
    assert_eq!(
        settings_resize_hit_test(995, 400, rect, edge),
        Some(HTRIGHT)
    );
    assert_eq!(settings_resize_hit_test(500, 105, rect, edge), Some(HTTOP));
    assert_eq!(
        settings_resize_hit_test(500, 695, rect, edge),
        Some(HTBOTTOM)
    );
    assert_eq!(settings_resize_hit_test(500, 400, rect, edge), None);
}

#[test]
fn settings_titlebar_hit_test_returns_htcaption_and_excludes_buttons_and_modals() {
    let rect = RECT {
        left: 100,
        top: 100,
        right: 1004,
        bottom: 724,
    };
    let inset = 12;
    let title_h = 44;
    let caption_w = 138;
    assert_eq!(
        settings_titlebar_hit_test(140, 130, rect, inset, title_h, caption_w, false),
        Some(HTCAPTION)
    );
    assert_eq!(
        settings_titlebar_hit_test(600, 130, rect, inset, title_h, caption_w, false),
        Some(HTCAPTION)
    );
    assert_eq!(
        settings_titlebar_hit_test(920, 130, rect, inset, title_h, caption_w, false),
        None
    );
    assert_eq!(
        settings_titlebar_hit_test(300, 200, rect, inset, title_h, caption_w, false),
        None
    );
    assert_eq!(
        settings_titlebar_hit_test(300, 130, rect, inset, title_h, caption_w, true),
        None
    );
}

#[test]
fn outside_click_hook_decision_and_lifecycle_guards() {
    let panel = RECT {
        left: 200,
        top: 700,
        right: 1700,
        bottom: 1020,
    };
    let dock = RECT {
        left: 1850,
        top: 400,
        right: 1920,
        bottom: 470,
    };

    // 钩子生命周期状态流转：隐藏期间零钩子，显示装、隐藏卸、重复幂等
    assert_eq!(
        outside_hook_transition(false, true),
        HookTransition::Install
    );
    assert_eq!(outside_hook_transition(true, true), HookTransition::Noop);
    assert_eq!(
        outside_hook_transition(true, false),
        HookTransition::Uninstall
    );
    assert_eq!(outside_hook_transition(false, false), HookTransition::Noop);

    // 仅鼠标按下事件触发判断，移动/抬起直接忽略
    assert!(is_outside_dismiss_button(WM_LBUTTONDOWN));
    assert!(is_outside_dismiss_button(WM_RBUTTONDOWN));
    assert!(is_outside_dismiss_button(WM_MBUTTONDOWN));
    assert!(is_outside_dismiss_button(WM_XBUTTONDOWN));
    assert!(!is_outside_dismiss_button(WM_MOUSEMOVE));
    assert!(!is_outside_dismiss_button(WM_LBUTTONUP));

    // 窗外空白区点击：正常触发关闭
    let outside_pt = POINT { x: 100, y: 100 };
    assert!(should_dismiss_for_outside_click(
        outside_pt,
        panel,
        Some(dock),
        true,
        false,
        false,
        Some(500)
    ));

    // 窗内点击：由 GPUI 处理，不经钩子关闭
    let inside_pt = POINT { x: 500, y: 800 };
    assert!(!should_dismiss_for_outside_click(
        inside_pt,
        panel,
        Some(dock),
        true,
        false,
        false,
        Some(500)
    ));

    // 点击落在红松鼠悬浮窗上：不误关再重开
    let dock_pt = POINT { x: 1880, y: 430 };
    assert!(!should_dismiss_for_outside_click(
        dock_pt,
        panel,
        Some(dock),
        true,
        false,
        false,
        Some(500)
    ));

    // 保护条件：窗口不可见 / 正在拖动 / 正在截图 / 刚打开保护期内，一律不误关
    assert!(!should_dismiss_for_outside_click(
        outside_pt,
        panel,
        Some(dock),
        false,
        false,
        false,
        Some(500)
    ));
    assert!(!should_dismiss_for_outside_click(
        outside_pt,
        panel,
        Some(dock),
        true,
        true,
        false,
        Some(500)
    ));
    assert!(!should_dismiss_for_outside_click(
        outside_pt,
        panel,
        Some(dock),
        true,
        false,
        true,
        Some(500)
    ));
    assert!(!should_dismiss_for_outside_click(
        outside_pt,
        panel,
        Some(dock),
        true,
        false,
        false,
        Some(crate::panel::DEACTIVATE_GRACE_MS.saturating_sub(1))
    ));

    // 主面板拖动结束不动红松鼠，仅抽屉拖动结束同步红松鼠
    assert!(!should_sync_dock_after_drag(false));
    assert!(should_sync_dock_after_drag(true));

    // 抽屉打开期间切到外部进程窗口时实时更新粘贴目标，忽略本进程及非前台事件
    assert!(should_remember_drawer_target(
        EVENT_SYSTEM_FOREGROUND,
        true,
        4200,
        1000
    ));
    assert!(!should_remember_drawer_target(
        EVENT_SYSTEM_FOREGROUND,
        false,
        4200,
        1000
    ));
    assert!(!should_remember_drawer_target(
        EVENT_SYSTEM_FOREGROUND,
        true,
        1000,
        1000
    ));
    assert!(!should_remember_drawer_target(
        EVENT_SYSTEM_FOREGROUND,
        true,
        0,
        1000
    ));
    assert!(!should_remember_drawer_target(
        EVENT_OBJECT_LOCATIONCHANGE,
        true,
        4200,
        1000
    ));
}

#[test]
fn native_shell_has_no_legacy_region_clipping() {
    let src = include_str!("native.rs");
    let create_rgn = ["CreateRound", "RectRgn"].concat();
    let set_rgn = ["SetWindow", "Rgn"].concat();
    assert!(
        !src.contains(&create_rgn),
        "native.rs must not use 1-bit jagged region clipping"
    );
    assert!(
        !src.contains(&set_rgn),
        "native.rs must not apply 1-bit Win32 window region clipping"
    );
}

#[test]
fn app_icon_loader_returns_valid_handle_and_respects_ownership() {
    let (big, big_owned) = load_app_icon_for_size(32, 32).unwrap_or_else(|| {
        panic!("expected non-null big app icon");
    });
    let (small, small_owned) = load_app_icon_for_size(16, 16).unwrap_or_else(|| {
        panic!("expected non-null small app icon");
    });
    assert!(!big.is_invalid());
    assert!(!small.is_invalid());
    // SAFETY: 仅销毁回退路径创建的非 LR_SHARED 图标；LR_SHARED 句柄由系统托管，不可销毁。
    unsafe {
        if big_owned {
            assert!(DestroyIcon(big).is_ok());
        }
        if small_owned {
            assert!(DestroyIcon(small).is_ok());
        }
    }
}

#[test]
fn single_instance_guard_blocks_duplicate_and_releases_on_drop() {
    assert_eq!(
        single_instance_mutex_name(false),
        r"Local\io.github.xinqisong.orava.single-instance"
    );
    assert_eq!(
        single_instance_mutex_name(true),
        r"Local\io.github.xinqisong.orava.dev.single-instance"
    );
    assert_ne!(
        single_instance_msg_name(false),
        single_instance_msg_name(true)
    );
    assert_eq!(main_window_title(false), "Orava");
    assert_eq!(main_window_title(true), "Orava Dev");

    // 仅使用随机测试互斥锁名，绝不触碰正式或开发实例互斥锁。
    let unique = format!(
        r"Local\io.github.xinqisong.orava.test.{}.{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0)
    );
    let first = SingleInstanceGuard::acquire_named(&unique)
        .unwrap_or_else(|e| panic!("first acquire failed: {e}"));
    assert!(first.is_some());
    let second = SingleInstanceGuard::acquire_named(&unique)
        .unwrap_or_else(|e| panic!("second acquire failed: {e}"));
    assert!(second.is_none());
    drop(first);
    let third = SingleInstanceGuard::acquire_named(&unique)
        .unwrap_or_else(|e| panic!("third acquire after drop failed: {e}"));
    assert!(third.is_some());
}

/// 纯函数：计算托盘菜单在录屏活跃态动态增加的操作行数：
/// - `Recording` 态 +2 行（「停止并保存录屏」「取消录屏」）；
/// - `Ready` / `Encoding` 态 +1 行（「取消录屏」）；
/// - 非录屏态 0 行。
pub(crate) const fn tray_recording_extra_rows(recording_active: bool, is_recording: bool) -> usize {
    if !recording_active {
        0
    } else if is_recording {
        2
    } else {
        1
    }
}

/// 纯函数：计算托盘右键菜单因滚动长截图会话活跃而额外插入的顶部控制项行数。
/// - 长截屏活跃态 +2 行（「完成并复制长截屏」「取消长截屏」）；
/// - 非活跃态 0 行。
pub(crate) const fn tray_scroll_extra_rows(scroll_active: bool) -> usize {
    if scroll_active { 2 } else { 0 }
}

/// 纯函数：计算悬浮红松鼠右键菜单（8 项）与托盘右键菜单（6 项 + 录屏动态项）的内容高度（不含外部阴影边距），确保新增项不被裁切。
pub(crate) const fn menu_window_base_height(view: View, extra_rows: usize) -> f32 {
    let base_items: usize = match view {
        View::Menu => 8,
        View::Tray => 6,
        _ => 0,
    };
    if base_items == 0 {
        return 0.0;
    }
    let items = base_items
        + if matches!(view, View::Tray) {
            extra_rows
        } else {
            0
        };
    // 16px 上下内边距 + N*32px 行高 + (N-1)*4px 行间距 + 2px 壳体描边
    16.0 + (items as f32) * theme::TAB + ((items - 1) as f32) * 4.0 + 2.0
}

#[test]
fn menu_and_tray_heights_fit_all_rows_without_clipping() {
    assert_eq!(menu_window_base_height(View::Menu, 0), 302.0);
    assert_eq!(menu_window_base_height(View::Menu, 2), 302.0);
    assert_eq!(menu_window_base_height(View::Tray, 0), 230.0);
    assert_eq!(
        menu_window_base_height(View::Tray, tray_recording_extra_rows(true, false)),
        266.0
    );
    assert_eq!(
        menu_window_base_height(View::Tray, tray_recording_extra_rows(true, true)),
        302.0
    );
    assert_eq!(tray_recording_extra_rows(false, false), 0);
    assert_eq!(tray_recording_extra_rows(false, true), 0);
    assert_eq!(tray_recording_extra_rows(true, false), 1);
    assert_eq!(tray_recording_extra_rows(true, true), 2);
    assert_eq!(tray_scroll_extra_rows(false), 0);
    assert_eq!(tray_scroll_extra_rows(true), 2);
    assert_eq!(
        menu_window_base_height(View::Tray, tray_scroll_extra_rows(true)),
        302.0
    );
    assert!(menu_window_base_height(View::Menu, 0) >= 8.0 * theme::TAB + 7.0 * 4.0 + 16.0);
    assert!(menu_window_base_height(View::Tray, 0) >= 6.0 * theme::TAB + 5.0 * 4.0 + 16.0);
    assert!(menu_window_base_height(View::Tray, 1) >= 7.0 * theme::TAB + 6.0 * 4.0 + 16.0);
    assert!(menu_window_base_height(View::Tray, 2) >= 8.0 * theme::TAB + 7.0 * 4.0 + 16.0);
    // 三组交替热键 ID 互不重叠
    let ids = [
        HOTKEY_PANEL,
        HOTKEY_PANEL ^ 2,
        HOTKEY_SCREENSHOT,
        HOTKEY_SCREENSHOT ^ 2,
        HOTKEY_COLOR_PICKER,
        HOTKEY_COLOR_PICKER ^ 2,
    ];
    let unique: std::collections::HashSet<i32> = ids.into_iter().collect();
    assert_eq!(unique.len(), 6);
}

#[test]
fn roaming_data_root_resolves_absolute_directory() {
    let root = roaming_data_root().unwrap_or_else(|e| panic!("roaming_data_root failed: {e}"));
    assert!(root.is_absolute());
    assert!(root.exists());
}
