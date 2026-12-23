//! 更新执行层。宿主负责版本判断、下载和摘要校验。
use std::{fs, io, path::Path};

pub const fn supported() -> bool {
    cfg!(all(windows, target_arch = "x86_64"))
}

pub fn open_release(tag: &str) -> io::Result<()> {
    if tag.is_empty()
        || !tag
            .bytes()
            .all(|b| b.is_ascii_digit() || matches!(b, b'v' | b'.'))
    {
        return Err(io::Error::other("invalid tag"));
    }
    crate::support::open_url(&format!(
        "https://github.com/xinqisong/orava/releases/tag/{tag}"
    ))
}

fn validate_launch_inputs(installer: &Path, sha256: &str) -> io::Result<()> {
    if sha256.len() != 64 || !sha256.bytes().all(|b| b.is_ascii_hexdigit()) {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "invalid sha256 digest",
        ));
    }
    if !installer.is_absolute() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "installer path must be absolute",
        ));
    }
    let meta = fs::symlink_metadata(installer)?;
    if !meta.is_file() || meta.file_type().is_symlink() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "installer must be a regular file",
        ));
    }
    Ok(())
}

#[cfg(not(all(windows, target_arch = "x86_64")))]
pub fn launch(installer: &Path, sha256: &str) -> io::Result<()> {
    validate_launch_inputs(installer, sha256)?;
    Err(io::ErrorKind::Unsupported.into())
}

#[cfg(all(windows, target_arch = "x86_64"))]
pub fn launch(installer: &Path, sha256: &str) -> io::Result<()> {
    use std::os::windows::process::CommandExt;
    use std::process::{Command, Stdio};
    use windows::Win32::System::Threading::{CREATE_NEW_PROCESS_GROUP, CREATE_NO_WINDOW};

    validate_launch_inputs(installer, sha256)?;

    // 只传固定命令，路径从环境读取，避免空格或特殊字符被解释成脚本。
    // 父进程退出后重新打开文件并禁止写入和删除，持锁直到安装程序结束；
    // 安装成功后优先从 NSIS 安装位置重启 Orava.exe，并清理临时环境变量与安装包。
    const SCRIPT: &str = r#"
$ErrorActionPreference = 'Stop'
$file = $env:ORAVA_INSTALLER
$fallbackExe = $env:ORAVA_RESTART
$stream = $null
try {
    $parent = Get-Process -Id $env:ORAVA_PID -ErrorAction SilentlyContinue
    if ($parent -and !$parent.WaitForExit(15000)) { exit 1 }
    $stream = [IO.File]::Open($file, 'Open', 'Read', 'Read')
    $sha = [Security.Cryptography.SHA256]::Create()
    try {
        $digest = [BitConverter]::ToString($sha.ComputeHash($stream)).Replace('-', '')
        if ($digest -ne $env:ORAVA_HASH) { exit 2 }
    } finally { $sha.Dispose() }
    $result = Start-Process -FilePath $file -ArgumentList '/S' -Wait -PassThru
    if ($result.ExitCode -ne 0) { exit 3 }
    $target = $null
    try {
        $reg = Get-ItemProperty -Path 'HKCU:\Software\Microsoft\Windows\CurrentVersion\Uninstall\Orava' -Name 'InstallLocation' -ErrorAction SilentlyContinue
        if ($reg -and $reg.InstallLocation) {
            $loc = ([string]$reg.InstallLocation).Trim().Trim('"')
            if ($loc) {
                $candidate = Join-Path $loc 'Orava.exe'
                if ([IO.File]::Exists($candidate)) { $target = $candidate }
            }
        }
    } catch {}
    if (-not $target -and $env:LOCALAPPDATA) {
        $candidate = Join-Path $env:LOCALAPPDATA 'Orava\Orava.exe'
        if ([IO.File]::Exists($candidate)) { $target = $candidate }
    }
    if (-not $target) { $target = $fallbackExe }
    Remove-Item Env:ORAVA_PID,Env:ORAVA_INSTALLER,Env:ORAVA_HASH,Env:ORAVA_RESTART -ErrorAction SilentlyContinue
    if ($target -and [IO.File]::Exists($target)) {
        Start-Process -FilePath $target
    }
} finally {
    if ($stream) { $stream.Dispose() }
    if ($file -and [IO.File]::Exists($file)) {
        try { [IO.File]::Delete($file) } catch {}
    }
}
"#;
    let system =
        std::env::var_os("SystemRoot").ok_or_else(|| io::Error::other("missing SystemRoot"))?;
    let shell = Path::new(&system).join(r"System32\WindowsPowerShell\v1.0\powershell.exe");
    Command::new(shell)
        .args([
            "-NoLogo",
            "-NoProfile",
            "-NonInteractive",
            "-WindowStyle",
            "Hidden",
            "-Command",
            SCRIPT,
        ])
        // 不继承宿主工作目录，避免占住安装目录句柄影响 NSIS 覆盖替换。
        .current_dir(&system)
        .env_remove("PSModulePath")
        .env("ORAVA_PID", std::process::id().to_string())
        .env("ORAVA_INSTALLER", installer)
        .env("ORAVA_HASH", sha256)
        .env("ORAVA_RESTART", std::env::current_exe()?)
        .creation_flags((CREATE_NO_WINDOW | CREATE_NEW_PROCESS_GROUP).0)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rejects_invalid_release_tags() {
        for bad in [
            "",
            "../issues",
            "v1.0.0?x=1",
            "v1.0.0#frag",
            "v1.0.0/extra",
            "v1.0.0 ",
        ] {
            assert!(open_release(bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn validates_launch_inputs_before_spawning() {
        let dir = std::env::temp_dir();
        let file = dir.join(format!("orava-updater-test-{}.tmp", std::process::id()));
        fs::write(&file, b"test").unwrap();
        let good_hash = "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad";

        assert!(validate_launch_inputs(&file, good_hash).is_ok());
        assert!(validate_launch_inputs(&file, "not-a-hash").is_err());
        assert!(validate_launch_inputs(&file, &"z".repeat(64)).is_err());
        assert!(validate_launch_inputs(Path::new("relative.exe"), good_hash).is_err());
        assert!(validate_launch_inputs(&dir, good_hash).is_err());

        let _ = fs::remove_file(&file);
        assert!(validate_launch_inputs(&file, good_hash).is_err());
    }
}
