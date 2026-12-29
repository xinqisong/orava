//! Windows 平台剪贴板监听（`AddClipboardFormatListener` 隐藏消息窗口）、敏感格式识别、
//! 来源进程采集与自动回贴（`SetForegroundWindow` + `SendInput` Ctrl+V）。

#![allow(unsafe_code)]

pub(crate) mod image_clipboard;
pub(crate) mod recording;
pub(crate) mod screenshot;
pub(crate) mod scroll_capture;

#[cfg(test)]
pub(crate) fn test_registry_root() -> windows::Win32::System::Registry::HKEY {
    use windows::Win32::System::Registry::{
        HKEY, KEY_ALL_ACCESS, REG_PROCESS_APPKEY, RegCloseKey, RegLoadAppKeyW,
    };
    struct Hive {
        root: HKEY,
        _dir: tempfile::TempDir,
    }
    impl Drop for Hive {
        fn drop(&mut self) {
            // SAFETY: 只关闭本线程 RegLoadAppKeyW 成功返回的私有句柄，再由 TempDir 回收文件。
            let _ = unsafe { RegCloseKey(self.root) };
        }
    }
    thread_local! {
        static HIVE: Hive = {
            let dir = tempfile::tempdir().unwrap_or_else(|e| panic!("registry tempdir: {e}"));
            let path = windows::core::HSTRING::from(dir.path().join("test.hiv").as_os_str());
            let mut root = HKEY::default();
            // SAFETY: 私有临时目录下不存在的文件，输出句柄由本线程 Hive 持有。失败时禁止回退 HKCU。
            let result = unsafe {
                RegLoadAppKeyW(&path, &mut root, KEY_ALL_ACCESS.0, REG_PROCESS_APPKEY, None)
            };
            assert_eq!(result, windows::Win32::Foundation::ERROR_SUCCESS);
            Hive { root, _dir: dir }
        };
    }
    HIVE.with(|h| h.root)
}

use std::ffi::OsString;
use std::os::windows::ffi::OsStringExt;
use std::sync::atomic::{AtomicIsize, Ordering};
use std::sync::mpsc::{self, Sender};
use std::thread;
use std::time::Duration;

use orava_core::{PlatformError, RawClip, WatchHandle};
use windows::Win32::Foundation::{CloseHandle, HGLOBAL, HWND, LPARAM, LRESULT, WPARAM};
use windows::Win32::System::DataExchange::{
    AddClipboardFormatListener, CloseClipboard, EnumClipboardFormats, GetClipboardData,
    GetClipboardFormatNameW, GetClipboardOwner, GetClipboardSequenceNumber, OpenClipboard,
    RemoveClipboardFormatListener,
};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::System::Memory::{GlobalLock, GlobalSize, GlobalUnlock};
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

    image_clipboard::attach(hwnd);
    let _ = ready_tx.send(Ok(hwnd.0 as isize));

    let mut msg = MSG::default();
    // SAFETY: 标准 Win32 消息循环；仅在本线程消费与当前隐藏窗口相关的消息。
    unsafe {
        while GetMessageW(&mut msg, None, 0, 0).as_bool() {
            let _ = TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }

        image_clipboard::detach(hwnd);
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
                // SAFETY: 上述非空指针来自监听器持有的 Box，当前回调返回前不会释放。
                let state = unsafe { &*ptr };
                handle_clipboard_update(hwnd, &state.tx);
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

fn handle_clipboard_update(hwnd: HWND, tx: &Sender<RawClip>) {
    // 稍微让出 15ms，避免与写入方刚刚结束的 CloseClipboard 竞争锁
    thread::sleep(Duration::from_millis(15));
    let sequence = clipboard_sequence();
    if sequence == 0 || image_clipboard::is_own_write(hwnd, sequence) {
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
                if sequence != clipboard_sequence() {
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

fn clipboard_sequence() -> u32 {
    // SAFETY: the sequence API does not take any caller-owned pointers.
    unsafe { GetClipboardSequenceNumber() }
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
        if raw == 0 {
            return Err(PlatformError::PasteFailed(
                "no previous foreground window".to_owned(),
            ));
        }
        let expected = HWND(raw as *mut _);
        // SAFETY: passive query plus best-effort focus of the remembered HWND. Failure sends no keys.
        if unsafe { GetForegroundWindow() } != expected {
            // SAFETY: 仅请求激活先前记录的窗口，失效句柄由系统拒绝，后续再次核对前台。
            unsafe {
                let _ = SetForegroundWindow(expected);
            }
            let started = std::time::Instant::now();
            // SAFETY: 无参查询前台句柄，只用于相等性比较。
            while unsafe { GetForegroundWindow() } != expected {
                if started.elapsed() >= Duration::from_millis(40) {
                    return Err(PlatformError::PasteFailed(
                        "previous window did not regain focus".to_owned(),
                    ));
                }
                thread::sleep(Duration::from_millis(4));
            }
        }

        send_paste(expected)
    }
}

pub(crate) fn send_paste(expected: HWND) -> Result<(), PlatformError> {
    if !crate::dock::can_inject_into(expected) {
        return Err(PlatformError::PasteFailed(
            "target window requires elevation (UIPI)".to_owned(),
        ));
    }

    let inputs = [
        key_input(VK_CONTROL, false),
        key_input(VK_V, false),
        key_input(VK_V, true),
        key_input(VK_CONTROL, true),
    ];

    // SAFETY: final foreground comparison immediately before injection.
    if unsafe { GetForegroundWindow() } != expected {
        return Err(PlatformError::PasteFailed(
            "foreground window changed before paste".to_owned(),
        ));
    }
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
