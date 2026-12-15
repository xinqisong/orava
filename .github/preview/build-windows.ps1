param(
    [Parameter(Mandatory)]
    [ValidateScript({
        if ($_ -notmatch '\A(0|[1-9][0-9]{0,4})\.(0|[1-9][0-9]{0,4})\.(0|[1-9][0-9]{0,4})\z') { return $false }
        foreach ($part in $_.Split('.')) { if ([int]$part -gt 65535) { return $false } }
        return $true
    })]
    [string]$Version,
    [Parameter(Mandatory)][ValidatePattern('\A[a-f0-9]{40}\z')][string]$ExpectedCommit,
    [Parameter(Mandatory)][string]$TargetDir,
    [Parameter(Mandatory)][string]$ArtifactDir,
    [switch]$ValidateOnly
)

$ErrorActionPreference = 'Stop'
if (!$ValidateOnly -and ($env:GITHUB_ACTIONS -ne 'true' -or $env:RUNNER_OS -ne 'Windows')) {
    throw 'Building this preview is restricted to an isolated GitHub-hosted Windows workflow.'
}
$root = (git rev-parse --show-toplevel)
if ($LASTEXITCODE -ne 0 -or !$root) { throw 'Run from an isolated repository checkout.' }
$commit = (git rev-parse HEAD)
if ($LASTEXITCODE -ne 0 -or $commit -cne $ExpectedCommit) {
    throw 'Main moved or the requested commit did not match; no installer was built.'
}
$target = 'x86_64-pc-windows-msvc'
$patch = Join-Path $PSScriptRoot 'identity.patch'
$feature = 'dev-preview-glass-tuning'
$config = @{
    version = $Version
    productName = 'Orava'
    identifier = 'io.github.xinqisong.orava.devpreview'
    mainBinaryName = 'OravaDevPreview'
    build = @{ devUrl = $null; beforeBuildCommand = $null }
    bundle = @{ windows = @{ nsis = @{ installerIcon = 'icons/icon.ico'; installMode = 'currentUser' } } }
}
# Preserve the existing NSIS registration/install directory so the preview cannot replace stable Orava.
# Only the installer uses this label; the running application still displays Orava.
$nsisConfig = @{ productName = 'Orava Dev Preview' }

function Assert-GlassBundle([bool]$Preview) {
    $files = @(Get-ChildItem -LiteralPath 'dist/assets' -File -Filter '*.js')
    if (!$files.Count) { throw 'Missing bundled frontend JavaScript.' }
    $marker = [bool]($files | Select-String -SimpleMatch '__ORAVA_DEV_GLASS_TUNING__' -List)
    $storage = [bool]($files | Select-String -SimpleMatch 'orava.light-glass-tuning.v1' -List)
    if ($marker -ne $Preview -or $storage -ne $Preview) {
        throw "Unexpected glass tuning gate in frontend assets (preview=$Preview)."
    }
}

Push-Location -LiteralPath $root
try {
    git apply --check -- $patch
    if ($LASTEXITCODE -ne 0) { throw 'Dev Preview identity patch must apply exactly; no installer was built.' }
    if ($ValidateOnly) {
        "Validated Dev Preview identity patch and version $Version on $commit"
        return
    }

    if ((Test-Path -LiteralPath $TargetDir) -or (Test-Path -LiteralPath $ArtifactDir)) {
        throw 'Target and artifact directories must not already exist.'
    }
    New-Item -ItemType Directory -Path $TargetDir, $ArtifactDir | Out-Null
    $configPath = Join-Path $TargetDir 'orava-dev-preview.json'
    $bundlePath = Join-Path $TargetDir 'orava-nsis-identity.json'
    $config | ConvertTo-Json -Depth 8 | Set-Content -LiteralPath $configPath -Encoding utf8NoBOM
    $nsisConfig | ConvertTo-Json -Depth 8 | Set-Content -LiteralPath $bundlePath -Encoding utf8NoBOM

    git apply -- $patch
    if ($LASTEXITCODE -ne 0) { throw 'Unable to apply isolated preview identity.' }
    $env:CARGO_TARGET_DIR = $TargetDir

    Push-Location -LiteralPath (Join-Path $root 'app')
    try {
        [Environment]::SetEnvironmentVariable('VITE_ORAVA_DEV_PREVIEW_GLASS', $null)
        pnpm build
        if ($LASTEXITCODE -ne 0) { throw 'Formal frontend validation failed.' }
        Assert-GlassBundle $false
        $env:VITE_ORAVA_DEV_PREVIEW_GLASS = '1'
        pnpm build
        if ($LASTEXITCODE -ne 0) { throw 'Preview frontend build failed.' }
        Assert-GlassBundle $true
        [Environment]::SetEnvironmentVariable('VITE_ORAVA_DEV_PREVIEW_GLASS', $null)

        # Use a release binary with the one explicit preview feature, not Tauri's debug mode.
        pnpm exec tauri build --ci --no-bundle --no-sign --target $target --config $configPath --features "$feature,tauri/custom-protocol" -- --locked
        if ($LASTEXITCODE -ne 0) { throw 'Tauri preview binary build failed.' }
        pnpm exec tauri bundle --ci --no-sign --target $target --config $configPath --config $bundlePath --features "$feature,tauri/custom-protocol" --bundles nsis
        if ($LASTEXITCODE -ne 0) { throw 'Tauri NSIS bundling failed.' }
    } finally {
        Pop-Location
    }

    $compiled = Join-Path $TargetDir "$target/release"
    $binary = Join-Path $compiled 'OravaDevPreview.exe'
    if (!(Test-Path -LiteralPath $binary -PathType Leaf)) { throw 'Missing Dev Preview application executable.' }
    $reader = [IO.BinaryReader]::new([IO.File]::OpenRead($binary))
    try {
        if ($reader.ReadUInt16() -ne 0x5A4D) { throw 'Invalid Windows application executable.' }
        $reader.BaseStream.Position = 0x3C
        $peOffset = $reader.ReadUInt32()
        $reader.BaseStream.Position = $peOffset
        if ($reader.ReadUInt32() -ne 0x00004550 -or $reader.ReadUInt16() -ne 0x8664) {
            throw 'The packaged application is not Windows x64.'
        }
        $reader.BaseStream.Position = $peOffset + 24 + 68
        if ($reader.ReadUInt16() -ne 2) { throw 'Expected a Windows GUI subsystem without a console.' }
    } finally {
        $reader.Dispose()
    }
    $productVersion = (Get-Item -LiteralPath $binary).VersionInfo.ProductVersion
    if ($productVersion -notmatch ('\A' + [Regex]::Escape($Version) + '(\.0)?\z')) {
        throw "Unexpected binary version: $productVersion"
    }
    $binaryStrings = [Text.Encoding]::ASCII.GetString([IO.File]::ReadAllBytes($binary))
    if (!$binaryStrings.Contains('__ORAVA_DEV_GLASS_TUNING__') -or
        !$binaryStrings.Contains('devpreview_device_identity_secret_v1')) {
        throw 'Preview build is missing the native gate or isolated device identity.'
    }

    $installers = @(Get-ChildItem -LiteralPath (Join-Path $compiled 'bundle/nsis') -File -Filter '*.exe')
    if ($installers.Count -ne 1 -or $installers[0].Name -ne "Orava Dev Preview_$($Version)_x64-setup.exe") {
        throw 'Expected exactly one correctly named isolated Windows x64 NSIS installer.'
    }
    $installer = $installers[0]
    $download = "Orava_$($Version)_x64-setup.exe"
    $out = Join-Path $ArtifactDir $download
    Copy-Item -LiteralPath $installer.FullName -Destination $out
    $sha = (Get-FileHash -LiteralPath $out -Algorithm SHA256).Hash.ToLowerInvariant()
    $signature = (Get-AuthenticodeSignature -LiteralPath $out).Status
    "$sha  $download" | Set-Content -LiteralPath (Join-Path $ArtifactDir 'SHA256SUMS.txt') -Encoding utf8NoBOM
    @(
        "version=$Version"
        "source=$commit"
        "target=$target"
        'bundle=nsis'
        'profile=dev-preview'
        'glass-tuning=enabled'
        'formal-frontend-glass-tuning=disabled'
        "signature=$signature"
        "sha256=$sha"
    ) | Set-Content -LiteralPath (Join-Path $ArtifactDir 'build-info.txt') -Encoding utf8NoBOM
    "Built $download; SHA-256 $sha"
} finally {
    Pop-Location
}
