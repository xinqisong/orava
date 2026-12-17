param(
    [string]$Version,
    [Parameter(Mandatory)][string]$TargetDir,
    [Parameter(Mandatory)][string]$ArtifactDir,
    [switch]$ValidateOnly
)

$ErrorActionPreference = 'Stop'
$root = (Resolve-Path (Join-Path $PSScriptRoot '../..')).Path
$TargetDir = $ExecutionContext.SessionState.Path.GetUnresolvedProviderPathFromPSPath($TargetDir)
$ArtifactDir = $ExecutionContext.SessionState.Path.GetUnresolvedProviderPathFromPSPath($ArtifactDir)
$previousTarget = $env:CARGO_TARGET_DIR
$previousGlass = $env:VITE_ORAVA_DEV_PREVIEW_GLASS
Push-Location -LiteralPath $root
try {
    $commit = git rev-parse HEAD
    if ($LASTEXITCODE -ne 0 -or !$commit) { throw 'Cannot resolve the source commit.' }
    $tauri = Get-Content -Raw app/src-tauri/tauri.conf.json | ConvertFrom-Json
    $windows = Get-Content -Raw app/src-tauri/tauri.windows.conf.json | ConvertFrom-Json
    if ($tauri.productName -cne 'Orava' -or $tauri.identifier -cne 'io.github.xinqisong.orava' -or
        $windows.mainBinaryName -cne 'Orava' -or $windows.productName -or $windows.identifier) {
        throw 'Unexpected Orava Windows identity.'
    }
    $package = Get-Content -Raw app/package.json | ConvertFrom-Json
    $manifest = Get-Content -Raw Cargo.toml
    $workspace = [regex]::Match($manifest, '(?ms)^\[workspace\.package\][^\n]*\n(.*?)(?=^\[|\z)').Groups[1].Value
    $cargoVersion = [regex]::Match($workspace, '(?m)^version\s*=\s*"([^"]+)"').Groups[1].Value
    if (!$PSBoundParameters.ContainsKey('Version')) { $Version = $tauri.version }
    if ($Version -notmatch '\A(0|[1-9][0-9]{0,4})\.(0|[1-9][0-9]{0,4})\.(0|[1-9][0-9]{0,4})\z') {
        throw 'Expected major.minor.patch without leading zeros.'
    }
    foreach ($part in $Version.Split('.')) {
        if ([int]$part -gt 65535) { throw 'Windows version components must fit in 16 bits.' }
    }
    if ($Version -cne $cargoVersion -or $Version -cne $package.version -or $Version -cne $tauri.version) {
        throw "Version mismatch: requested=$Version Cargo=$cargoVersion package=$($package.version) Tauri=$($tauri.version)"
    }
    if ($ValidateOnly) {
        "Validated stable Orava $Version on $commit"
        return
    }

    if ((Test-Path -LiteralPath $TargetDir) -or (Test-Path -LiteralPath $ArtifactDir)) {
        throw 'Target and artifact directories must not already exist.'
    }
    New-Item -ItemType Directory -Path $TargetDir, $ArtifactDir | Out-Null
    $target = 'x86_64-pc-windows-msvc'
    $env:CARGO_TARGET_DIR = $TargetDir
    $configPath = Join-Path $TargetDir 'orava-release.json'
    @{
        version = $Version
        build = @{ devUrl = $null; beforeBuildCommand = $null }
        bundle = @{ windows = @{ nsis = @{ installerIcon = 'icons/icon.ico'; installMode = 'currentUser' } } }
    } | ConvertTo-Json -Depth 8 | Set-Content -LiteralPath $configPath -Encoding ascii

    Push-Location -LiteralPath (Join-Path $root 'app')
    try {
        [Environment]::SetEnvironmentVariable('VITE_ORAVA_DEV_PREVIEW_GLASS', $null)
        pnpm build
        if ($LASTEXITCODE -ne 0) { throw 'Frontend build failed.' }
        $files = @(Get-ChildItem -LiteralPath 'dist' -Recurse -File -Filter '*.js')
        if (!$files.Count -or ($files | Select-String -SimpleMatch '__ORAVA_DEV_GLASS_TUNING__' -List)) {
            throw 'Missing frontend assets or unexpected glass tuning in stable build.'
        }
        pnpm exec tauri build --ci --no-sign --target $target --config $configPath --bundles nsis -- --locked
        if ($LASTEXITCODE -ne 0) { throw 'Tauri NSIS build failed.' }
    } finally {
        Pop-Location
    }

    $compiled = Join-Path $TargetDir "$target/release"
    $binary = Join-Path $compiled 'Orava.exe'
    if (!(Test-Path -LiteralPath $binary -PathType Leaf)) { throw 'Missing application executable.' }
    $reader = [IO.BinaryReader]::new([IO.File]::OpenRead($binary))
    try {
        if ($reader.ReadUInt16() -ne 0x5A4D) { throw 'Invalid Windows application executable.' }
        $reader.BaseStream.Position = 0x3C
        $peOffset = $reader.ReadUInt32()
        $reader.BaseStream.Position = $peOffset
        if ($reader.ReadUInt32() -ne 0x00004550 -or $reader.ReadUInt16() -ne 0x8664) {
            throw 'The packaged application is not Windows x64.'
        }
        $reader.BaseStream.Position = $peOffset + 24
        if ($reader.ReadUInt16() -ne 0x20B) { throw 'Expected a PE32+ executable.' }
        $reader.BaseStream.Position = $peOffset + 24 + 68
        if ($reader.ReadUInt16() -ne 2) { throw 'Expected a Windows GUI subsystem without a console.' }
    } finally {
        $reader.Dispose()
    }
    $productVersion = (Get-Item -LiteralPath $binary).VersionInfo.ProductVersion
    if ($productVersion -notmatch ('\A' + [Regex]::Escape($Version) + '(\.0)?\z')) {
        throw "Unexpected binary version: $productVersion"
    }
    $installers = @(Get-ChildItem -LiteralPath (Join-Path $compiled 'bundle/nsis') -File -Filter '*.exe')
    if ($installers.Count -ne 1 -or $installers[0].Name -cne "Orava_$($Version)_x64-setup.exe") {
        throw 'Expected exactly one correctly named Windows x64 NSIS installer.'
    }
    $installer = $installers[0]
    $download = "Orava_$($Version)_x64-setup.exe"
    $out = Join-Path $ArtifactDir $download
    Copy-Item -LiteralPath $installer.FullName -Destination $out
    $sha = (Get-FileHash -LiteralPath $out -Algorithm SHA256).Hash.ToLowerInvariant()
    $signature = (Get-AuthenticodeSignature -LiteralPath $out).Status
    "$sha  $download" | Set-Content -LiteralPath (Join-Path $ArtifactDir 'SHA256SUMS.txt') -Encoding ascii
    @(
        "version=$Version"
        "source=$commit"
        "target=$target"
        'bundle=nsis'
        'channel=stable'
        "signature=$signature"
        "sha256=$sha"
    ) | Set-Content -LiteralPath (Join-Path $ArtifactDir 'build-info.txt') -Encoding ascii
    "Built $download; SHA-256 $sha"
} finally {
    $env:CARGO_TARGET_DIR = $previousTarget
    $env:VITE_ORAVA_DEV_PREVIEW_GLASS = $previousGlass
    Pop-Location
}
