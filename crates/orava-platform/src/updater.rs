//! 更新执行层。宿主负责版本判断、下载和摘要校验。
use std::{io, path::Path};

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

#[cfg(not(all(windows, target_arch = "x86_64")))]
pub fn launch(_: &Path, _: &str) -> io::Result<()> {
    Err(io::ErrorKind::Unsupported.into())
}

#[cfg(all(windows, target_arch = "x86_64"))]
pub fn launch(installer: &Path, sha256: &str) -> io::Result<()> {
    use std::os::windows::process::CommandExt;
    use std::process::{Command, Stdio};
    use windows::Win32::System::Threading::{CREATE_NEW_PROCESS_GROUP, CREATE_NO_WINDOW};

    // 只传固定命令，路径从环境读取，避免空格或特殊字符被解释成脚本。
    // 父进程退出后重新打开文件并禁止写入和删除，持锁直到安装程序结束。
    const SCRIPT: &str = r#"
$ErrorActionPreference = 'Stop'
$file = $env:ORAVA_INSTALLER
$exe = $env:ORAVA_RESTART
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
    Start-Process -FilePath $exe
} finally {
    if ($stream) { $stream.Dispose() }
    [IO.File]::Delete($file)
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
