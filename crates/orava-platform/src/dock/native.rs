#![allow(unsafe_code)]
use super::{Placement, fullscreen};
use std::cell::RefCell;
use windows::Win32::{
    Foundation::*,
    Graphics::Gdi::*,
    UI::{
        Accessibility::{HWINEVENTHOOK, SetWinEventHook, UnhookWinEvent},
        Input::KeyboardAndMouse::{GetAsyncKeyState, VK_LBUTTON, VK_SHIFT},
        Shell::{DefSubclassProc, RemoveWindowSubclass, SetWindowSubclass},
        WindowsAndMessaging::*,
    },
};
struct Watch {
    hooks: Vec<HWINEVENTHOOK>,
    notify: std::sync::Arc<dyn Fn(bool) + Send + Sync>,
}
thread_local! {static WATCH:RefCell<Option<Watch>>=const{RefCell::new(None)};}

pub fn dragging() -> bool {
    // SAFETY: 仅读取鼠标左键高位。
    unsafe { GetAsyncKeyState(VK_LBUTTON.0.into()) < 0 }
}
pub fn target() -> isize {
    // SAFETY: 仅查询系统前台句柄，不持有窗口资源。
    unsafe { GetForegroundWindow().0 as isize }
}
pub fn paste(expected: isize) -> bool {
    if expected == 0 {
        return false;
    }
    // Shift 单击后等待物理键释放，超时只复制，绝不向其他窗口发送组合键。
    for _ in 0..60 {
        // SAFETY: 仅查询 Shift 键按下状态。
        if unsafe { GetAsyncKeyState(VK_SHIFT.0.into()) } >= 0 {
            return crate::windows::send_paste(HWND(expected as *mut _)).is_ok();
        }
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
    false
}

pub fn foreground_fullscreen() -> bool {
    // SAFETY: 查询系统句柄和边界；缓冲区均为栈内有效对象，窗口失效时返回 false。
    unsafe {
        let h = GetForegroundWindow();
        if h.0.is_null()
            || h == GetShellWindow()
            || h == GetDesktopWindow()
            || IsIconic(h).as_bool()
        {
            return false;
        }
        let mut name = [0; 128];
        let len = GetClassNameW(h, &mut name);
        let shell = matches!(
            String::from_utf16_lossy(&name[..len as usize]).as_str(),
            "Progman" | "WorkerW" | "Shell_TrayWnd" | "Shell_SecondaryTrayWnd"
        );
        let mut info = MONITORINFO {
            cbSize: size_of::<MONITORINFO>() as u32,
            ..Default::default()
        };
        let mut rect = RECT::default();
        if !GetMonitorInfoW(MonitorFromWindow(h, MONITOR_DEFAULTTONEAREST), &mut info).as_bool()
            || GetWindowRect(h, &mut rect).is_err()
        {
            return false;
        }
        let bounds = |r: RECT| [r.left, r.top, r.right, r.bottom];
        if IsZoomed(h).as_bool() && GetWindowLongW(h, GWL_STYLE) as u32 & WS_CAPTION.0 != 0 {
            return false;
        }
        fullscreen(bounds(rect), bounds(info.rcMonitor), shell)
    }
}

pub fn show(raw: isize, p: Placement) -> bool {
    // SAFETY: 校验当前线程窗口所有权后仅更新几何和置顶状态，不激活窗口。
    crate::window_bounds::configure_dock(raw)
        && unsafe {
            SetWindowPos(
                HWND(raw as *mut _),
                Some(HWND_TOPMOST),
                p.x,
                p.y,
                p.width,
                p.height,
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
// SAFETY: WinEvent 回调仅比较标量和前台句柄，忽略控件和光标移动。
unsafe extern "system" fn event(
    _: HWINEVENTHOOK,
    e: u32,
    h: HWND,
    obj: i32,
    _: i32,
    _: u32,
    _: u32,
) {
    if e == EVENT_SYSTEM_FOREGROUND || (obj == 0 && h.0 as isize == target()) {
        notify(false);
    }
}
// SAFETY: 仅在所属窗口线程接收消息，参数按原样转交系统。
unsafe extern "system" fn proc(
    h: HWND,
    e: u32,
    w: WPARAM,
    l: LPARAM,
    id: usize,
    _: usize,
) -> LRESULT {
    match e {
        WM_MOUSEACTIVATE => return LRESULT(MA_NOACTIVATE as isize),
        WM_DISPLAYCHANGE | WM_DPICHANGED | WM_SETTINGCHANGE | WM_POWERBROADCAST => notify(true),
        WM_NCDESTROY => {
            // SAFETY: 在注册线程移除自己的子类过程与事件钩子。
            unsafe {
                let _ = RemoveWindowSubclass(h, Some(proc), id);
                if let Some(watch) = WATCH.take() {
                    for hook in watch.hooks {
                        let _ = UnhookWinEvent(hook);
                    }
                }
            }
        }
        _ => {}
    }
    // SAFETY: 不保留或解引用消息参数。
    unsafe { DefSubclassProc(h, e, w, l) }
}

pub fn install(raw: isize, cb: impl Fn(bool) + Send + Sync + 'static) -> bool {
    if !crate::window_bounds::configure_dock(raw) {
        return false;
    }
    // SAFETY: 已验证 HWND 归属；静态回调在安装线程执行，销毁时注销。
    unsafe {
        if !SetWindowSubclass(HWND(raw as *mut _), Some(proc), 2, 0).as_bool() {
            return false;
        }
        let mut hooks = Vec::new();
        for e in [EVENT_SYSTEM_FOREGROUND, EVENT_OBJECT_LOCATIONCHANGE] {
            let hook = SetWinEventHook(e, e, None, Some(event), 0, 0, WINEVENT_OUTOFCONTEXT);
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
fn native_dock_does_not_activate() {
    use windows::core::w;
    // SAFETY: 测试线程创建并销毁自己的静态窗口，不访问其他应用数据。
    unsafe {
        let h = CreateWindowExW(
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
        // 与宿主 always_on_top(true) 一致。验证安装钩子及两次变更几何都不激活。
        let before = target();
        assert!(install(h.0 as isize, |_| {}));
        assert!(show(
            h.0 as isize,
            Placement {
                x: 0,
                y: 0,
                width: 384,
                height: 480,
                anchor: 240.
            }
        ));
        assert!(show(
            h.0 as isize,
            Placement {
                x: 0,
                y: 0,
                width: 22,
                height: 52,
                anchor: 26.
            }
        ));
        let flags = WS_EX_NOACTIVATE | WS_EX_TOOLWINDOW | WS_EX_TOPMOST;
        assert_eq!(GetWindowLongW(h, GWL_EXSTYLE) as u32 & flags.0, flags.0);
        assert_eq!(target(), before);
        DestroyWindow(h).unwrap();
    }
}
