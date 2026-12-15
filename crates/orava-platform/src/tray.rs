//! 系统任务栏可能与应用窗口使用不同的亮暗模式。这里只读取外壳配色，绝不改写设置。

#[cfg(target_os = "windows")]
mod watch;
#[cfg(target_os = "windows")]
pub use watch::observe_appearance;

/// 对比度主题使用系统通知按钮前景，由 Windows 支持配色。
pub fn high_contrast_ink() -> Option<[u8; 3]> {
    #[cfg(target_os = "windows")]
    {
        watch::high_contrast_ink()
    }
    #[cfg(not(target_os = "windows"))]
    {
        None
    }
}

/// 返回任务栏是否为深色。仅在启动及外观变化时由后台任务调用。
pub fn dark_taskbar() -> Option<bool> {
    #[cfg(target_os = "windows")]
    {
        use std::os::windows::process::CommandExt;
        use std::path::PathBuf;
        use std::process::Command;

        // 不经 shell 或 PATH 查找。查询唯一只读值，失败时由宿主回退到窗口主题。
        let root = PathBuf::from(std::env::var_os("SystemRoot")?);
        if !root.is_absolute() {
            return None;
        }
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        let output = Command::new(root.join(r"System32\reg.exe"))
            .args([
                "query",
                r"HKCU\Software\Microsoft\Windows\CurrentVersion\Themes\Personalize",
                "/v",
                "SystemUsesLightTheme",
            ])
            .creation_flags(CREATE_NO_WINDOW)
            .output()
            .ok()?;
        if !output.status.success() {
            return None;
        }
        parse_taskbar(&String::from_utf8_lossy(&output.stdout))
    }
    #[cfg(not(target_os = "windows"))]
    {
        None
    }
}

#[cfg(any(target_os = "windows", test))]
fn parse_taskbar(report: &str) -> Option<bool> {
    for line in report.lines() {
        let mut fields = line.split_ascii_whitespace();
        if fields.next() == Some("SystemUsesLightTheme") && fields.next() == Some("REG_DWORD") {
            let value = fields.next()?;
            return match u32::from_str_radix(value.trim_start_matches("0x"), 16).ok()? {
                0 => Some(true),
                1 => Some(false),
                _ => None,
            };
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::parse_taskbar;

    #[test]
    fn shell_preference_is_independent_of_app_preference() {
        assert_eq!(
            parse_taskbar(
                "AppsUseLightTheme REG_DWORD 0x1\r\n  SystemUsesLightTheme REG_DWORD 0x0\r\n"
            ),
            Some(true)
        );
        assert_eq!(
            parse_taskbar("SystemUsesLightTheme\tREG_DWORD\t0x00000001"),
            Some(false)
        );
        for invalid in [
            "",
            "AppsUseLightTheme REG_DWORD 0x0",
            "SystemUsesLightTheme REG_SZ 0x0",
            "SystemUsesLightTheme REG_DWORD 0x2",
            "SystemUsesLightTheme REG_DWORD",
        ] {
            assert_eq!(parse_taskbar(invalid), None);
        }
    }
}
