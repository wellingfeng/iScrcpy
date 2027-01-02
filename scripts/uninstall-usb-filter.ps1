#Requires -Version 5.1
<#
.SYNOPSIS
  完整移除为 Apple 移动设备安装的 libusb-win32 逐设备 UpperFilter 滤镜驱动，
  将设备 100% 恢复为原厂 Apple USB 驱动栈。
#>
param(
    [string]$InstanceId = "",
    [string]$Serial = ""
)

$ErrorActionPreference = "Stop"

# UI language: inherited from the parent iscrcpy process via ISCRCPY_LANG (zh / en)
$script:uiLang = "zh"
if ($env:ISCRCPY_LANG -and ($env:ISCRCPY_LANG -notlike "zh*")) { $script:uiLang = "en" }
function T {
    param([string]$zh, [string]$en)
    if ($script:uiLang -eq "zh") { return $zh } else { return $en }
}

$principal = New-Object Security.Principal.WindowsPrincipal([Security.Principal.WindowsIdentity]::GetCurrent())
if (-not $principal.IsInRole([Security.Principal.WindowsBuiltInRole]::Administrator)) {
    Write-Host "[iScrcpy] $(T '需要管理员权限卸载逐设备 USB 滤镜驱动，正在请求 UAC 提权...' 'Administrator rights are required to uninstall the per-device USB filter driver; requesting UAC elevation...')" -ForegroundColor Yellow
    $argList = @("-NoProfile", "-ExecutionPolicy", "Bypass", "-File", "`"$PSCommandPath`"")
    if ($InstanceId) { $argList += @("-InstanceId", "`"$InstanceId`"") }
    if ($Serial) { $argList += @("-Serial", "`"$Serial`"") }
    try {
        $proc = Start-Process -FilePath "powershell.exe" -ArgumentList $argList -Verb RunAs -PassThru -Wait
        exit $proc.ExitCode
    } catch [System.ComponentModel.Win32Exception] {
        if ($_.Exception.NativeErrorCode -eq 1223) {
            Write-Host "[iScrcpy] $(T '已取消管理员权限（UAC）授权。' 'Administrator (UAC) authorization cancelled.')" -ForegroundColor Yellow
            exit 1223
        }
        throw
    }
}

$RepoRoot = Split-Path -Parent $PSScriptRoot
$filterExe = Join-Path $RepoRoot "drivers\libusb-win32\amd64\install-filter.exe"
if (-not (Test-Path $filterExe)) {
    throw "$(T '未找到' 'Not found'): $filterExe"
}

$parents = @(Get-PnpDevice | Where-Object {
    $_.InstanceId -match '^USB\\VID_05AC&PID_[0-9A-Fa-f]{4}\\[^\\&]+$' -and
    $_.InstanceId -notmatch '&MI_'
})

if ($InstanceId) {
    $targets = @($parents | Where-Object { $_.InstanceId -ieq $InstanceId })
} elseif ($Serial) {
    $norm = ($Serial -replace '[^A-Za-z0-9]', '').ToUpperInvariant()
    $targets = @($parents | Where-Object {
        $devSer = (($_.InstanceId -split '\\')[-1] -replace '[^A-Za-z0-9]', '').ToUpperInvariant()
        $devSer -eq $norm
    })
} else {
    $targets = @($parents | Where-Object {
        $f = (Get-ItemProperty -Path "HKLM:\SYSTEM\CurrentControlSet\Enum\$($_.InstanceId)" -Name "UpperFilters" -ErrorAction SilentlyContinue).UpperFilters
        $f -contains "libusb0"
    })
}

if ($targets.Count -eq 0) {
    Write-Host "[iScrcpy] $(T '当前没有挂载 libusb0 滤镜的 Apple 设备。' 'No Apple devices currently have the libusb0 filter attached.')" -ForegroundColor Green
    exit 0
}

$amdsName = "Apple Mobile Device Service"
$amdsSvc = Get-Service -Name $amdsName -ErrorAction SilentlyContinue
$amdsWasRunning = ($amdsSvc -and $amdsSvc.Status -eq "Running")

try {
    if ($amdsWasRunning) {
        Write-Host "[iScrcpy] $(T '正在临时暂停' 'Temporarily stopping') $amdsName $(T '以释放 USB 句柄...' 'to release USB handles...')" -ForegroundColor Yellow
        Stop-Service -Name $amdsName -Force -ErrorAction SilentlyContinue
        for ($w = 0; $w -lt 20; $w++) {
            $s = Get-Service -Name $amdsName -ErrorAction SilentlyContinue
            if (-not $s -or $s.Status -eq "Stopped") { break }
            Start-Sleep -Milliseconds 300
        }
    }

    foreach ($t in $targets) {
        Write-Host "[iScrcpy] $(T '正在卸载设备滤镜' 'Uninstalling device filter'): $($t.InstanceId)" -ForegroundColor Cyan
        & $filterExe "u" "-di=$($t.InstanceId)" 2>&1 | ForEach-Object { Write-Host "  $_" }
        & pnputil.exe /restart-device "$($t.InstanceId)" 2>&1 | ForEach-Object { Write-Host "  $_" }
    }
} finally {
    if ($amdsWasRunning) {
        Write-Host "[iScrcpy] $(T '正在恢复' 'Restarting') $amdsName..." -ForegroundColor Yellow
        Start-Service -Name $amdsName -ErrorAction SilentlyContinue
    }
}

Write-Host "[iScrcpy] $(T '✅ 已卸载 libusb0 逐设备滤镜并恢复原厂 Apple USB 驱动栈。' '✅ Removed the libusb0 per-device filter and restored the stock Apple USB driver stack.')" -ForegroundColor Green
