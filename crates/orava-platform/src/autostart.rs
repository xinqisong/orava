//! 当前用户的登录自启。系统注册表是唯一数据源。

use std::{io, path::Path};

/// 登录自启写入注册表及宿主启动识别共用的静默启动参数。
pub const AUTOSTART_ARG: &str = "--autostart";

#[derive(Debug, Default, PartialEq, Eq)]
pub struct AutostartState {
    pub supported: bool,
    pub enabled: bool,
    pub blocked_by_system: bool,
    pub registered_command: Option<String>,
}

pub fn status() -> io::Result<AutostartState> {
    #[cfg(windows)]
    return registry::SYSTEM.status();
    #[cfg(not(windows))]
    Ok(AutostartState::default())
}

pub fn set_enabled(exe_path: &Path, enabled: bool) -> io::Result<()> {
    #[cfg(windows)]
    return registry::SYSTEM.set_enabled(exe_path, enabled);
    #[cfg(not(windows))]
    {
        let _ = (exe_path, enabled);
        Err(io::Error::new(
            io::ErrorKind::Unsupported,
            "Windows autostart is unavailable",
        ))
    }
}

pub fn sync_registered_path_if_enabled(exe_path: &Path) -> io::Result<()> {
    #[cfg(windows)]
    return registry::SYSTEM.sync_path(exe_path);
    #[cfg(not(windows))]
    {
        let _ = exe_path;
        Ok(())
    }
}

#[cfg(windows)]
mod registry {
    use std::borrow::Cow;

    use super::*;
    use windows::{
        Win32::{
            Foundation::{
                ERROR_FILE_NOT_FOUND, ERROR_MORE_DATA, ERROR_PATH_NOT_FOUND, ERROR_SUCCESS,
                WIN32_ERROR,
            },
            System::Registry::{
                HKEY_CURRENT_USER, REG_BINARY, REG_SZ, REG_VALUE_TYPE, RRF_NOEXPAND, RRF_RT_ANY,
                RegDeleteKeyValueW, RegGetValueW, RegSetKeyValueW,
            },
        },
        core::HSTRING,
    };

    const WINDOWS_MAX_PATH: usize = 260;

    pub(super) const SYSTEM: Keys<'static> = Keys {
        run: r"Software\Microsoft\Windows\CurrentVersion\Run",
        approved: r"Software\Microsoft\Windows\CurrentVersion\Explorer\StartupApproved\Run",
    };

    pub(super) struct Keys<'a> {
        run: &'a str,
        approved: &'a str,
    }

    fn normalize_exe_path(exe: &Path) -> io::Result<Cow<'_, str>> {
        let raw = exe
            .to_str()
            .filter(|s| !s.is_empty() && !s.contains(['"', '\0']))
            .ok_or_else(|| {
                io::Error::new(io::ErrorKind::InvalidInput, "invalid executable path")
            })?;
        // 去除标准盘符与 UNC 上的 `\\?\` 扩展前缀（在 MAX_PATH 内），避免任务管理器和 Shell 解析异常。
        if let Some(unc) = raw.strip_prefix(r"\\?\UNC\") {
            let candidate = format!(r"\\{unc}");
            if candidate.encode_utf16().count() < WINDOWS_MAX_PATH {
                return Ok(Cow::Owned(candidate));
            }
        } else if let Some(rest) = raw.strip_prefix(r"\\?\") {
            let bytes = rest.as_bytes();
            if bytes.len() >= 3
                && bytes[0].is_ascii_alphabetic()
                && bytes[1] == b':'
                && bytes[2] == b'\\'
                && rest.encode_utf16().count() < WINDOWS_MAX_PATH
            {
                return Ok(Cow::Borrowed(rest));
            }
        }
        Ok(Cow::Borrowed(raw))
    }

    fn command(exe: &Path) -> io::Result<String> {
        let path = normalize_exe_path(exe)?;
        Ok(format!("\"{path}\" {AUTOSTART_ARG}"))
    }

    fn orava_path(command: &str) -> Option<&str> {
        let command = command.trim_start();
        let path = if let Some(quoted) = command.strip_prefix('"') {
            let (path, rest) = quoted.split_once('"')?;
            if !rest.is_empty() && !rest.starts_with(char::is_whitespace) {
                return None;
            }
            path
        } else {
            command.split_whitespace().next()?
        };
        path.rsplit(['\\', '/'])
            .next()?
            .eq_ignore_ascii_case("Orava.exe")
            .then_some(path)
    }

    fn paths_equal_ignore_case(left: &str, right: &str) -> bool {
        left.eq_ignore_ascii_case(right) || left.to_lowercase() == right.to_lowercase()
    }

    fn blocked(data: &[u8]) -> bool {
        data.first().is_some_and(|byte| byte & 1 == 1)
    }

    impl Keys<'_> {
        fn registered(&self) -> io::Result<Option<String>> {
            let Some((kind, bytes)) = read_value(self.run, "Orava")? else {
                return Ok(None);
            };
            let (pairs, trailing) = bytes.as_chunks::<2>();
            if kind != REG_SZ || !trailing.is_empty() {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidData,
                    "invalid Run value",
                ));
            }
            let units: Vec<_> = pairs
                .iter()
                .map(|&b| u16::from_le_bytes(b))
                .take_while(|u| *u != 0)
                .collect();
            String::from_utf16(&units)
                .map(Some)
                .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))
        }

        fn is_blocked(&self) -> io::Result<bool> {
            Ok(matches!(
                read_value(self.approved, "Orava")?,
                Some((REG_BINARY, data)) if blocked(&data)
            ))
        }

        pub(super) fn status(&self) -> io::Result<AutostartState> {
            let registered_command = self.registered()?;
            let present = registered_command.is_some();
            let blocked_by_system = present && self.is_blocked()?;
            Ok(AutostartState {
                supported: true,
                enabled: present && !blocked_by_system,
                blocked_by_system,
                registered_command,
            })
        }

        fn register(&self, exe: &Path) -> io::Result<()> {
            // `REG_SZ` 按 Win32 约定以 UTF-16LE 编码并在末尾显式附带 0u16 终止符。
            let bytes: Vec<_> = command(exe)?
                .encode_utf16()
                .chain([0])
                .flat_map(u16::to_le_bytes)
                .collect();
            write_value(self.run, "Orava", REG_SZ, &bytes)
        }

        pub(super) fn set_enabled(&self, exe: &Path, enabled: bool) -> io::Result<()> {
            if enabled {
                self.register(exe)?;
                if !self.is_blocked()? {
                    return Ok(());
                }
            } else {
                delete_value(self.run, "Orava")?;
            }
            delete_value(self.approved, "Orava")
        }

        pub(super) fn sync_path(&self, exe: &Path) -> io::Result<()> {
            let Some(registered) = self.registered()? else {
                return Ok(());
            };
            let Some(old) = orava_path(&registered) else {
                return Ok(());
            };
            let current = normalize_exe_path(exe)?;
            if !paths_equal_ignore_case(old, &current) {
                self.register(exe)?;
            }
            Ok(())
        }
    }

    fn win32_result(code: WIN32_ERROR) -> io::Result<()> {
        if code == ERROR_SUCCESS {
            Ok(())
        } else {
            Err(io::Error::from_raw_os_error(code.0 as i32))
        }
    }

    #[allow(unsafe_code)]
    fn read_value(key: &str, name: &str) -> io::Result<Option<(REG_VALUE_TYPE, Vec<u8>)>> {
        let key = HSTRING::from(key);
        let name = HSTRING::from(name);
        let mut kind = REG_VALUE_TYPE::default();
        let mut bytes = vec![0u8; 512];
        loop {
            let mut len = u32::try_from(bytes.len()).map_err(|_| {
                io::Error::new(io::ErrorKind::InvalidInput, "registry buffer too large")
            })?;
            // SAFETY: HKCU 为预定义句柄；key 与 name 均为 NUL 结尾的宽字符串；
            // 输出指针指向有效局部变量，bytes 缓冲区可写且实际长度为 len 字节。
            let code = unsafe {
                RegGetValueW(
                    HKEY_CURRENT_USER,
                    &key,
                    &name,
                    RRF_RT_ANY | RRF_NOEXPAND,
                    Some(&mut kind),
                    Some(bytes.as_mut_ptr().cast()),
                    Some(&mut len),
                )
            };
            match code {
                ERROR_FILE_NOT_FOUND | ERROR_PATH_NOT_FOUND => return Ok(None),
                ERROR_MORE_DATA if len as usize > bytes.len() => bytes.resize(len as usize, 0),
                _ => {
                    win32_result(code)?;
                    bytes.truncate(len as usize);
                    return Ok(Some((kind, bytes)));
                }
            }
        }
    }

    #[allow(unsafe_code)]
    fn write_value(key: &str, name: &str, kind: REG_VALUE_TYPE, bytes: &[u8]) -> io::Result<()> {
        let key = HSTRING::from(key);
        let name = HSTRING::from(name);
        let len = u32::try_from(bytes.len())
            .map_err(|_| io::Error::new(io::ErrorKind::InvalidInput, "registry value too large"))?;
        let data = (!bytes.is_empty()).then_some(bytes.as_ptr().cast());
        // SAFETY: HKCU 为预定义句柄；key 与 name 均为 NUL 结尾的宽字符串；
        // data 要么为 None（此时 len == 0），要么指向在本次调用期间只读有效的 len 字节切片。
        win32_result(unsafe { RegSetKeyValueW(HKEY_CURRENT_USER, &key, &name, kind.0, data, len) })
    }

    #[allow(unsafe_code)]
    fn delete_value(key: &str, name: &str) -> io::Result<()> {
        let key = HSTRING::from(key);
        let name = HSTRING::from(name);
        // SAFETY: HKCU 为预定义句柄，键名和值名在调用期间有效且以 NUL 结尾。
        match unsafe { RegDeleteKeyValueW(HKEY_CURRENT_USER, &key, &name) } {
            ERROR_FILE_NOT_FOUND | ERROR_PATH_NOT_FOUND => Ok(()),
            code => win32_result(code),
        }
    }

    #[cfg(test)]
    mod tests {
        use super::*;
        use windows::{
            Win32::System::Registry::{REG_DWORD, RegDeleteTreeW},
            core::GUID,
        };

        struct TestRoot(String);
        impl Drop for TestRoot {
            #[allow(unsafe_code)]
            fn drop(&mut self) {
                // SAFETY: 只传入本次测试生成的、以 NUL 结尾的 UUID 子键路径。
                let code = unsafe { RegDeleteTreeW(HKEY_CURRENT_USER, &HSTRING::from(&self.0)) };
                if !std::thread::panicking() {
                    assert!(
                        matches!(
                            code,
                            ERROR_SUCCESS | ERROR_FILE_NOT_FOUND | ERROR_PATH_NOT_FOUND
                        ),
                        "{code:?}"
                    );
                }
            }
        }

        #[test]
        fn parses_only_orava_executables() -> io::Result<()> {
            let path = r"C:\Program Files\松鼠\Orava.exe";
            let cmd = command(Path::new(path))?;
            assert_eq!(cmd, format!("\"{path}\" {AUTOSTART_ARG}"));
            assert_eq!(orava_path(&cmd), Some(path));
            assert_eq!(orava_path(r"C:\ORAVA.EXE /s"), Some(r"C:\ORAVA.EXE"));
            // 扩展前缀路径在 MAX_PATH 内应自动规范化。
            assert_eq!(
                command(Path::new(r"\\?\C:\Program Files\松鼠\Orava.exe"))?,
                format!("\"{path}\" {AUTOSTART_ARG}")
            );
            assert_eq!(
                command(Path::new(r"\\?\UNC\server\share\Orava.exe"))?,
                format!("\"\\\\server\\share\\Orava.exe\" {AUTOSTART_ARG}")
            );
            for other in [
                "",
                "other.exe Orava.exe",
                "NotOrava.exe",
                "\"Orava.exe\".bak",
                "\"Orava.exe",
            ] {
                assert_eq!(orava_path(other), None);
            }
            Ok(())
        }

        #[test]
        fn only_low_bit_of_first_byte_blocks() {
            assert!(!blocked(&[]));
            for byte in 0..=u8::MAX {
                assert_eq!(blocked(&[byte, 1]), byte % 2 == 1);
            }
        }

        #[test]
        fn isolated_registration_lifecycle() -> Result<(), Box<dyn std::error::Error>> {
            let root = TestRoot(format!(r"Software\OravaTest\{:?}", GUID::new()?));
            let keys = Keys {
                run: &format!(r"{}\Run", root.0),
                approved: &format!(r"{}\Approved", root.0),
            };
            let exe = Path::new(r"C:\程序 Files\Orava.exe");
            let moved = Path::new(r"D:\Üser\New\orava.exe");

            // 写入非目标同级值，确认全程仅读写 Orava 值而不影响其他应用项。
            let sibling_run: Vec<u8> = "C:\\Keep\\OtherApp.exe"
                .encode_utf16()
                .chain([0])
                .flat_map(u16::to_le_bytes)
                .collect();
            write_value(keys.run, "OtherApp", REG_SZ, &sibling_run)?;
            write_value(keys.approved, "OtherApp", REG_BINARY, &[3, 0])?;

            keys.sync_path(exe)?;
            assert_eq!(keys.status()?.registered_command, None);
            write_value(keys.approved, "Orava", REG_BINARY, &[3])?;
            assert!(!keys.status()?.blocked_by_system);
            keys.set_enabled(exe, true)?;
            keys.set_enabled(exe, true)?;
            assert!(keys.status()?.enabled);
            assert_eq!(keys.registered()?, Some(command(exe)?));

            // 偶数、空 REG_BINARY、非 REG_BINARY 均不视为系统阻止。
            write_value(keys.approved, "Orava", REG_BINARY, &[6])?;
            assert!(!keys.status()?.blocked_by_system);
            keys.set_enabled(exe, true)?;
            assert_eq!(
                read_value(keys.approved, "Orava")?,
                Some((REG_BINARY, vec![6]))
            );
            write_value(keys.approved, "Orava", REG_BINARY, &[])?;
            assert!(!keys.status()?.blocked_by_system);
            write_value(keys.approved, "Orava", REG_DWORD, &3u32.to_le_bytes())?;
            assert!(!keys.status()?.blocked_by_system);
            write_value(keys.approved, "Orava", REG_SZ, &sibling_run)?;
            assert!(!keys.status()?.blocked_by_system);

            // 系统阻止状态下仅修正路径，不清除系统禁用标记；忽略 Unicode 大小写且不重复重写。
            write_value(keys.approved, "Orava", REG_BINARY, &[7, 0])?;
            keys.sync_path(moved)?;
            let state = keys.status()?;
            assert!(state.blocked_by_system && !state.enabled);
            assert_eq!(state.registered_command, Some(command(moved)?));
            keys.sync_path(Path::new(r"d:\üser\new\ORAVA.EXE"))?;
            assert_eq!(keys.registered()?, Some(command(moved)?));
            // 传入带 `\\?\` 前缀的相同路径时不改写；存储层若带 `\\?\` 前缀则自愈为标准路径。
            keys.sync_path(Path::new(r"\\?\D:\Üser\New\orava.exe"))?;
            assert_eq!(keys.registered()?, Some(command(moved)?));
            let verbatim_cmd: Vec<u8> =
                format!("\"\\\\?\\D:\\Üser\\New\\orava.exe\" {AUTOSTART_ARG}")
                    .encode_utf16()
                    .chain([0])
                    .flat_map(u16::to_le_bytes)
                    .collect();
            write_value(keys.run, "Orava", REG_SZ, &verbatim_cmd)?;
            keys.sync_path(moved)?;
            assert_eq!(keys.registered()?, Some(command(moved)?));

            // 用户显式开启后移除系统禁用标记。
            keys.set_enabled(moved, true)?;
            assert_eq!(read_value(keys.approved, "Orava")?, None);
            assert!(keys.status()?.enabled);

            // 非 Orava 命令路径不覆写。
            let other = Path::new(r"C:\Other.exe");
            keys.register(other)?;
            keys.sync_path(exe)?;
            assert_eq!(keys.registered()?, Some(command(other)?));

            // 损坏的 Run 值（非 REG_SZ、非法 UTF-16 代理项、无尾零或奇数长度）不应 panic 或越界。
            write_value(keys.run, "Orava", REG_DWORD, &1u32.to_le_bytes())?;
            assert_eq!(
                keys.status().unwrap_err().kind(),
                io::ErrorKind::InvalidData
            );
            write_value(keys.run, "Orava", REG_SZ, &[0x00, 0xD8, 0x00, 0x00])?;
            assert_eq!(
                keys.status().unwrap_err().kind(),
                io::ErrorKind::InvalidData
            );
            write_value(keys.run, "Orava", REG_SZ, &[0x41, 0x00])?;
            assert_eq!(keys.registered()?, Some("A".into()));
            write_value(keys.run, "Orava", REG_SZ, &[0x41, 0x00, 0x42])?;
            assert_eq!(keys.registered()?, Some("A".into()));

            // 重复关闭安全，且仅删除 Orava，保留同级项 OtherApp。
            write_value(keys.approved, "Orava", REG_BINARY, &[3])?;
            keys.set_enabled(exe, false)?;
            keys.set_enabled(exe, false)?;
            assert_eq!(read_value(keys.run, "Orava")?, None);
            assert_eq!(read_value(keys.approved, "Orava")?, None);
            assert_eq!(
                read_value(keys.run, "OtherApp")?,
                Some((REG_SZ, sibling_run))
            );
            assert_eq!(
                read_value(keys.approved, "OtherApp")?,
                Some((REG_BINARY, vec![3, 0]))
            );
            Ok(())
        }
    }
}
