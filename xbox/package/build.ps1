#Requires -Version 5.1
<#
.SYNOPSIS
    Builds an Xbox runtime package: the UWP host plus one JS engine, staged for npm publish.

.DESCRIPTION
    The host (xbox/host, NativeScriptXbox.exe) is engine-agnostic: it imports the runtime's C API
    from the nativescript.dll next to it. -Engine picks the runtime built into that DLL and the
    package it is staged into:

        build.ps1                     # @nativescript/xbox          (V8, jitless)   xbox/package
        build.ps1 -Engine quickjs     # @nativescript/xbox-quickjs  (QuickJS)       xbox/package-quickjs
        build.ps1 -Engine hermes      # @nativescript/xbox-hermes   (Hermes)        xbox/package-hermes

    <package>/framework/host/ gets:
        NativeScriptXbox.exe                      the host
        nativescript.dll                          the runtime (+ the engine's DLLs, e.g. hermes.dll)
        vcruntime140.dll, vcruntime140_1.dll,     the OneCore VC++ runtime (UWP apps can't use the
        msvcp140.dll                              desktop redistributable)

    The manifest template and the default tile images are shared: they live in
    xbox/package/framework and a variant build copies them into its package.

    Plugin natives (NativeScript.Widgets, Mason, canvas addons, ...) are not part of the package:
    each plugin ships them in platforms/xbox/<arch>/ and the CLI stages them per app.

    PDBs go to <package>/symbols/ (not published), for symbolizing console crash dumps.

    Needs Visual Studio (or Build Tools) with the C++ x64 tools and the Windows SDK, and clang-cl
    (LLVM) for QuickJS.
#>
param(
    [ValidateSet('classic', 'quickjs', 'hermes')]
    [string]$Engine = 'classic'
)

Set-StrictMode -Version Latest
$ErrorActionPreference = 'Stop'

$SharedDir = $PSScriptRoot
$RepoRoot = (Resolve-Path (Join-Path $SharedDir '..\..')).Path
$Target = 'x86_64-pc-windows-msvc'

# Per engine: the package folder, how its nativescript.dll is built and where it lands, and the
# engine DLLs to stage beside it.
$Engines = @{
    classic = @{
        Package = 'package'
        Cargo   = @('build', '--release', '-p', 'nativescript', '--lib', '--target', $Target, '--features', 'xbox')
        Out     = "target\$Target\release"
        Lib     = 'nativescript'
        Dlls    = @()
    }
    quickjs = @{
        Package = 'package-quickjs'
        Cargo   = @('build', '--release', '--lib', '--manifest-path', 'packages\windows-quickjs\Cargo.toml', '--features', 'xbox')
        Out     = 'packages\windows-quickjs\target\release'
        Lib     = 'windows_quickjs'
        Dlls    = @()
    }
    hermes  = @{
        Package = 'package-hermes'
        # --no-default-features: the uwp/x64 Hermes build (OS ICU, VC++ runtime from the
        # Microsoft.VCLibs framework package; it needs package identity, which an Xbox app has).
        Cargo   = @('build', '--release', '--lib', '--manifest-path', 'packages\windows-hermes\Cargo.toml', '--no-default-features', '--features', 'xbox')
        Out     = 'packages\windows-hermes\target\release'
        Lib     = 'windows_hermes'
        Dlls    = @('hermes.dll')
    }
}
$Info = $Engines[$Engine]
$PackageDir = Join-Path $RepoRoot "xbox\$($Info.Package)"
$HostDir = Join-Path $PackageDir 'framework\host'
$SymbolsDir = Join-Path $PackageDir 'symbols'

function Invoke-Cargo([string[]]$CargoArgs) {
    Write-Host "cargo $($CargoArgs -join ' ')"
    Push-Location $RepoRoot
    try {
        & cargo @CargoArgs
        if ($LASTEXITCODE -ne 0) { throw "cargo failed ($LASTEXITCODE)" }
    } finally {
        Pop-Location
    }
}

$targetRoot = if ($env:CARGO_TARGET_DIR) { $env:CARGO_TARGET_DIR } else { Join-Path $RepoRoot 'target' }

# The host (same exe for every engine).
Invoke-Cargo @('build', '--release', '-p', 'xbox-host', '--target', $Target)
$hostOut = Join-Path $targetRoot "$Target\release"

# The runtime DLL. The engine packages are excluded from the root workspace, so without
# CARGO_TARGET_DIR they build into their own target/ dir.
Invoke-Cargo $Info.Cargo
$libOut = if ($Engine -eq 'classic') { $hostOut }
    elseif ($env:CARGO_TARGET_DIR) { Join-Path $env:CARGO_TARGET_DIR 'release' }
    else { Join-Path $RepoRoot $Info.Out }

if (Test-Path $HostDir) { Remove-Item -Recurse -Force $HostDir }
New-Item -ItemType Directory -Force $HostDir, $SymbolsDir | Out-Null
Copy-Item (Join-Path $hostOut 'NativeScriptXbox.exe') $HostDir
Copy-Item (Join-Path $libOut "$($Info.Lib).dll") (Join-Path $HostDir 'nativescript.dll')
foreach ($dll in $Info.Dlls) {
    $src = Join-Path $libOut $dll
    if (-not (Test-Path $src)) { throw "Engine DLL not found: $src" }
    Copy-Item $src $HostDir
}
foreach ($pdb in @((Join-Path $hostOut 'NativeScriptXbox.pdb'), (Join-Path $libOut "$($Info.Lib).pdb"))) {
    if (Test-Path $pdb) { Copy-Item $pdb $SymbolsDir }
}

# OneCore CRT from the newest VC toolset.
$vswhere = Join-Path ${env:ProgramFiles(x86)} 'Microsoft Visual Studio\Installer\vswhere.exe'
$vs = & $vswhere -latest -products * -requires Microsoft.VisualStudio.Component.VC.Tools.x86.x64 -property installationPath
if (-not $vs) { throw 'Visual Studio with the C++ x64 tools was not found.' }
$crt = Get-ChildItem (Join-Path $vs 'VC\Redist\MSVC\*\onecore\x64\Microsoft.VC*.CRT') -Directory |
    Sort-Object FullName | Select-Object -Last 1
if (-not $crt) { throw "The OneCore VC++ runtime was not found under $vs\VC\Redist\MSVC." }
foreach ($dll in 'vcruntime140.dll', 'vcruntime140_1.dll', 'msvcp140.dll') {
    Copy-Item (Join-Path $crt.FullName $dll) $HostDir
}

# A variant package gets the shared manifest template and images.
if ($Engine -ne 'classic') {
    $shared = Join-Path $SharedDir 'framework'
    $assets = Join-Path $PackageDir 'framework\Assets'
    if (Test-Path $assets) { Remove-Item -Recurse -Force $assets }
    Copy-Item -Recurse (Join-Path $shared 'Assets') $assets
    $manifest = Get-Content -Raw (Join-Path $shared 'AppxManifest.template.xml')
    if ($Engine -eq 'hermes') {
        # The uwp Hermes build links the app flavor of the VC++ runtime (vcruntime140_app.dll ...),
        # which comes from the Microsoft.VCLibs framework package.
        $vclibs = '    <PackageDependency Name="Microsoft.VCLibs.140.00" MinVersion="14.0.30035.0" ' +
            'Publisher="CN=Microsoft Corporation, O=Microsoft Corporation, L=Redmond, S=Washington, C=US" />'
        $manifest = $manifest -replace '(\s*</Dependencies>)', "`r`n$vclibs`$1"
    }
    Set-Content -NoNewline -Path (Join-Path $PackageDir 'framework\AppxManifest.template.xml') -Value $manifest
}

Write-Host "Staged @nativescript/xbox ($Engine) in $HostDir"
Get-ChildItem $HostDir | Select-Object Name, Length | Format-Table -AutoSize
