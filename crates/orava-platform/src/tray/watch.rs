//! 系统任务栏配色与应用主题独立；观察顶层窗口的系统设置广播而不轮询。
#![allow(unsafe_code)]

use std::sync::{Arc, Mutex};

use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, WPARAM};
use windows::Win32::Graphics::Gdi::{COLOR_BTNTEXT, GetSysColor};
use windows::Win32::System::Threading::GetCurrentThreadId;
use windows::Win32::UI::Accessibility::{HCF_HIGHCONTRASTON, HIGHCONTRASTW};
use windows::Win32::UI::Shell::{DefSubclassProc, RemoveWindowSubclass, SetWindowSubclass};
use windows::Win32::UI::WindowsAndMessaging::{
    GetWindowThreadProcessId, SPI_GETHIGHCONTRAST, SYSTEM_PARAMETERS_INFO_UPDATE_FLAGS,
    SystemParametersInfoW, WM_NCDESTROY, WM_SETTINGCHANGE, WM_SYSCOLORCHANGE, WM_THEMECHANGED,
};

type Listener = Arc<dyn Fn() + Send + Sync + 'static>;
static LISTENER: Mutex<Option<(isize, Listener)>> = Mutex::new(None);
const APPEARANCE: usize = 1;

pub fn high_contrast_ink() -> Option<[u8; 3]> {
    let mut info = HIGHCONTRASTW {
        cbSize: size_of::<HIGHCONTRASTW>() as u32,
        ..Default::default()
    };
    // SAFETY: 传入 SPI_GETHIGHCONTRAST 所需的可写结构体及确切大小；只读取系统状态。
    unsafe {
        SystemParametersInfoW(
            SPI_GETHIGHCONTRAST,
            info.cbSize,
            Some(std::ptr::from_mut(&mut info).cast()),
            SYSTEM_PARAMETERS_INFO_UPDATE_FLAGS(0),
        )
        .ok()?;
        if !info.dwFlags.contains(HCF_HIGHCONTRASTON) {
            return None;
        }
        let [r, g, b, _] = GetSysColor(COLOR_BTNTEXT).to_le_bytes();
        Some([r, g, b])
    }
}

/// 在主面板线程注册。窗口销毁会注销，不监听其他应用，不读取消息指针。
pub fn observe_appearance(raw: isize, observe: impl Fn() + Send + Sync + 'static) -> bool {
    let hwnd = HWND(raw as *mut _);
    let mut slot = LISTENER
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    if raw == 0 || slot.is_some() {
        return false;
    }
    // SAFETY: 验证同一线程拥有窗口后才安装 subclass；回调没有附带裸指针。
    unsafe {
        if GetWindowThreadProcessId(hwnd, None) != GetCurrentThreadId()
            || !SetWindowSubclass(hwnd, Some(appearance_proc), APPEARANCE, 0).as_bool()
        {
            return false;
        }
    }
    *slot = Some((raw, Arc::new(observe)));
    true
}

unsafe extern "system" fn appearance_proc(
    hwnd: HWND,
    event: u32,
    wparam: WPARAM,
    lparam: LPARAM,
    id: usize,
    _data: usize,
) -> LRESULT {
    match event {
        WM_SETTINGCHANGE | WM_SYSCOLORCHANGE | WM_THEMECHANGED => {
            let listener = LISTENER
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .as_ref()
                .filter(|(raw, _)| *raw == hwnd.0 as isize)
                .map(|(_, cb)| Arc::clone(cb));
            if let Some(listener) = listener {
                let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| listener()));
            }
        }
        WM_NCDESTROY => {
            // SAFETY: 在拥有该窗口的线程中移除本回调。
            let _ = unsafe { RemoveWindowSubclass(hwnd, Some(appearance_proc), id) };
            let mut slot = LISTENER
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            if slot
                .as_ref()
                .is_some_and(|(raw, _)| *raw == hwnd.0 as isize)
            {
                *slot = None;
            }
        }
        _ => {}
    }
    // SAFETY: subclass 始终转发原消息，不解引用或保留参数。
    unsafe { DefSubclassProc(hwnd, event, wparam, lparam) }
}
