param(
    [string]$Compiler
)

$ErrorActionPreference = 'Stop'
$repo = Split-Path -Parent $PSScriptRoot
$target = 'x86_64-pc-windows-msvc'

if (!$Compiler) {
    $pathCompiler = Get-Command ISCC.exe -ErrorAction SilentlyContinue
    $candidates = @(
        $pathCompiler.Source
        "$env:LOCALAPPDATA\Programs\Inno Setup 6\ISCC.exe"
        "${env:ProgramFiles(x86)}\Inno Setup 6\ISCC.exe"
    )
    $Compiler = $candidates | Where-Object { $_ -and (Test-Path -LiteralPath $_ -PathType Leaf) } | Select-Object -First 1
}
if (!$Compiler) {
    throw 'Inno Setup 6.7 or later is required. Pass the path to ISCC.exe with -Compiler.'
}

Push-Location -LiteralPath $repo
try {
    $json = cargo metadata --locked --no-deps --format-version 1
    if ($LASTEXITCODE) { throw 'cargo metadata failed' }
    $metadata = $json | ConvertFrom-Json
    $version = ($metadata.packages | Where-Object name -eq 'vr2normal').version
    cargo build --locked --release --bins --target $target
    if ($LASTEXITCODE) { throw 'Release build failed' }

    $releaseDir = Join-Path $metadata.target_directory "$target\release"
    $installerDir = Join-Path $metadata.target_directory 'installer'
    & $Compiler "/DAppVersion=$version" "/DReleaseDir=$releaseDir" "/DInstallerDir=$installerDir" (Join-Path $PSScriptRoot 'windows.iss')
    if ($LASTEXITCODE) { throw 'Installer compilation failed' }

    $dist = Join-Path $metadata.target_directory 'dist'
    New-Item -ItemType Directory -Path $dist -Force | Out-Null
    $zip = Join-Path $dist "FrameSteer-VR-$version-windows-x64.zip"
    $files = @("$releaseDir\vr2normal.exe", "$releaseDir\vr2normal-cli.exe", 'README.md', 'LICENSE')
    Compress-Archive -LiteralPath $files -DestinationPath $zip -Force
    $setup = "FrameSteer-VR-Setup-$version-x64.exe"
    Copy-Item -LiteralPath (Join-Path $installerDir $setup) -Destination $dist -Force
    Get-Item -LiteralPath (Join-Path $dist $setup), $zip
} finally {
    Pop-Location
}
