param(
    [Parameter(Mandatory)]
    [ValidateScript({
        if ($_ -notmatch '\A(0|[1-9][0-9]{0,4})\.(0|[1-9][0-9]{0,4})\.(0|[1-9][0-9]{0,4})\z') { return $false }
        foreach ($part in $_.Split('.')) { if ([int]$part -gt 65535) { return $false } }
        return $true
    })]
    [string]$Version,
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
if ($LASTEXITCODE -ne 0) { throw 'Unable to read source commit.' }
$target = 'x86_64-pc-windows-msvc'
$patch = Join-Path $PSScriptRoot 'identity.patch'
$config = @{
    version = $Version
    productName = 'Orava Dev Preview'
    identifier = 'io.github.xinqisong.orava.devpreview'
    mainBinaryName = 'OravaDevPreview'
    build = @{ devUrl = $null; beforeBuildCommand = $null }
    bundle = @{ windows = @{ nsis = @{ installerIcon = 'icons/icon.ico'; installMode = 'currentUser' } } }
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
    $config | ConvertTo-Json -Depth 8 | Set-Content -LiteralPath $configPath -Encoding utf8NoBOM

    git apply -- $patch
    if ($LASTEXITCODE -ne 0) { throw 'Unable to apply isolated preview identity.' }
    $env:CARGO_TARGET_DIR = $TargetDir
    $env:CARGO_PROFILE_DEV_DEBUG = '0'
    $env:CARGO_PROFILE_DEV_DEBUG_ASSERTIONS = 'true'
    $env:CARGO_PROFILE_DEV_INCREMENTAL = 'false'

    Push-Location -LiteralPath (Join-Path $root 'app')
    try {
        pnpm build
        if ($LASTEXITCODE -ne 0) { throw 'Frontend build failed.' }
        pnpm exec tauri build --debug --target $target --config $configPath --bundles nsis --features tauri/custom-protocol -- --locked
        if ($LASTEXITCODE -ne 0) { throw 'Tauri NSIS build failed.' }
    } finally {
        Pop-Location
    }

    $compiled = Join-Path $TargetDir "$target/debug"
    $binary = Join-Path $compiled 'OravaDevPreview.exe'
    if (!(Test-Path -LiteralPath $binary -PathType Leaf)) { throw 'Missing Dev Preview application executable.' }
    $reader = [IO.BinaryReader]::new([IO.File]::OpenRead($binary))
    try {
        if ($reader.ReadUInt16() -ne 0x5A4D) { throw 'Invalid Windows application executable.' }
        $reader.BaseStream.Position = 0x3C
        $reader.BaseStream.Position = $reader.ReadUInt32()
        if ($reader.ReadUInt32() -ne 0x00004550 -or $reader.ReadUInt16() -ne 0x8664) {
            throw 'The packaged application is not Windows x64.'
        }
    } finally {
        $reader.Dispose()
    }

    $installers = @(Get-ChildItem -LiteralPath (Join-Path $compiled 'bundle/nsis') -File -Filter '*.exe')
    if ($installers.Count -ne 1 -or $installers[0].Name -ne "Orava Dev Preview_${Version}_x64-setup.exe") {
        throw 'Expected exactly one correctly named Windows x64 Dev Preview NSIS installer.'
    }
    $installer = $installers[0]
    $out = Join-Path $ArtifactDir $installer.Name
    Copy-Item -LiteralPath $installer.FullName -Destination $out
    $sha = (Get-FileHash -LiteralPath $out -Algorithm SHA256).Hash.ToLowerInvariant()
    "$sha  $($installer.Name)" | Set-Content -LiteralPath (Join-Path $ArtifactDir 'SHA256SUMS.txt') -Encoding utf8NoBOM
    @(
        "version=$Version"
        "source=$commit"
        "target=$target"
        'bundle=nsis'
        'profile=dev-preview'
        "sha256=$sha"
    ) | Set-Content -LiteralPath (Join-Path $ArtifactDir 'build-info.txt') -Encoding utf8NoBOM
    "Built $($installer.Name); SHA-256 $sha"
} finally {
    Pop-Location
}
