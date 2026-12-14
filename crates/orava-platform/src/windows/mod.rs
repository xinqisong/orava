//! Windows 平台剪贴板监听（`AddClipboardFormatListener` 隐藏消息窗口）、敏感格式识别、
//! 来源进程采集与自动回贴（`SetForegroundWindow` + `SendInput` Ctrl+V）。

#![allow(unsafe_code)]

mod privacy_gate;
pub use privacy_gate::{arm_private_clipboard, disarm_private_clipboard};

use std::ffi::OsString;
use std::os::windows::ffi::OsStringExt;
use std::sync::atomic::{AtomicIsize, Ordering};
use std::sync::mpsc::{self, Sender};
use std::thread;
use std::time::Duration;

use orava_core::{PlatformError, RawClip, WatchHandle};
use windows::Win32::Foundation::{
    CloseHandle, GetLastError, GlobalFree, HANDLE, HGLOBAL, HWND, LPARAM, LRESULT, SetLastError,
    WIN32_ERROR, WPARAM,
};
use windows::Win32::System::DataExchange::{
    AddClipboardFormatListener, CloseClipboard, EmptyClipboard, EnumClipboardFormats,
    GetClipboardData, GetClipboardFormatNameW, GetClipboardOwner, GetClipboardSequenceNumber,
    OpenClipboard, RegisterClipboardFormatW, RemoveClipboardFormatListener, SetClipboardData,
};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::System::Memory::{
    GMEM_MOVEABLE, GlobalAlloc, GlobalLock, GlobalSize, GlobalUnlock,
};
use windows::Win32::System::Threading::{
    OpenProcess, PROCESS_NAME_WIN32, PROCESS_QUERY_LIMITED_INFORMATION, QueryFullProcessImageNameW,
};
use windows::Win32::UI::Input::KeyboardAndMouse::{
    INPUT, INPUT_0, INPUT_KEYBOARD, KEYBDINPUT, KEYEVENTF_KEYUP, SendInput, VIRTUAL_KEY,
    VK_CONTROL, VK_V,
};
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DefWindowProcW, DestroyWindow, DispatchMessageW, GWLP_USERDATA,
    GetForegroundWindow, GetMessageW, GetWindowLongPtrW, GetWindowThreadProcessId, HWND_MESSAGE,
    MSG, PostMessageW, PostQuitMessage, RegisterClassW, SetForegroundWindow, SetWindowLongPtrW,
    TranslateMessage, WINDOW_EX_STYLE, WINDOW_STYLE, WM_CLIPBOARDUPDATE, WM_CLOSE, WM_DESTROY,
    WNDCLASSW,
};
use windows::core::{PCWSTR, w};

use crate::codec::{current_unix_ms, read_formats};
use crate::parse::{WIN_CAN_INCLUDE_HISTORY, extract_process_name, is_sensitive_format_name};

struct WatcherState {
    tx: Sender<RawClip>,
}

/// 启动 Windows 剪贴板监听线程，返回 drop 时自动停止的 [`WatchHandle`]。
pub fn start_watcher(tx: Sender<RawClip>) -> Result<WatchHandle, PlatformError> {
    let (ready_tx, ready_rx) = mpsc::channel::<Result<isize, PlatformError>>();

    let join = thread::Builder::new()
        .name("orava-win-clipboard".to_owned())
        .spawn(move || run_message_loop(tx, ready_tx))
        .map_err(|e| PlatformError::WatchFailed(e.to_string()))?;

    let hwnd_raw = ready_rx.recv().map_err(|_| {
        PlatformError::WatchFailed("watcher thread exited before ready".to_owned())
    })??;

    Ok(WatchHandle::new(move || {
        // SAFETY: `hwnd_raw` 是本模块刚创建的只收消息窗口句柄，PostMessageW 线程安全，
        // 即使窗口已关闭也只会返回错误，不会造成未定义行为。
        unsafe {
            let hwnd = HWND(hwnd_raw as *mut _);
            let _ = PostMessageW(Some(hwnd), WM_CLOSE, WPARAM(0), LPARAM(0));
        }
        let _ = join.join();
    }))
}

fn run_message_loop(tx: Sender<RawClip>, ready_tx: Sender<Result<isize, PlatformError>>) {
    let class_name = w!("OravaClipboardListenerWindow");

    // SAFETY: GetModuleHandleW(None) 返回当前进程模块句柄；RegisterClassW 使用静态宽字符串类名与合法 wndproc。
    let hinstance = match unsafe { GetModuleHandleW(None) } {
        Ok(h) => h,
        Err(e) => {
            let _ = ready_tx.send(Err(PlatformError::WatchFailed(e.to_string())));
            return;
        }
    };

    let wc = WNDCLASSW {
        lpfnWndProc: Some(wnd_proc),
        hInstance: hinstance.into(),
        lpszClassName: class_name,
        ..Default::default()
    };

    // 重复注册同一窗口类会返回 0（ERROR_CLASS_ALREADY_EXISTS），可安全忽略
    // SAFETY: `wc` 结构体字段全部初始化且 `class_name` 生命周期覆盖整个进程。
    unsafe {
        RegisterClassW(&wc);
    }

    // SAFETY: 创建仅收消息的隐藏窗口（HWND_MESSAGE），不显示也不参与桌面焦点。
    let hwnd = match unsafe {
        CreateWindowExW(
            WINDOW_EX_STYLE(0),
            class_name,
            PCWSTR::null(),
            WINDOW_STYLE(0),
            0,
            0,
            0,
            0,
            Some(HWND_MESSAGE),
            None,
            Some(hinstance.into()),
            None,
        )
    } {
        Ok(h) => h,
        Err(e) => {
            let _ = ready_tx.send(Err(PlatformError::WatchFailed(e.to_string())));
            return;
        }
    };

    let state_ptr = Box::into_raw(Box::new(WatcherState { tx }));

    // SAFETY: 将堆分配的 WatcherState 指针绑定到当前窗口的 GWLP_USERDATA，
    // 并在消息循环结束后由本线程统一 Box::from_raw 释放，保证无悬垂与双释放。
    unsafe {
        SetWindowLongPtrW(hwnd, GWLP_USERDATA, state_ptr as isize);
    }

    // SAFETY: `hwnd` 为当前线程创建的有效窗口句柄。
    if let Err(e) = unsafe { AddClipboardFormatListener(hwnd) } {
        // SAFETY: 清理刚创建的窗口与堆状态。
        unsafe {
            SetWindowLongPtrW(hwnd, GWLP_USERDATA, 0);
            drop(Box::from_raw(state_ptr));
            let _ = DestroyWindow(hwnd);
        }
        let _ = ready_tx.send(Err(PlatformError::WatchFailed(e.to_string())));
        return;
    }

    let _ = ready_tx.send(Ok(hwnd.0 as isize));

    let mut msg = MSG::default();
    // SAFETY: 标准 Win32 消息循环；仅在本线程消费与当前隐藏窗口相关的消息。
    unsafe {
        while GetMessageW(&mut msg, None, 0, 0).as_bool() {
            let _ = TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }

        let _ = RemoveClipboardFormatListener(hwnd);
        SetWindowLongPtrW(hwnd, GWLP_USERDATA, 0);
        drop(Box::from_raw(state_ptr));
    }
}

unsafe extern "system" fn wnd_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    match msg {
        WM_CLIPBOARDUPDATE => {
            // SAFETY: GWLP_USERDATA 仅由同一监听线程写入并在消息循环结束后释放，此处读取只读有效。
            let ptr = unsafe { GetWindowLongPtrW(hwnd, GWLP_USERDATA) } as *const WatcherState;
            if !ptr.is_null() {
                let state = unsafe { &*ptr };
                handle_clipboard_update(&state.tx);
            }
            LRESULT(0)
        }
        WM_CLOSE => {
            // SAFETY: 触发窗口销毁并随后在 WM_DESTROY 退出消息循环。
            let _ = unsafe { DestroyWindow(hwnd) };
            LRESULT(0)
        }
        WM_DESTROY => {
            // SAFETY: 通知当前监听线程的 GetMessageW 退出。
            unsafe { PostQuitMessage(0) };
            LRESULT(0)
        }
        _ => {
            // SAFETY: 未处理消息转发给默认窗口过程。
            unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) }
        }
    }
}

fn handle_clipboard_update(tx: &Sender<RawClip>) {
    // 稍微让出 15ms，避免与写入方刚刚结束的 CloseClipboard 竞争锁
    thread::sleep(Duration::from_millis(15));
    let sequence = clipboard_sequence();
    if privacy_gate::suppressed(sequence) {
        return;
    }
    let captured_at_ms = current_unix_ms();
    let is_sensitive = inspect_windows_sensitive();
    let source_app = inspect_source_app();

    // 敏感内容不再读取剪贴板原文，直接上送空格式 + is_sensitive = true 由 core 跳过
    if is_sensitive {
        let _ = tx.send(RawClip {
            formats: Vec::new(),
            source_app,
            is_sensitive: true,
            captured_at_ms,
        });
        return;
    }

    // 剪贴板可能被源应用短暂持有，遇到读取失败时做最多 2 次短退避重试
    for attempt in 0..3 {
        match read_formats() {
            Ok(formats) if !formats.is_empty() => {
                if !privacy_gate::can_publish(sequence, clipboard_sequence()) {
                    return;
                }
                let _ = tx.send(RawClip {
                    formats,
                    source_app,
                    is_sensitive: false,
                    captured_at_ms,
                });
                return;
            }
            Ok(_) => return,
            Err(err) => {
                if attempt < 2 {
                    thread::sleep(Duration::from_millis(25));
                } else {
                    tracing::warn!(error = %err, "failed to read Windows clipboard after retries");
                }
            }
        }
    }
}

/// 枚举当前剪贴板注册格式，检测密码管理器与 Windows 剪贴板历史排除标记。
fn inspect_windows_sensitive() -> bool {
    // SAFETY: 短暂打开剪贴板枚举格式名，并在返回前保证调用 CloseClipboard。
    unsafe {
        if OpenClipboard(None).is_err() {
            return true;
        }
        let mut sensitive = false;
        let mut fmt = EnumClipboardFormats(0);
        let mut name_buf = [0u16; 256];

        while fmt != 0 {
            let len = GetClipboardFormatNameW(fmt, &mut name_buf);
            if len > 0 {
                let name = String::from_utf16_lossy(&name_buf[..len as usize]);
                if is_sensitive_format_name(&name) {
                    sensitive = true;
                    break;
                }
                if name.eq_ignore_ascii_case(WIN_CAN_INCLUDE_HISTORY)
                    || name.eq_ignore_ascii_case("CanUploadToCloudClipboard")
                {
                    sensitive = policy_dword_is_excluded(fmt).unwrap_or(true);
                    if sensitive {
                        break;
                    }
                }
            }
            fmt = EnumClipboardFormats(fmt);
        }

        let _ = CloseClipboard();
        sensitive
    }
}

/// 通过剪贴板所有者窗口（退化为当前前台窗口）获取来源进程名。
fn inspect_source_app() -> Option<String> {
    // SAFETY: 仅查询窗口所属进程 ID 与镜像路径，并在读取后立即关闭进程句柄。
    unsafe {
        let owner = GetClipboardOwner().ok().filter(|h| !h.0.is_null());
        let hwnd = owner.unwrap_or_else(|| GetForegroundWindow());
        inspect_app_for_hwnd(hwnd)
    }
}

fn inspect_app_for_hwnd(hwnd: HWND) -> Option<String> {
    // SAFETY: OS validates the HWND. The process handle is closed before return.
    unsafe {
        if hwnd.0.is_null() {
            return None;
        }

        let mut pid = 0u32;
        GetWindowThreadProcessId(hwnd, Some(&mut pid));
        if pid == 0 {
            return None;
        }

        let proc_handle = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid).ok()?;
        let mut buf = [0u16; 1024];
        let mut len = buf.len() as u32;
        let ok = QueryFullProcessImageNameW(
            proc_handle,
            PROCESS_NAME_WIN32,
            windows::core::PWSTR(buf.as_mut_ptr()),
            &mut len,
        )
        .is_ok();
        let _ = CloseHandle(proc_handle);

        if !ok || len == 0 {
            return None;
        }
        let path = OsString::from_wide(&buf[..len as usize])
            .to_string_lossy()
            .into_owned();
        extract_process_name(&path)
    }
}

/// Windows 自动回贴器：呼出面板前记住前台窗口，回贴时归还焦点并模拟 `Ctrl+V`。
const MAX_PRIVATE_UTF8: usize = 16 * 1024;
const CF_UNICODETEXT: u32 = 13;

pub(super) fn clipboard_sequence() -> u32 {
    // SAFETY: the sequence API does not take any caller-owned pointers.
    unsafe { GetClipboardSequenceNumber() }
}

pub(super) fn with_open_clipboard<T>(f: impl FnOnce() -> Option<T>) -> Option<T> {
    struct Close;
    impl Drop for Close {
        fn drop(&mut self) {
            // SAFETY: created only after successful OpenClipboard on this thread.
            let _ = unsafe { CloseClipboard() };
        }
    }
    // SAFETY: this read-only query takes no window handle.
    unsafe {
        OpenClipboard(None).ok()?;
    }
    let _close = Close;
    f()
}

fn policy_dword_is_excluded(format: u32) -> Option<bool> {
    // SAFETY: caller holds the clipboard. The first four bytes of a handle
    // of at least four bytes belong to a locked clipboard DWORD allocation.
    unsafe {
        let raw = GetClipboardData(format).ok()?;
        let handle = HGLOBAL(raw.0);
        if GlobalSize(handle) < 4 {
            return None;
        }
        let ptr = GlobalLock(handle);
        if ptr.is_null() {
            return None;
        }
        let bytes = std::slice::from_raw_parts(ptr.cast::<u8>(), 4);
        let allowed = u32::from_le_bytes(bytes.try_into().ok()?);
        let _ = GlobalUnlock(handle);
        // Unknown data is invalid: this documented DWORD is either 0 or 1.
        match allowed {
            0 => Some(true),
            1 => Some(false),
            _ => None,
        }
    }
}

fn inspect_private_owner(sequence: u32) -> Option<String> {
    if sequence == 0 || clipboard_sequence() != sequence {
        return None;
    }
    // SAFETY: called with the clipboard open on the current thread. Only native metadata
    // and fixed-size policy DWORDs are inspected here; Unicode content is not opened.
    unsafe {
        let owner = GetClipboardOwner().ok().filter(|h| !h.0.is_null())?;
        let mut pid = 0;
        GetWindowThreadProcessId(owner, Some(&mut pid));
        if pid == 0 || pid == std::process::id() {
            return None;
        }
        let app = inspect_app_for_hwnd(owner)?;
        let mut last = 0;
        let mut text = false;
        loop {
            SetLastError(WIN32_ERROR(0));
            let next = EnumClipboardFormats(last);
            if next == 0 {
                if GetLastError().0 != 0 {
                    return None;
                }
                break;
            }
            last = next;
            if next == CF_UNICODETEXT {
                text = true;
            }
            if next < 0xC000 {
                continue;
            }
            let mut buf = [0u16; 256];
            let n = GetClipboardFormatNameW(next, &mut buf);
            if n <= 0 {
                return None;
            }
            let name = String::from_utf16(&buf[..n as usize]).ok()?;
            if is_sensitive_format_name(&name) {
                return None;
            }
            if (name.eq_ignore_ascii_case(WIN_CAN_INCLUDE_HISTORY)
                || name.eq_ignore_ascii_case("CanUploadToCloudClipboard"))
                && policy_dword_is_excluded(next)?
            {
                return None;
            }
        }
        (text && clipboard_sequence() == sequence).then_some(app)
    }
}

pub fn prepare_private_clipboard(
    baseline: u32,
    source_allowed: impl FnOnce(&str) -> bool,
) -> Option<u32> {
    with_open_clipboard(|| {
        let sequence = clipboard_sequence();
        if !privacy_gate::authorizes(sequence, baseline) {
            return None;
        }
        let app = inspect_private_owner(sequence)?;
        source_allowed(&app).then_some(sequence)
    })
}

pub fn read_private_clipboard(
    baseline: u32,
    sequence: u32,
    source_allowed: impl FnOnce(&str) -> bool,
) -> Option<String> {
    with_open_clipboard(|| {
        if !privacy_gate::authorizes(sequence, baseline) {
            return None;
        }
        let app = inspect_private_owner(sequence)?;
        if !source_allowed(&app) {
            return None;
        }
        // SAFETY: scoped locked HGLOBAL, bounded UTF-16 read before release. Reject rather
        // than truncating oversized input. No clipboard contents enter the normal watcher.
        let text = unsafe {
            let raw = GetClipboardData(CF_UNICODETEXT).ok()?;
            let handle = windows::Win32::Foundation::HGLOBAL(raw.0);
            let count = GlobalSize(handle) / 2;
            if count == 0 || count > MAX_PRIVATE_UTF8 + 1 {
                return None;
            }
            let ptr = GlobalLock(handle);
            if ptr.is_null() {
                return None;
            }
            let units = std::slice::from_raw_parts(ptr.cast::<u16>(), count);
            let text = units
                .iter()
                .position(|u| *u == 0)
                .and_then(|end| String::from_utf16(&units[..end]).ok());
            let _ = GlobalUnlock(handle);
            text?
        };
        (clipboard_sequence() == sequence && !text.is_empty() && text.len() <= MAX_PRIVATE_UTF8)
            .then_some(text)
    })
}

pub fn write_private_clipboard(hwnd: isize, text: &str) -> Option<()> {
    if hwnd == 0 || text.is_empty() || text.len() > MAX_PRIVATE_UTF8 || text.contains('\0') {
        return None;
    }
    struct OwnedGlobal(HGLOBAL);
    impl OwnedGlobal {
        fn from_bytes(bytes: &[u8]) -> Option<Self> {
            // SAFETY: allocation is owned by this RAII wrapper until successfully transferred.
            unsafe {
                let handle = Self(GlobalAlloc(GMEM_MOVEABLE, bytes.len()).ok()?);
                let dst = GlobalLock(handle.0);
                if dst.is_null() {
                    return None;
                }
                std::ptr::copy_nonoverlapping(bytes.as_ptr(), dst.cast::<u8>(), bytes.len());
                let _ = GlobalUnlock(handle.0);
                Some(handle)
            }
        }
        fn transfer(mut self, format: u32) -> Option<()> {
            // SAFETY: clipboard is held by caller and handle is a movable global allocation.
            unsafe {
                SetClipboardData(format, Some(HANDLE(self.0.0))).ok()?;
            }
            self.0 = HGLOBAL::default();
            Some(())
        }
    }
    impl Drop for OwnedGlobal {
        fn drop(&mut self) {
            if !self.0.0.is_null() {
                // SAFETY: this allocation was never transferred to the clipboard.
                let _ = unsafe { GlobalFree(Some(self.0)) };
            }
        }
    }
    struct ClipboardWriteLock;
    impl Drop for ClipboardWriteLock {
        fn drop(&mut self) {
            let _ = unsafe { CloseClipboard() };
        }
    }
    // SAFETY: these are static, NUL-terminated format names.
    let markers = unsafe {
        [
            RegisterClipboardFormatW(w!("ExcludeClipboardContentFromMonitorProcessing")),
            RegisterClipboardFormatW(w!("CanIncludeInClipboardHistory")),
            RegisterClipboardFormatW(w!("CanUploadToCloudClipboard")),
        ]
    };
    if markers.contains(&0) {
        return None;
    }
    let buffers = [
        OwnedGlobal::from_bytes(&[0; 4])?,
        OwnedGlobal::from_bytes(&[0; 4])?,
        OwnedGlobal::from_bytes(&[0; 4])?,
    ];
    let units: Vec<u16> = text.encode_utf16().chain(std::iter::once(0)).collect();
    // SAFETY: initialized UTF-16 units exactly cover this byte slice.
    let bytes = unsafe { std::slice::from_raw_parts(units.as_ptr().cast::<u8>(), units.len() * 2) };
    let payload = OwnedGlobal::from_bytes(bytes)?;
    // SAFETY: hwnd is supplied by the native Tauri window, and allocation has already completed.
    unsafe {
        OpenClipboard(Some(HWND(hwnd as *mut _))).ok()?;
    }
    let _closed = ClipboardWriteLock;
    unsafe {
        EmptyClipboard().ok()?;
    }
    // Never publish text if any mandatory marker could not be attached; other readers
    // cannot open this clipboard until all formats have been installed and we close it.
    for (format, value) in markers.into_iter().zip(buffers) {
        value.transfer(format)?;
    }
    payload.transfer(CF_UNICODETEXT)
}

#[derive(Default)]
pub struct WindowsPaster {
    target_hwnd: AtomicIsize,
}

impl WindowsPaster {
    pub fn remember_target(&self) {
        // SAFETY: GetForegroundWindow 无前置安全条件。
        let hwnd = unsafe { GetForegroundWindow() };
        if !hwnd.0.is_null() {
            self.target_hwnd.store(hwnd.0 as isize, Ordering::SeqCst);
        }
    }

    pub fn paste_into_target(&self) -> Result<(), PlatformError> {
        let raw = self.target_hwnd.load(Ordering::SeqCst);
        if raw != 0 {
            // SAFETY: SetForegroundWindow 对失效句柄只会返回 false，不会引发 UB。
            unsafe {
                let _ = SetForegroundWindow(HWND(raw as *mut _));
            }
            thread::sleep(Duration::from_millis(40));
        }

        let inputs = [
            key_input(VK_CONTROL, false),
            key_input(VK_V, false),
            key_input(VK_V, true),
            key_input(VK_CONTROL, true),
        ];

        // SAFETY: `inputs` 为合法的栈上固定数组，大小与 `INPUT` 结构体尺寸严格匹配。
        let sent = unsafe {
            SendInput(
                &inputs,
                i32::try_from(std::mem::size_of::<INPUT>()).unwrap_or(0),
            )
        };
        if sent != u32::try_from(inputs.len()).unwrap_or(0) {
            return Err(PlatformError::PasteFailed(
                "SendInput did not inject all Ctrl+V events".to_owned(),
            ));
        }
        Ok(())
    }
}

fn key_input(vk: VIRTUAL_KEY, key_up: bool) -> INPUT {
    INPUT {
        r#type: INPUT_KEYBOARD,
        Anonymous: INPUT_0 {
            ki: KEYBDINPUT {
                wVk: vk,
                wScan: 0,
                dwFlags: if key_up {
                    KEYEVENTF_KEYUP
                } else {
                    Default::default()
                },
                time: 0,
                dwExtraInfo: 0,
            },
        },
    }
}
