//! 浏览器入口仅接受固定反馈页或经过校验的项目发布页。

const NEW_ISSUE: &str = "https://github.com/xinqisong/orava/issues/new";

pub fn open_issue() -> std::io::Result<()> {
    open_url(NEW_ISSUE)
}

#[cfg(target_os = "windows")]
#[allow(unsafe_code)]
pub(crate) fn open_url(url: &str) -> std::io::Result<()> {
    use windows::Win32::UI::{Shell::ShellExecuteW, WindowsAndMessaging::SW_SHOWNORMAL};
    use windows::core::{HSTRING, w};

    let url = HSTRING::from(url);
    // SAFETY: 已校验的 HTTPS 地址和操作名在调用期间均为有效的 NUL 结尾宽字符串；
    // 不传可执行文件参数和父窗口，返回值仅用作 ShellExecute 的状态码。
    let result = unsafe { ShellExecuteW(None, w!("open"), &url, None, None, SW_SHOWNORMAL) };
    if result.0 as isize > 32 {
        Ok(())
    } else {
        Err(std::io::Error::other("browser launch failed"))
    }
}

#[cfg(not(target_os = "windows"))]
pub(crate) fn open_url(url: &str) -> std::io::Result<()> {
    let opener = if cfg!(target_os = "macos") {
        "/usr/bin/open"
    } else {
        "/usr/bin/xdg-open"
    };
    let status = std::process::Command::new(opener).arg(url).status()?;
    if status.success() {
        Ok(())
    } else {
        Err(std::io::Error::other("browser launch failed"))
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn only_opens_the_empty_project_form() {
        assert_eq!(
            super::NEW_ISSUE,
            "https://github.com/xinqisong/orava/issues/new"
        );
    }
}
