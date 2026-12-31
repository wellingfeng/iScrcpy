<#
.SYNOPSIS
    Cross-compile the optional pure-USB ReplayKit Broadcast Extension object/binary on Windows using XCodeCross.
    Note: Most users on iOS 17-27 do NOT need this extension because iScrcpy works zero-app via
    CoreDevice HID + AirPlay 60fps (iOS 17-26) or CoreDevice DisplayStream (iOS 27+).
#>
param(
    [string]$XCrossRoot = "D:\XCodeCross",
    [string]$OutDir = "$PSScriptRoot\..\.ultragamestudio\temp\agent-ios-build"
)

$ErrorActionPreference = "Stop"
New-Item -ItemType Directory -Force -Path $OutDir | Out-Null

$cc = Join-Path $XCrossRoot "bin\xcross-cc.exe"
if (-not (Test-Path $cc)) {
    throw "XCodeCross not found at $cc"
}

Write-Host "Cross-compiling BroadcastExt SampleHandler.m for iphoneos arm64..."
& $cc -arch arm64 `
    -ObjC -fobjc-arc -O2 -c `
    "-miphoneos-version-min=16.0" `
    "$PSScriptRoot\BroadcastExt\SampleHandler.m" `
    -o "$OutDir\SampleHandler.o"

if ($LASTEXITCODE -ne 0) {
    throw "Failed to compile SampleHandler.m"
}
Write-Host "[OK] Compiled $OutDir\SampleHandler.o for iOS arm64!"
