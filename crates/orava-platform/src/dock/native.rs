#![allow(unsafe_code)]

use super::{Placement, Rect, fullscreen, resolve_target_hwnd, uipi_blocks};
use std::{
    cell::RefCell,
    sync::atomic::{AtomicIsize, Ordering::SeqCst},
    time::{Duration, Instant},
};
use windows::Win32::{
    Foundation::*,
    Graphics::Gdi::*,
    Security::{
        GetSidSubAuthority, GetSidSubAuthorityCount, GetTokenInformation, TOKEN_MANDATORY_LABEL,
        TOKEN_QUERY, TokenIntegrityLevel, TokenUIAccess,
    },
    System::Threading::{
        GetCurrentProcess, GetCurrentProcessId, OpenProcess, OpenProcessToken,
        PROCESS_QUERY_LIMITED_INFORMATION,
    },
    UI::{
        Accessibility::{HWINEVENTHOOK, SetWinEventHook, UnhookWinEvent},
        Input::KeyboardAndMouse::{GetAsyncKeyState, VK_LBUTTON, VK_SHIFT},
        Shell::{DefSubclassProc, RemoveWindowSubclass, SetWindowSubclass},
        WindowsAndMessaging::*,
    },
};

const SUBCLASS_DOCK_ID: usize = 2;
const SUBCLASS_CHILD_ID: usize = 3;

struct Watch {
    hooks: Vec<HWINEVENTHOOK>,
    notify: std::sync::Arc<dyn Fn(bool) + Send + Sync>,
}

impl Drop for Watch {
    fn drop(&mut self) {
        for hook in self.hooks.drain(..) {
            // SAFETY: WATCH 为 thread_local，Drop 仅在安装钩子的 UI 线程执行。
            unsafe {
                let _ = UnhookWinEvent(hook);
            }
        }
    }
}

struct OwnedHandle(HANDLE);

impl Drop for OwnedHandle {
    fn drop(&mut self) {
        if !self.0.is_invalid() && !self.0.0.is_null() {
            // SAFETY: 句柄由本模块通过 OpenProcess / OpenProcessToken 独占获取且只关闭一次。
            unsafe {
                let _ = CloseHandle(self.0);
            }
        }
    }
}

thread_local! {
    static WATCH: RefCell<Option<Watch>> = const { RefCell::new(None) };
}

static DOCK_HWND: AtomicIsize = AtomicIsize::new(0);
static LAST_EXTERNAL_TARGET: AtomicIsize = AtomicIsize::new(0);

pub fn supported() -> bool {
    true
}

pub fn dragging() -> bool {
    // SAFETY: 仅读取鼠标左键高位状态，无副作用。
    unsafe { GetAsyncKeyState(VK_LBUTTON.0.into()) < 0 }
}

pub fn cursor_pos() -> Option<(i32, i32)> {
    let mut point = POINT::default();
    // SAFETY: 传入栈上可写 POINT 结构体，仅查询系统指针物理坐标。
    unsafe { GetCursorPos(&mut point) }
        .ok()
        .map(|()| (point.x, point.y))
}

pub fn window_rect(raw: isize) -> Option<Rect> {
    if raw == 0 {
        return None;
    }
    let mut rect = RECT::default();
    // SAFETY: 传入栈上可写 RECT 结构体，仅查询窗口当前物理屏幕矩形。
    unsafe { GetWindowRect(HWND(raw as *mut _), &mut rect) }
        .ok()
        .map(|()| Rect::new(rect.left, rect.top, rect.right, rect.bottom))
}

fn foreground_hwnd() -> HWND {
    // SAFETY: 仅查询系统前台窗口句柄，不持有资源。
    unsafe { GetForegroundWindow() }
}

fn is_dock_window(hwnd: HWND, dock_hwnd: isize) -> bool {
    if dock_hwnd == 0 || hwnd.0.is_null() {
        return false;
    }
    if hwnd.0 as isize == dock_hwnd {
        return true;
    }
    // SAFETY: GetAncestor 仅查询窗口所属顶层根句柄，不修改窗口状态。
    let root = unsafe { GetAncestor(hwnd, GA_ROOT) };
    root.0 as isize == dock_hwnd
}

fn record_external_target(hwnd: HWND) {
    let dock_hwnd = DOCK_HWND.load(SeqCst);
    if !hwnd.0.is_null() && !is_dock_window(hwnd, dock_hwnd) {
        LAST_EXTERNAL_TARGET.store(hwnd.0 as isize, SeqCst);
    }
}

fn token_integrity_level(token: HANDLE) -> Option<u32> {
    let mut needed = 0u32;
    // SAFETY: 首次调用仅探测所需缓冲区大小。
    let _ = unsafe { GetTokenInformation(token, TokenIntegrityLevel, None, 0, &mut needed) };
    if needed < size_of::<TOKEN_MANDATORY_LABEL>() as u32 {
        return None;
    }
    let mut buf = vec![0u8; needed as usize];
    // SAFETY: buf 长度为 needed 字节且保持存活至读取完毕。
    unsafe {
        GetTokenInformation(
            token,
            TokenIntegrityLevel,
            Some(buf.as_mut_ptr().cast()),
            needed,
            &mut needed,
        )
    }
    .ok()?;
    // SAFETY: GetTokenInformation 成功填充了对齐的 TOKEN_MANDATORY_LABEL 头部与 SID 缓冲。
    let label = unsafe { &*(buf.as_ptr().cast::<TOKEN_MANDATORY_LABEL>()) };
    let sid = label.Label.Sid;
    if sid.0.is_null() {
        return None;
    }
    // SAFETY: sid 指向 buf 中由系统填充的有效 SID；索引检查保证不越界。
    unsafe {
        let count_ptr = GetSidSubAuthorityCount(sid);
        if count_ptr.is_null() || *count_ptr == 0 {
            return None;
        }
        let sub_ptr = GetSidSubAuthority(sid, u32::from(*count_ptr - 1));
        if sub_ptr.is_null() {
            return None;
        }
        Some(*sub_ptr)
    }
}

fn token_has_ui_access(token: HANDLE) -> bool {
    let mut value = 0u32;
    let mut returned = 0u32;
    // SAFETY: 传入栈上 4 字节 DWORD 缓冲读取当前进程令牌的 UIAccess 标志。
    unsafe {
        GetTokenInformation(
            token,
            TokenUIAccess,
            Some((&raw mut value).cast()),
            size_of::<u32>() as u32,
            &mut returned,
        )
    }
    .is_ok()
        && value != 0
}

/// 检查当前进程是否允许向目标窗口注入按键（检测 Windows UIPI 提权拦截）。
pub(crate) fn can_inject_into(target: HWND) -> bool {
    if target.0.is_null() {
        return false;
    }
    let mut target_pid = 0u32;
    // SAFETY: 仅查询目标窗口归属进程 ID。
    let thread = unsafe { GetWindowThreadProcessId(target, Some(&mut target_pid)) };
    if thread == 0 || target_pid == 0 {
        return false;
    }
    // SAFETY: 查询当前进程 ID，无副作用。
    let current_pid = unsafe { GetCurrentProcessId() };
    if target_pid == current_pid {
        return true;
    }

    let mut current_token_raw = HANDLE::default();
    // SAFETY: 打开当前进程只读查询令牌，返回后交给 OwnedHandle 自动关闭。
    if unsafe { OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut current_token_raw) }
        .is_err()
    {
        return true;
    }
    let current_token = OwnedHandle(current_token_raw);
    if token_has_ui_access(current_token.0) {
        return true;
    }
    let Some(current_il) = token_integrity_level(current_token.0) else {
        return true;
    };

    // SAFETY: 以最小查询权限打开目标进程；若被高完整性或受保护进程拒绝，说明 UIPI 也会阻断按键注入。
    let Ok(target_proc_raw) =
        (unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, target_pid) })
    else {
        return false;
    };
    let target_proc = OwnedHandle(target_proc_raw);

    let mut target_token_raw = HANDLE::default();
    // SAFETY: 打开目标进程只读令牌以查询其完整性级别；拒绝访问时保守视为受 UIPI 保护。
    if unsafe { OpenProcessToken(target_proc.0, TOKEN_QUERY, &mut target_token_raw) }.is_err() {
        return false;
    }
    let target_token = OwnedHandle(target_token_raw);
    let Some(target_il) = token_integrity_level(target_token.0) else {
        return false;
    };

    !uipi_blocks(current_il, target_il, false)
}

pub fn paste(dock_hwnd: isize) -> bool {
    let fg = foreground_hwnd();
    let current_for_resolve = if is_dock_window(fg, dock_hwnd) {
        0
    } else {
        fg.0 as isize
    };
    let Some(expected_raw) = resolve_target_hwnd(
        current_for_resolve,
        dock_hwnd,
        LAST_EXTERNAL_TARGET.load(SeqCst),
    ) else {
        return false;
    };
    let expected = HWND(expected_raw as *mut _);
    // SAFETY: 校验目标窗口句柄依然有效。
    if !unsafe { IsWindow(Some(expected)) }.as_bool() || is_dock_window(expected, dock_hwnd) {
        return false;
    }

    // 若点击 WebView2 瞬间导致悬浮窗意外短暂激活，先将焦点还回原前台窗口。
    if foreground_hwnd() != expected {
        // SAFETY: 仅在目标已确认非悬浮窗自身时尝试恢复原外部窗口焦点。
        unsafe {
            let _ = SetForegroundWindow(expected);
        }
        let started = Instant::now();
        while foreground_hwnd() != expected {
            if started.elapsed() >= Duration::from_millis(40) {
                return false;
            }
            std::thread::sleep(Duration::from_millis(4));
        }
    }

    if !can_inject_into(expected) {
        return false;
    }

    // Shift 单击后等待物理键释放，超时只复制，绝不向其他窗口发送组合键。
    for _ in 0..60 {
        // SAFETY: 仅查询 Shift 键按下状态。
        if unsafe { GetAsyncKeyState(VK_SHIFT.0.into()) } >= 0 {
            return crate::windows::send_paste(expected).is_ok();
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    false
}

pub fn foreground_fullscreen() -> bool {
    // SAFETY: 查询系统句柄和边界；缓冲区均为栈内有效对象，窗口失效时返回 false。
    unsafe {
        let hwnd = GetForegroundWindow();
        if hwnd.0.is_null()
            || hwnd == GetShellWindow()
            || hwnd == GetDesktopWindow()
            || IsIconic(hwnd).as_bool()
        {
            return false;
        }
        let mut name = [0u16; 128];
        let len = GetClassNameW(hwnd, &mut name);
        let is_shell = matches!(
            String::from_utf16_lossy(&name[..len as usize]).as_str(),
            "Progman" | "WorkerW" | "Shell_TrayWnd" | "Shell_SecondaryTrayWnd"
        );
        let mut info = MONITORINFO {
            cbSize: size_of::<MONITORINFO>() as u32,
            ..Default::default()
        };
        let mut rect = RECT::default();
        if !GetMonitorInfoW(MonitorFromWindow(hwnd, MONITOR_DEFAULTTONEAREST), &mut info).as_bool()
            || GetWindowRect(hwnd, &mut rect).is_err()
        {
            return false;
        }
        let to_rect = |r: RECT| Rect::new(r.left, r.top, r.right, r.bottom);
        if IsZoomed(hwnd).as_bool() && GetWindowLongW(hwnd, GWL_STYLE) as u32 & WS_CAPTION.0 != 0 {
            return false;
        }
        fullscreen(to_rect(rect), to_rect(info.rcMonitor), is_shell)
    }
}

pub fn show(raw: isize, placement: Placement) -> bool {
    // SAFETY: 校验当前线程窗口所有权后仅更新几何和置顶状态，不激活窗口。
    crate::window_bounds::configure_dock(raw)
        && unsafe {
            SetWindowPos(
                HWND(raw as *mut _),
                Some(HWND_TOPMOST),
                placement.x,
                placement.y,
                placement.width,
                placement.height,
                SWP_NOACTIVATE | SWP_SHOWWINDOW | SWP_FRAMECHANGED,
            )
            .is_ok()
        }
}

fn notify(display: bool) {
    let cb = WATCH.with(|slot| slot.borrow().as_ref().map(|w| w.notify.clone()));
    if let Some(cb) = cb {
        let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| cb(display)));
    }
}

// SAFETY: 子窗口回调仅拦截鼠标激活消息并允许继续派发点击，销毁时注销自身子类。
unsafe extern "system" fn child_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
    id: usize,
    _: usize,
) -> LRESULT {
    match msg {
        WM_MOUSEACTIVATE => return LRESULT(MA_NOACTIVATE as isize),
        WM_NCDESTROY => {
            // SAFETY: 在所属 UI 线程注销当前子窗口的子类过程。
            unsafe {
                let _ = RemoveWindowSubclass(hwnd, Some(child_proc), id);
            }
        }
        _ => {}
    }
    // SAFETY: 参数不保留或解引用，按原样转交默认子类链。
    unsafe { DefSubclassProc(hwnd, msg, wparam, lparam) }
}

// SAFETY: EnumChildWindows 仅在同一 UI 线程枚举当前悬浮窗的子窗口，附加无激活子类。
unsafe extern "system" fn attach_child_subclass(hwnd: HWND, _: LPARAM) -> windows::core::BOOL {
    // SAFETY: hwnd 是当前悬浮窗的子窗口，SetWindowSubclass 支持幂等替换同 ID 子类。
    unsafe {
        let _ = SetWindowSubclass(hwnd, Some(child_proc), SUBCLASS_CHILD_ID, 0);
    }
    true.into()
}

fn attach_children(parent: HWND) {
    // SAFETY: parent 为当前线程拥有的悬浮窗顶层句柄，同步枚举期间不转移所有权。
    unsafe {
        let _ = EnumChildWindows(Some(parent), Some(attach_child_subclass), LPARAM(0));
    }
}

// SAFETY: WinEvent 回调仅比较标量和前台句柄，忽略控件和光标移动。
unsafe extern "system" fn event(
    _: HWINEVENTHOOK,
    event_id: u32,
    hwnd: HWND,
    obj: i32,
    _: i32,
    _: u32,
    _: u32,
) {
    if event_id == EVENT_SYSTEM_FOREGROUND {
        record_external_target(hwnd);
        notify(false);
    } else if obj == 0 && hwnd == foreground_hwnd() {
        notify(false);
    }
}

// SAFETY: 仅在所属窗口线程接收消息，参数按原样转交系统。
unsafe extern "system" fn proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
    id: usize,
    _: usize,
) -> LRESULT {
    match msg {
        WM_MOUSEACTIVATE => return LRESULT(MA_NOACTIVATE as isize),
        WM_PARENTNOTIFY => {
            if (wparam.0 & 0xFFFF) as u32 == WM_CREATE {
                attach_children(hwnd);
            }
        }
        WM_DISPLAYCHANGE | WM_DPICHANGED | WM_SETTINGCHANGE | WM_POWERBROADCAST => notify(true),
        WM_NCDESTROY => {
            let owns_watch = DOCK_HWND
                .compare_exchange(hwnd.0 as isize, 0, SeqCst, SeqCst)
                .is_ok();
            // SAFETY: 在注册线程移除自己的子类过程；Watch::drop 同步注销全部事件钩子。
            unsafe {
                let _ = RemoveWindowSubclass(hwnd, Some(proc), id);
            }
            if owns_watch {
                drop(WATCH.take());
            }
        }
        _ => {}
    }
    // SAFETY: 不保留或解引用消息参数。
    unsafe { DefSubclassProc(hwnd, msg, wparam, lparam) }
}

pub fn install(raw: isize, cb: impl Fn(bool) + Send + Sync + 'static) -> bool {
    if !crate::window_bounds::configure_dock(raw) {
        return false;
    }
    let hwnd = HWND(raw as *mut _);
    DOCK_HWND.store(raw, SeqCst);
    record_external_target(foreground_hwnd());
    // SAFETY: 已验证 HWND 归属；静态回调在安装线程执行，销毁时注销。
    unsafe {
        if !SetWindowSubclass(hwnd, Some(proc), SUBCLASS_DOCK_ID, 0).as_bool() {
            return false;
        }
        attach_children(hwnd);
        let mut hooks = Vec::new();
        for event_id in [EVENT_SYSTEM_FOREGROUND, EVENT_OBJECT_LOCATIONCHANGE] {
            let hook = SetWinEventHook(
                event_id,
                event_id,
                None,
                Some(event),
                0,
                0,
                WINEVENT_OUTOFCONTEXT,
            );
            if hook.is_invalid() {
                tracing::warn!("dock event hook unavailable");
            } else {
                hooks.push(hook);
            }
        }
        WATCH.set(Some(Watch {
            hooks,
            notify: std::sync::Arc::new(cb),
        }));
    }
    true
}

#[cfg(test)]
#[test]
fn native_dock_does_not_activate_and_never_pastes_to_self() {
    use windows::core::w;
    // SAFETY: 测试线程创建并销毁自己的静态窗口，不访问其他应用数据。
    unsafe {
        let hwnd = CreateWindowExW(
            WS_EX_TOPMOST,
            w!("STATIC"),
            None,
            WS_POPUP,
            0,
            0,
            22,
            52,
            None,
            None,
            None,
            None,
        )
        .unwrap();
        let before = foreground_hwnd();
        assert!(install(hwnd.0 as isize, |_| {}));
        assert!(show(
            hwnd.0 as isize,
            Placement {
                x: 0,
                y: 0,
                width: 384,
                height: 480,
                anchor: 240.0,
            }
        ));
        assert!(show(
            hwnd.0 as isize,
            Placement {
                x: 0,
                y: 0,
                width: 22,
                height: 52,
                anchor: 26.0,
            }
        ));
        let flags = WS_EX_NOACTIVATE | WS_EX_TOOLWINDOW | WS_EX_TOPMOST;
        assert_eq!(GetWindowLongW(hwnd, GWL_EXSTYLE) as u32 & flags.0, flags.0);
        assert_eq!(foreground_hwnd(), before);
        assert!(is_dock_window(hwnd, hwnd.0 as isize));
        assert!(!can_inject_into(HWND::default()));
        DestroyWindow(hwnd).unwrap();
    }
}
