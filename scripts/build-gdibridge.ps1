[CmdletBinding()]
param(
    [ValidateSet('Release', 'Debug')]
    [string]$Configuration = 'Release',
    [string]$OutputDirectory,
    [switch]$Test,
    [string]$TestFont,
    [string]$TestFace = 'Microsoft YaHei'
)
$ErrorActionPreference = 'Stop'
$repo = Split-Path $PSScriptRoot -Parent
$source = Join-Path $repo 'tools/GameL10n.GdiBridge'
$build = Join-Path $repo "target/gdibridge/$Configuration"
$cargoTarget = Join-Path $repo 'target/gdibridge/cargo'
if (-not $OutputDirectory) { $OutputDirectory = Join-Path $repo 'target/runtime/adapter-components' }
$OutputDirectory = [IO.Path]::GetFullPath($OutputDirectory)
New-Item -ItemType Directory -Force -Path $build, $OutputDirectory | Out-Null

$common = @('rustc', '--manifest-path', (Join-Path $source 'Cargo.toml'),
    '--target', 'i686-pc-windows-msvc', '--target-dir', $cargoTarget)
if (Test-Path -LiteralPath (Join-Path $source 'Cargo.lock')) { $common += '--locked' }
if ($Configuration -eq 'Release') { $common += '--release' }
$compiled = Join-Path $cargoTarget ('i686-pc-windows-msvc/' + $(if ($Configuration -eq 'Release') { 'release' } else { 'debug' }))
# The DLL is loaded by games without a separately installed CRT or Rust runtime.
& cargo @common --lib -- -C target-feature=+crt-static
if ($LASTEXITCODE -ne 0) { throw "GDI bridge build failed ($LASTEXITCODE)." }
$dll = Join-Path $OutputDirectory 'GameL10n.GdiBridge.dll'
[IO.File]::Copy((Join-Path $compiled 'gamel10n_gdibridge.dll'), $dll, $true)
Copy-Item -LiteralPath (Join-Path $source 'LICENSE') -Destination (Join-Path $OutputDirectory 'GameL10n.GdiBridge.LICENSE') -Force

if ($Test) {
    if (-not $TestFont) {
        $candidates = @(
            (Join-Path $env:WINDIR 'Fonts/msyh.ttc'),
            (Join-Path $env:WINDIR 'Fonts/simhei.ttf'),
            (Join-Path $env:WINDIR 'Fonts/msgothic.ttc')
        )
        $TestFont = $candidates | Where-Object { Test-Path -LiteralPath $_ -PathType Leaf } | Select-Object -First 1
        if ($TestFont -like '*simhei.ttf') { $TestFace = 'SimHei' }
        elseif ($TestFont -like '*msgothic.ttc') { $TestFace = 'MS Gothic' }
    }
    if (-not $TestFont -or -not (Test-Path -LiteralPath $TestFont -PathType Leaf)) {
        throw "Test CJK font not found: $TestFont"
    }
    $exe = Join-Path $build 'GdiBridgeTests.exe'
    & cargo @common --bin gdibridge-check -- -C target-feature=+crt-static
    if ($LASTEXITCODE -ne 0) { throw "GDI bridge test build failed ($LASTEXITCODE)." }
    [IO.File]::Copy((Join-Path $compiled 'gdibridge-check.exe'), $exe, $true)
    Copy-Item -LiteralPath $dll -Destination (Join-Path $build 'GameL10n.GdiBridge.dll') -Force
    Copy-Item -LiteralPath $TestFont -Destination (Join-Path $build 'test-font.ttc') -Force
    # UTF-16LE BOM-less mapping: slot 0 = '这' (U+8FD9), slot 1 = '—' (U+2014).
    [IO.File]::WriteAllBytes((Join-Path $build 'sjis_ext.bin'), [byte[]]@(0xD9, 0x8F, 0x14, 0x20))
    $ini = Join-Path $build 'GameL10n.GdiBridge.ini'
    $encoding = [Text.UnicodeEncoding]::new($false, $true)
    $scenarios = @(
        @{ Name = 'replace'; Mapping = 'sjis_ext.bin'; FontFile = 'test-font.ttc'; FontFace = $TestFace; MatchFace = 'BridgeAlias'; Weight = '0' },
        @{ Name = 'unmatched'; Mapping = 'sjis_ext.bin'; FontFile = 'test-font.ttc'; FontFace = $TestFace; MatchFace = 'DifferentFace'; Weight = '0' }
    )
    foreach ($scenario in $scenarios) {
        $text = "[Bridge]`r`nMapping=$($scenario.Mapping)`r`nFontFile=$($scenario.FontFile)`r`nFontFace=$($scenario.FontFace)`r`nMatchFace=$($scenario.MatchFace)`r`nWeight=$($scenario.Weight)`r`n"
        [IO.File]::WriteAllText($ini, $text, $encoding)
        & $exe direct $scenario.Name $TestFace
        if ($LASTEXITCODE -ne 0) { throw "GDI bridge scenario '$($scenario.Name)' failed ($LASTEXITCODE)." }
    }
    # Leave a useful fixture for an independent PE-import-retargeting check.
    [IO.File]::WriteAllText($ini, "[Bridge]`r`nMapping=sjis_ext.bin`r`nFontFile=test-font.ttc`r`nFontFace=$TestFace`r`nMatchFace=BridgeAlias`r`nWeight=0`r`n", $encoding)
}
Get-Item -LiteralPath $dll | Select-Object FullName, Length
