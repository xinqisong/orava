param(
    [string]$Version,
    [Parameter(Mandatory)][string]$TargetDir,
    [Parameter(Mandatory)][string]$ArtifactDir,
    [string]$MakensisPath,
    [switch]$ValidateOnly
)

$ErrorActionPreference = 'Stop'
$root = (Resolve-Path (Join-Path $PSScriptRoot '../..')).Path
$TargetDir = $ExecutionContext.SessionState.Path.GetUnresolvedProviderPathFromPSPath($TargetDir)
$ArtifactDir = $ExecutionContext.SessionState.Path.GetUnresolvedProviderPathFromPSPath($ArtifactDir)
$previousTarget = $env:CARGO_TARGET_DIR

function Resolve-Makensis {
    param([string]$Explicit)
    if ($Explicit) {
        if (!(Test-Path -LiteralPath $Explicit -PathType Leaf)) {
            throw "makensis not found at explicit path: $Explicit"
        }
        return (Resolve-Path -LiteralPath $Explicit).Path
    }
    $fromPath = Get-Command makensis -ErrorAction SilentlyContinue | Select-Object -First 1 -ExpandProperty Source
    if ($fromPath -and (Test-Path -LiteralPath $fromPath -PathType Leaf)) {
        return $fromPath
    }
    $candidates = New-Object System.Collections.Generic.List[string]
    foreach ($std in @(
        'C:\Program Files (x86)\NSIS\makensis.exe',
        'C:\Program Files\NSIS\makensis.exe'
    )) {
        if (Test-Path -LiteralPath $std -PathType Leaf) {
            $candidates.Add($std)
        }
    }
    if ($env:LOCALAPPDATA) {
        $ebRoot = Join-Path $env:LOCALAPPDATA 'electron-builder\Cache'
        if (Test-Path -LiteralPath $ebRoot -PathType Container) {
            foreach ($found in @(Get-ChildItem -LiteralPath $ebRoot -Recurse -Filter 'makensis.exe' -File -ErrorAction SilentlyContinue)) {
                $candidates.Add($found.FullName)
            }
        }
    }
    if ($candidates.Count -gt 0) {
        return $candidates[0]
    }
    throw 'Cannot locate makensis.exe. Install NSIS 3.x or pass -MakensisPath.'
}

Push-Location -LiteralPath $root
try {
    $commit = (git rev-parse HEAD).Trim()
    if ($LASTEXITCODE -ne 0 -or !$commit) { throw 'Cannot resolve the source commit.' }

    $manifest = Get-Content -Raw Cargo.toml
    $workspace = [regex]::Match($manifest, '(?ms)^\[workspace\.package\][^\n]*\n(.*?)(?=^\[|\z)').Groups[1].Value
    $cargoVersion = [regex]::Match($workspace, '(?m)^version\s*=\s*"([^"]+)"').Groups[1].Value
    if (!$cargoVersion) { throw 'Cannot parse [workspace.package] version from Cargo.toml.' }

    $gpuiManifest = Get-Content -Raw crates/orava-gpui/Cargo.toml
    if ($gpuiManifest -notmatch '(?ms)\[\[bin\]\][^\[]*name\s*=\s*"Orava"') {
        throw 'crates/orava-gpui/Cargo.toml must declare [[bin]] name = "Orava".'
    }

    $nsiScript = Join-Path $root 'packaging/windows/orava.nsi'
    $iconPath = Join-Path $root 'crates/orava-gpui/assets/icon.ico'
    if (!(Test-Path -LiteralPath $nsiScript -PathType Leaf)) { throw "Missing NSIS script: $nsiScript" }
    if (!(Test-Path -LiteralPath $iconPath -PathType Leaf)) { throw "Missing app icon: $iconPath" }

    if (!$PSBoundParameters.ContainsKey('Version') -or !$Version) { $Version = $cargoVersion }
    if ($Version -notmatch '\A(0|[1-9][0-9]{0,4})\.(0|[1-9][0-9]{0,4})\.(0|[1-9][0-9]{0,4})\z') {
        throw 'Expected major.minor.patch without leading zeros.'
    }
    foreach ($part in $Version.Split('.')) {
        if ([int]$part -gt 65535) { throw 'Windows version components must fit in 16 bits.' }
    }
    if ($Version -cne $cargoVersion) {
        throw "Version mismatch: requested=$Version Cargo=$cargoVersion"
    }
    if ($ValidateOnly) {
        "Validated stable Orava $Version on $commit"
        return
    }

    $makensis = Resolve-Makensis -Explicit $MakensisPath

    if ((Test-Path -LiteralPath $TargetDir) -or (Test-Path -LiteralPath $ArtifactDir)) {
        throw 'Target and artifact directories must not already exist.'
    }
    New-Item -ItemType Directory -Path $TargetDir, $ArtifactDir | Out-Null

    $target = 'x86_64-pc-windows-msvc'
    $env:CARGO_TARGET_DIR = $TargetDir

    cargo build --release --locked --target $target -p orava-gpui
    if ($LASTEXITCODE -ne 0) { throw 'Rust release build for orava-gpui failed.' }

    $compiled = Join-Path $TargetDir "$target/release"
    $binary = Join-Path $compiled 'Orava.exe'
    if (!(Test-Path -LiteralPath $binary -PathType Leaf)) { throw "Missing application executable: $binary" }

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

    $verInfo = (Get-Item -LiteralPath $binary).VersionInfo
    $productVersion = $verInfo.ProductVersion
    if ($productVersion -notmatch ('\A' + [Regex]::Escape($Version) + '(\.0)?\z')) {
        throw "Unexpected binary ProductVersion: $productVersion"
    }
    if ($verInfo.ProductName -cne 'Orava' -or $verInfo.OriginalFilename -cne 'Orava.exe') {
        throw "Unexpected binary metadata: ProductName=$($verInfo.ProductName) OriginalFilename=$($verInfo.OriginalFilename)"
    }

    $download = "Orava_$($Version)_x64-setup.exe"
    $out = Join-Path $ArtifactDir $download

    & $makensis '/V3' '/INPUTCHARSET' 'UTF8' "/DVERSION=$Version" "/DEXE_PATH=$binary" "/DICON_PATH=$iconPath" "/DOUT_FILE=$out" $nsiScript
    if ($LASTEXITCODE -ne 0) { throw 'NSIS installer compilation failed.' }
    if (!(Test-Path -LiteralPath $out -PathType Leaf)) {
        throw "Expected NSIS installer not produced: $out"
    }

    $sha = (Get-FileHash -LiteralPath $out -Algorithm SHA256).Hash.ToLowerInvariant()
    $signature = (Get-AuthenticodeSignature -LiteralPath $out).Status
    $utf8NoBom = [System.Text.UTF8Encoding]::new($false)
    [System.IO.File]::WriteAllText(
        (Join-Path $ArtifactDir 'SHA256SUMS.txt'),
        "$sha  $download`n",
        $utf8NoBom
    )
    $buildInfo = @(
        "version=$Version"
        "source=$commit"
        "target=$target"
        'bundle=nsis'
        'channel=stable'
        "signature=$signature"
        "sha256=$sha"
    ) -join "`n"
    [System.IO.File]::WriteAllText(
        (Join-Path $ArtifactDir 'build-info.txt'),
        "$buildInfo`n",
        $utf8NoBom
    )
    "Built $download; SHA-256 $sha"
} finally {
    $env:CARGO_TARGET_DIR = $previousTarget
    Pop-Location
}
