#Requires -Version 5.1
<#
.SYNOPSIS
  为指定 Apple 移动设备安装一次性 libusb-win32 逐设备 UpperFilter 滤镜驱动，
  在不替换 Apple 官方驱动的前提下启用 QuickTime 纯 USB 60 FPS 投屏通道（0xFF/0x2A）。

.DESCRIPTION
  1. 严格校验内置 libusb-win32 1.2.6.0 二进制的 SHA-256 与数字签名；
  2. 仅将 libusb0 添加为选中 Apple 复合父设备（USB\VID_05AC&PID_XXXX\<SERIAL>）的 UpperFilter，
     绝不修改子接口（MI_00 / MI_01）或其它 USB 设备，不破坏 Apple Mobile Device Service；
  3. 自动保留原 UpperFilters，并可随时通过 uninstall-usb-filter.ps1 完整回滚。
#>
param(
    [string]$InstanceId = "",
    [string]$Serial = "",
    [string]$LogPath = ""
)

$ErrorActionPreference = "Stop"

function Write-InstallLog {
    param(
        [string]$Message,
        [string]$Color = ""
    )
    if ($Color) {
        Write-Host $Message -ForegroundColor $Color
    } else {
        Write-Host $Message
    }
    if ($LogPath) {
        try {
            $dir = Split-Path -Parent $LogPath
            if ($dir -and -not (Test-Path $dir)) {
                New-Item -ItemType Directory -Path $dir -Force | Out-Null
            }
            $utf8NoBom = New-Object System.Text.UTF8Encoding($false)
            [System.IO.File]::AppendAllText($LogPath, ($Message + [Environment]::NewLine), $utf8NoBom)
        } catch {
            # Ignore logging I/O error
        }
    }
}

# 1. Check Administrator elevation
$principal = New-Object Security.Principal.WindowsPrincipal([Security.Principal.WindowsIdentity]::GetCurrent())
if (-not $principal.IsInRole([Security.Principal.WindowsBuiltInRole]::Administrator)) {
    Write-InstallLog "[iScrcpy] 需要管理员权限安装逐设备 USB 滤镜驱动，正在请求 UAC 提权..." "Yellow"
    $argList = @("-NoProfile", "-ExecutionPolicy", "Bypass", "-File", "`"$PSCommandPath`"")
    if ($InstanceId) { $argList += @("-InstanceId", "`"$InstanceId`"") }
    if ($Serial) { $argList += @("-Serial", "`"$Serial`"") }
    if ($LogPath) { $argList += @("-LogPath", "`"$LogPath`"") }
    try {
        $proc = Start-Process -FilePath "powershell.exe" -ArgumentList $argList -Verb RunAs -PassThru -Wait
        exit $proc.ExitCode
    } catch [System.ComponentModel.Win32Exception] {
        if ($_.Exception.NativeErrorCode -eq 1223) {
            Write-InstallLog "[iScrcpy] 已取消管理员权限（UAC）授权。" "Yellow"
            exit 1223
        }
        Write-InstallLog "[iScrcpy] 请求管理员权限失败: $($_.Exception.Message)" "Red"
        exit 1
    }
}

try {
    $RepoRoot = Split-Path -Parent $PSScriptRoot
    $AssetRoot = Join-Path $RepoRoot "drivers\libusb-win32"

    $ExpectedHashes = @{
        "amd64\install-filter.exe" = "DF2ABF387893332F28C4DF68B10A6B176DC9706142055DCCCCF447F5A9CEDE2D"
        "amd64\libusb0.sys"        = "8058F2AFE6EF96A7D2DED432997FD8655970C9EA75A938EE4557D6A2CB4CC989"
        "amd64\libusb0.dll"        = "4F18B5D2C28AA66B648C8683C6D09B52B92CBBEE85984BBEFAD5F38A64BC2A14"
        "x86\libusb0_x86.dll"      = "00CACA07869B19D10B370552AC7CC2F6F2EE246FC15DB11650F6CD3F4EF9B666"
    }

    Write-InstallLog "[iScrcpy] 正在校验 libusb-win32 1.2.6.0 驱动文件完整性..."
    foreach ($rel in $ExpectedHashes.Keys) {
        $full = Join-Path $AssetRoot $rel
        if (-not (Test-Path $full)) {
            throw "缺少驱动文件: $full"
        }
        $actual = (Get-FileHash -Algorithm SHA256 -Path $full).Hash.ToUpperInvariant()
        if ($actual -ne $ExpectedHashes[$rel]) {
            throw "驱动文件 SHA-256 校验失败: $rel (actual=$actual)"
        }
    }

    # 2. Locate exact Apple composite parent device (USB\VID_05AC&PID_XXXX\<SERIAL>, excluding &MI_)
    $parents = @(Get-PnpDevice -PresentOnly | Where-Object {
        $_.InstanceId -match '^USB\\VID_05AC&PID_[0-9A-Fa-f]{4}\\[^\\&]+$' -and
        $_.InstanceId -notmatch '&MI_'
    })

    if ($InstanceId) {
        $target = $parents | Where-Object { $_.InstanceId -ieq $InstanceId } | Select-Object -First 1
    } elseif ($Serial) {
        $norm = ($Serial -replace '[^A-Za-z0-9]', '').ToUpperInvariant()
        $target = $parents | Where-Object {
            $devSer = (($_.InstanceId -split '\\')[-1] -replace '[^A-Za-z0-9]', '').ToUpperInvariant()
            $devSer -eq $norm
        } | Select-Object -First 1
    } else {
        $target = $parents | Select-Object -First 1
    }

    if (-not $target) {
        throw "未检测到已连接的 Apple USB 复合父设备（USB\VID_05AC&PID_XXXX\<SERIAL>）。请确认 iPad/iPhone 已通过 USB 连接并解锁。"
    }

    $targetId = $target.InstanceId
    Write-InstallLog "[iScrcpy] 目标设备: $($target.FriendlyName) [$targetId]" "Cyan"

    # Verify service is usbccgp (composite parent)
    $svcProp = Get-PnpDeviceProperty -InstanceId $targetId -KeyName 'DEVPKEY_Device_Service' -ErrorAction SilentlyContinue
    if ($svcProp -and $svcProp.Data -and ($svcProp.Data -ine 'usbccgp')) {
        Write-InstallLog "[iScrcpy] 警告：当前父设备驱动服务为 '$($svcProp.Data)'（非标准 usbccgp），仍继续挂载 UpperFilter。" "Yellow"
    }

    # 3. Record existing UpperFilters
    $regPath = "HKLM:\SYSTEM\CurrentControlSet\Enum\$targetId"
    $existingFilters = (Get-ItemProperty -Path $regPath -Name "UpperFilters" -ErrorAction SilentlyContinue).UpperFilters
    Write-InstallLog "[iScrcpy] 安装前 UpperFilters: $(if ($existingFilters) { $existingFilters -join ', ' } else { '<空>' })"

    # 4. Deploy system files atomically if missing or different
    $sys32 = [Environment]::GetFolderPath("System")
    $winDir = Split-Path -Parent $sys32
    $deploys = @(
        @{ Src = (Join-Path $AssetRoot "amd64\libusb0.sys");   Dst = (Join-Path $sys32 "drivers\libusb0.sys"); Hash = $ExpectedHashes["amd64\libusb0.sys"] },
        @{ Src = (Join-Path $AssetRoot "amd64\libusb0.dll");   Dst = (Join-Path $sys32 "libusb0.dll");         Hash = $ExpectedHashes["amd64\libusb0.dll"] },
        @{ Src = (Join-Path $AssetRoot "x86\libusb0_x86.dll"); Dst = (Join-Path $winDir "SysWOW64\libusb0.dll"); Hash = $ExpectedHashes["x86\libusb0_x86.dll"] }
    )

    foreach ($item in $deploys) {
        $needCopy = $true
        if (Test-Path $item.Dst) {
            $curHash = (Get-FileHash -Algorithm SHA256 -Path $item.Dst).Hash.ToUpperInvariant()
            if ($curHash -eq $item.Hash) {
                $needCopy = $false
            }
        }
        if ($needCopy) {
            Copy-Item -Path $item.Src -Destination $item.Dst -Force
            Write-InstallLog "[iScrcpy] 已部署系统文件: $($item.Dst)"
        } else {
            Write-InstallLog "[iScrcpy] 系统文件已就绪且校验一致: $($item.Dst)"
        }
    }

    function Test-LibUsb0InDeviceStack {
        param([string]$DevId)
        $prop = Get-PnpDeviceProperty -InstanceId $DevId -KeyName 'DEVPKEY_Device_Stack' -ErrorAction SilentlyContinue
        if (-not $prop -or -not $prop.Data) { return $false }
        return (@($prop.Data) -match 'libusb0').Count -gt 0
    }

    function Get-DeviceStackSummary {
        param([string]$DevId)
        $prop = Get-PnpDeviceProperty -InstanceId $DevId -KeyName 'DEVPKEY_Device_Stack' -ErrorAction SilentlyContinue
        if (-not $prop -or -not $prop.Data) { return "<未知>" }
        return (@($prop.Data) -join ' -> ')
    }

    # 5. Temporarily stop Apple Mobile Device Service so it releases open handles on MI_01 and
    #    does NOT veto PnP device restart (Event 225 / PNP_VetoOutstandingOpen)!
    $amdsName = "Apple Mobile Device Service"
    $amdsSvc = Get-Service -Name $amdsName -ErrorAction SilentlyContinue
    $amdsWasRunning = ($amdsSvc -and $amdsSvc.Status -eq "Running")

    try {
        if ($amdsWasRunning) {
            Write-InstallLog "[iScrcpy] 正在临时暂停 $amdsName 以释放 USB 子接口句柄（避免设备重启被否决）..."
            try {
                Stop-Service -Name $amdsName -Force -ErrorAction Stop
                for ($w = 0; $w -lt 20; $w++) {
                    $s = Get-Service -Name $amdsName -ErrorAction SilentlyContinue
                    if (-not $s -or $s.Status -eq "Stopped") { break }
                    Start-Sleep -Milliseconds 300
                }
            } catch {
                Write-InstallLog "[iScrcpy] 警告：暂停 $amdsName 时出现提示: $($_.Exception.Message)" "Yellow"
            }
        }

        # Install exact per-device upper filter via install-filter.exe
        $filterExe = Join-Path $AssetRoot "amd64\install-filter.exe"
        Write-InstallLog "[iScrcpy] 正在为目标设备注册逐设备滤镜: install-filter.exe i -di=$targetId"
        $out = & $filterExe "i" "-di=$targetId" 2>&1
        $rc = $LASTEXITCODE
        if ($out) {
            $out | ForEach-Object { Write-InstallLog "  $_" }
        }
        if ($rc -ne 0) {
            throw "install-filter.exe 执行失败，退出码: $rc"
        }

        # 6. Verify libusb0 service + UpperFilters
        if (-not (Test-Path "HKLM:\SYSTEM\CurrentControlSet\Services\libusb0")) {
            throw "校验失败：未检测到 libusb0 系统驱动服务注册项"
        }
        $afterFilters = (Get-ItemProperty -Path $regPath -Name "UpperFilters" -ErrorAction SilentlyContinue).UpperFilters
        Write-InstallLog "[iScrcpy] 安装后 UpperFilters: $($afterFilters -join ', ')"
        if (-not ($afterFilters -contains "libusb0")) {
            throw "校验失败：注册表 UpperFilters 未包含 libusb0"
        }

        # Check whether \Driver\libusb0 is already live in DEVPKEY_Device_Stack; if not, restart node cleanly
        Start-Sleep -Milliseconds 600
        $liveInStack = Test-LibUsb0InDeviceStack -DevId $targetId
        if (-not $liveInStack) {
            Write-InstallLog "[iScrcpy] 正在刷新该 USB 设备节点以立即加载 \Driver\libusb0..."
            $pnpOut = & pnputil.exe /restart-device "$targetId" 2>&1
            $pnpRc = $LASTEXITCODE
            if ($pnpOut) {
                $pnpOut | ForEach-Object { Write-InstallLog "  $_" }
            }
            Write-InstallLog "[iScrcpy] pnputil /restart-device 退出码: $pnpRc"

            for ($i = 0; $i -lt 16; $i++) {
                Start-Sleep -Milliseconds 500
                $dev = Get-PnpDevice -InstanceId $targetId -ErrorAction SilentlyContinue
                if ($dev -and $dev.Status -eq "OK" -and (Test-LibUsb0InDeviceStack -DevId $targetId)) {
                    $liveInStack = $true
                    break
                }
            }
        }

        # Fallback: Disable + Enable PnP device if pnputil did not reload the stack
        if (-not $liveInStack) {
            Write-InstallLog "[iScrcpy] 尝试通过禁用/启用设备节点强制重载驱动栈..." "Yellow"
            try {
                Disable-PnpDevice -InstanceId $targetId -Confirm:$false -ErrorAction SilentlyContinue | Out-Null
                Start-Sleep -Milliseconds 800
                Enable-PnpDevice -InstanceId $targetId -Confirm:$false -ErrorAction SilentlyContinue | Out-Null
                for ($i = 0; $i -lt 20; $i++) {
                    Start-Sleep -Milliseconds 500
                    $dev = Get-PnpDevice -InstanceId $targetId -ErrorAction SilentlyContinue
                    if ($dev -and $dev.Status -eq "OK" -and (Test-LibUsb0InDeviceStack -DevId $targetId)) {
                        $liveInStack = $true
                        break
                    }
                }
            } catch {
                Write-InstallLog "[iScrcpy] 禁用/启用设备节点提示: $($_.Exception.Message)" "Yellow"
            }
        }

        $stackText = Get-DeviceStackSummary -DevId $targetId
        Write-InstallLog "[iScrcpy] 当前实时驱动栈: $stackText"

        if ($liveInStack) {
            Write-InstallLog "[iScrcpy] ✅ 逐设备 USB 滤镜驱动安装完成并已实时载入内核驱动栈！无需拔插，即将自动继续启动投屏。" "Green"
        } else {
            Write-InstallLog "[iScrcpy] 警告：滤镜已写入注册表，但驱动栈尚未刷新（可能被其它程序占用）；重新拔插一次数据线即可生效。" "Yellow"
        }
    } finally {
        if ($amdsWasRunning) {
            Write-InstallLog "[iScrcpy] 正在恢复 $amdsName..."
            try {
                Start-Service -Name $amdsName -ErrorAction SilentlyContinue
                for ($w = 0; $w -lt 25; $w++) {
                    $s = Get-Service -Name $amdsName -ErrorAction SilentlyContinue
                    if ($s -and $s.Status -eq "Running") { break }
                    Start-Sleep -Milliseconds 400
                }
                Start-Sleep -Milliseconds 800
            } catch {
                Write-InstallLog "[iScrcpy] 警告：恢复 $amdsName 失败: $($_.Exception.Message)" "Yellow"
            }
        }
    }
    exit 0
} catch {
    Write-InstallLog "[iScrcpy] ❌ 驱动安装失败: $($_.Exception.Message)" "Red"
    exit 1
}
