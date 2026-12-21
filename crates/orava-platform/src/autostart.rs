//! 当前用户的登录自启。系统注册表是唯一数据源。

use std::{io, path::Path};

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
        core::{HSTRING, w},
    };

    pub(super) const SYSTEM: Keys<'static> = Keys {
        run: r"Software\Microsoft\Windows\CurrentVersion\Run",
        approved: r"Software\Microsoft\Windows\CurrentVersion\Explorer\StartupApproved\Run",
    };

    pub(super) struct Keys<'a> {
        run: &'a str,
        approved: &'a str,
    }

    fn command(exe: &Path) -> io::Result<String> {
        let path = exe
            .to_str()
            .filter(|s| !s.is_empty() && !s.contains(['"', '\0']))
            .ok_or_else(|| {
                io::Error::new(io::ErrorKind::InvalidInput, "invalid executable path")
            })?;
        Ok(format!("\"{path}\" --autostart"))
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

    fn blocked(data: &[u8]) -> bool {
        data.first().is_some_and(|byte| byte & 1 == 1)
    }

    impl Keys<'_> {
        fn registered(&self) -> io::Result<Option<String>> {
            let Some((kind, bytes)) = read(self.run)? else {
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
            Ok(matches!(read(self.approved)?, Some((REG_BINARY, data)) if blocked(&data)))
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
            let bytes: Vec<_> = command(exe)?
                .encode_utf16()
                .chain([0])
                .flat_map(u16::to_le_bytes)
                .collect();
            write(self.run, REG_SZ, &bytes)
        }

        pub(super) fn set_enabled(&self, exe: &Path, enabled: bool) -> io::Result<()> {
            if enabled {
                self.register(exe)?;
                if !self.is_blocked()? {
                    return Ok(());
                }
            } else {
                delete(self.run)?;
            }
            delete(self.approved)
        }

        pub(super) fn sync_path(&self, exe: &Path) -> io::Result<()> {
            if let Some(old) = self.registered()?.as_deref().and_then(orava_path)
                && !old.eq_ignore_ascii_case(&exe.to_string_lossy())
            {
                self.register(exe)?;
            }
            Ok(())
        }
    }

    fn result(code: WIN32_ERROR) -> io::Result<()> {
        if code == ERROR_SUCCESS {
            Ok(())
        } else {
            Err(io::Error::from_raw_os_error(code.0 as i32))
        }
    }

    #[allow(unsafe_code)]
    fn read(key: &str) -> io::Result<Option<(REG_VALUE_TYPE, Vec<u8>)>> {
        let key = HSTRING::from(key);
        let mut kind = REG_VALUE_TYPE::default();
        let mut bytes = vec![0u8; 512];
        loop {
            let mut len = bytes.len() as u32;
            // SAFETY: 键名和值名均以 NUL 结尾，输出参数有效，len 是缓冲区的实际字节数。
            let code = unsafe {
                RegGetValueW(
                    HKEY_CURRENT_USER,
                    &key,
                    w!("Orava"),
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
                    result(code)?;
                    bytes.truncate(len as usize);
                    return Ok(Some((kind, bytes)));
                }
            }
        }
    }

    #[allow(unsafe_code)]
    fn write(key: &str, kind: REG_VALUE_TYPE, bytes: &[u8]) -> io::Result<()> {
        // SAFETY: 名称均为有效宽字符串，切片在调用期间可读，REG_SZ 的长度包含末尾 NUL。
        result(unsafe {
            RegSetKeyValueW(
                HKEY_CURRENT_USER,
                &HSTRING::from(key),
                w!("Orava"),
                kind.0,
                Some(bytes.as_ptr().cast()),
                bytes.len() as u32,
            )
        })
    }

    #[allow(unsafe_code)]
    fn delete(key: &str) -> io::Result<()> {
        // SAFETY: HKCU 为预定义句柄，键名和值名在调用期间有效且以 NUL 结尾。
        match unsafe { RegDeleteKeyValueW(HKEY_CURRENT_USER, &HSTRING::from(key), w!("Orava")) } {
            ERROR_FILE_NOT_FOUND | ERROR_PATH_NOT_FOUND => Ok(()),
            code => result(code),
        }
    }

    #[cfg(test)]
    mod tests {
        use super::*;
        use windows::{Win32::System::Registry::RegDeleteTreeW, core::GUID};

        struct TestRoot(String);
        impl Drop for TestRoot {
            #[allow(unsafe_code)]
            fn drop(&mut self) {
                // SAFETY: 只传入本次测试生成的、以 NUL 结尾的 UUID 子键路径。
                let code = unsafe { RegDeleteTreeW(HKEY_CURRENT_USER, &HSTRING::from(&self.0)) };
                assert!(
                    matches!(code, ERROR_SUCCESS | ERROR_FILE_NOT_FOUND),
                    "{code:?}"
                );
            }
        }

        #[test]
        fn parses_only_orava_executables() -> io::Result<()> {
            let path = r"C:\Program Files\松鼠\Orava.exe";
            let cmd = command(Path::new(path))?;
            assert_eq!(cmd, format!("\"{path}\" --autostart"));
            assert_eq!(orava_path(&cmd), Some(path));
            assert_eq!(orava_path(r"C:\ORAVA.EXE /s"), Some(r"C:\ORAVA.EXE"));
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
            let moved = Path::new(r"D:\New\orava.exe");
            keys.sync_path(exe)?;
            assert_eq!(keys.status()?.registered_command, None);
            write(keys.approved, REG_BINARY, &[3])?;
            assert!(!keys.status()?.blocked_by_system);
            keys.set_enabled(exe, true)?;
            keys.set_enabled(exe, true)?;
            assert!(keys.status()?.enabled);
            assert_eq!(keys.registered()?, Some(command(exe)?));
            write(keys.approved, REG_BINARY, &[6])?;
            keys.set_enabled(exe, true)?;
            assert_eq!(read(keys.approved)?, Some((REG_BINARY, vec![6])));
            write(keys.approved, REG_BINARY, &[7, 0])?;
            keys.sync_path(moved)?;
            let state = keys.status()?;
            assert!(state.blocked_by_system && !state.enabled);
            assert_eq!(state.registered_command, Some(command(moved)?));
            keys.sync_path(Path::new(r"d:\new\ORAVA.EXE"))?;
            assert_eq!(keys.registered()?, Some(command(moved)?));
            keys.set_enabled(moved, true)?;
            assert_eq!(read(keys.approved)?, None);
            assert!(keys.status()?.enabled);
            let other = Path::new(r"C:\Other.exe");
            keys.register(other)?;
            keys.sync_path(exe)?;
            assert_eq!(keys.registered()?, Some(command(other)?));
            write(keys.approved, REG_BINARY, &[3])?;
            keys.set_enabled(exe, false)?;
            keys.set_enabled(exe, false)?;
            assert_eq!(read(keys.run)?, None);
            assert_eq!(read(keys.approved)?, None);
            Ok(())
        }
    }
}
