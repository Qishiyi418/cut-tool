param(
    [switch]$NoBuild,
    [switch]$NoLaunch,
    [switch]$CreateDesktopShortcut
)

$ErrorActionPreference = 'Stop'

$appVersion = '3.0.0'
$repoRoot = [IO.Path]::GetFullPath((Split-Path -Parent $PSScriptRoot))
$distDir = [IO.Path]::GetFullPath((Join-Path $repoRoot 'dist'))

if (-not $NoBuild) {
    & (Join-Path $PSScriptRoot 'build.ps1') | Out-Host
}

foreach ($required in @('cuttool.exe', 'cuttool-ui.exe', 'cuttool-ai.exe')) {
    $stagedPath = Join-Path $distDir $required
    if (-not (Test-Path -LiteralPath $stagedPath)) {
        throw "未在 dist 目录找到必需文件: $stagedPath（请先运行 scripts\build.ps1）"
    }
}

$programsRoot = [IO.Path]::GetFullPath((Join-Path $env:LOCALAPPDATA 'Programs'))
$targetDir = [IO.Path]::GetFullPath((Join-Path $programsRoot 'CutTool'))
if (-not $targetDir.StartsWith($programsRoot + [IO.Path]::DirectorySeparatorChar, [StringComparison]::OrdinalIgnoreCase)) {
    throw '安全校验失败：目标安装目录不在当前用户的 LocalAppData\Programs 下。'
}

$settingsPath = Join-Path $env:APPDATA 'cuttool\settings.json'
$modelsDir = Join-Path $env:LOCALAPPDATA 'CutTool\models'
$llamaRuntimeDir = [IO.Path]::GetFullPath((Join-Path $env:LOCALAPPDATA 'CutTool\runtime\llama'))

$settingsBackup = Join-Path $env:TEMP ('cuttool-v3-install-settings-' + [guid]::NewGuid().ToString('N') + '.json')
if (Test-Path -LiteralPath $settingsPath) {
    Copy-Item -LiteralPath $settingsPath -Destination $settingsBackup -Force
}

function Stop-CutToolProcesses {
    param(
        [string]$LlamaDir
    )

    $processNames = @('CutTool', 'cuttool', 'cuttool-ui', 'cuttool-ai', 'CutTool.Ocr')
    foreach ($name in $processNames) {
        $procs = Get-Process -Name $name -ErrorAction SilentlyContinue
        foreach ($proc in $procs) {
            try {
                Stop-Process -Id $proc.Id -Force -ErrorAction SilentlyContinue
                Wait-Process -Id $proc.Id -Timeout 10 -ErrorAction SilentlyContinue
            }
            catch {
                # 进程可能已在等待期间退出
            }
        }
    }

    # 仅停止由 CutTool 托管的本地 llama-server 进程
    $llamaProcs = Get-CimInstance Win32_Process -Filter "Name='llama-server.exe'" -ErrorAction SilentlyContinue
    foreach ($lp in $llamaProcs) {
        if ($lp.ExecutablePath -and $lp.ExecutablePath.StartsWith($LlamaDir, [StringComparison]::OrdinalIgnoreCase)) {
            Stop-Process -Id $lp.ProcessId -Force -ErrorAction SilentlyContinue
            Wait-Process -Id $lp.ProcessId -Timeout 10 -ErrorAction SilentlyContinue
        }
    }

    Start-Sleep -Milliseconds 250
}

Write-Host '[install] 正在停止正在运行的 CutTool 进程...' -ForegroundColor Cyan
Stop-CutToolProcesses -LlamaDir $llamaRuntimeDir

if (Test-Path -LiteralPath $targetDir) {
    $resolvedTarget = [IO.Path]::GetFullPath((Resolve-Path -LiteralPath $targetDir).Path)
    if (-not $resolvedTarget.Equals($targetDir, [StringComparison]::OrdinalIgnoreCase)) {
        throw '安全校验失败：现有安装路径指向预期目录之外。'
    }

    # 清理旧版 v2.0.5 遗留目录与可执行文件（不影响 %APPDATA%\cuttool 和 %LOCALAPPDATA%\CutTool\models）
    foreach ($legacyRel in @('tools', 'licenses', 'CutTool.exe')) {
        $legacyPath = Join-Path $targetDir $legacyRel
        if (Test-Path -LiteralPath $legacyPath) {
            Remove-Item -LiteralPath $legacyPath -Recurse -Force -ErrorAction SilentlyContinue
        }
    }
}
else {
    New-Item -ItemType Directory -Path $targetDir -Force | Out-Null
}

Write-Host "[install] 正在复制程序文件到 $targetDir ..." -ForegroundColor Cyan
Copy-Item -Path (Join-Path $distDir '*') -Destination $targetDir -Recurse -Force

# 确保用户配置文件完整保留（首次启动 v3 时自动迁移 v2 配置并生成 settings.v2.bak.json）
if ((Test-Path -LiteralPath $settingsBackup) -and -not (Test-Path -LiteralPath $settingsPath)) {
    New-Item -ItemType Directory -Path (Split-Path -Parent $settingsPath) -Force | Out-Null
    Copy-Item -LiteralPath $settingsBackup -Destination $settingsPath -Force
}
Remove-Item -LiteralPath $settingsBackup -Force -ErrorAction SilentlyContinue

$executable = Join-Path $targetDir 'cuttool.exe'
$shell = New-Object -ComObject WScript.Shell

# 创建/更新开始菜单快捷方式
$startMenuDir = [Environment]::GetFolderPath('Programs')
$startMenuShortcut = Join-Path $startMenuDir 'CutTool.lnk'
$smLink = $shell.CreateShortcut($startMenuShortcut)
$smLink.TargetPath = $executable
$smLink.WorkingDirectory = $targetDir
$smLink.IconLocation = "$executable,0"
$smLink.Description = 'CutTool v3.0 — 极速低内存截图 / OCR / 翻译'
$smLink.Save()

# 若桌面已有指向安装目录的旧版快捷方式，或用户显式指定，则同步更新桌面快捷方式
$desktopShortcut = Join-Path ([Environment]::GetFolderPath('Desktop')) 'CutTool.lnk'
$updateDesktop = $CreateDesktopShortcut.IsPresent
if (-not $updateDesktop -and (Test-Path -LiteralPath $desktopShortcut)) {
    try {
        $existingLink = $shell.CreateShortcut($desktopShortcut)
        if ($existingLink.TargetPath -and [IO.Path]::GetFullPath($existingLink.TargetPath).StartsWith($targetDir, [StringComparison]::OrdinalIgnoreCase)) {
            $updateDesktop = $true
        }
    }
    catch {
        $updateDesktop = $false
    }
}
if ($updateDesktop) {
    $dtLink = $shell.CreateShortcut($desktopShortcut)
    $dtLink.TargetPath = $executable
    $dtLink.WorkingDirectory = $targetDir
    $dtLink.IconLocation = "$executable,0"
    $dtLink.Description = 'CutTool v3.0 — 极速低内存截图 / OCR / 翻译'
    $dtLink.Save()
}

# 更新 Windows“已安装的应用”卸载注册表项，并移除旧版 CutTool.Native 重复项
Remove-Item -LiteralPath 'HKCU:\Software\Microsoft\Windows\CurrentVersion\Uninstall\CutTool.Native' -Recurse -Force -ErrorAction SilentlyContinue

$uninstallKey = 'HKCU:\Software\Microsoft\Windows\CurrentVersion\Uninstall\CutTool'
New-Item -Path $uninstallKey -Force | Out-Null
$uninstallScript = Join-Path $targetDir 'uninstall.ps1'
$uninstallCmd = "powershell.exe -NoProfile -ExecutionPolicy Bypass -File `"$uninstallScript`""

New-ItemProperty -Path $uninstallKey -Name DisplayName -Value "CutTool $appVersion" -PropertyType String -Force | Out-Null
New-ItemProperty -Path $uninstallKey -Name DisplayVersion -Value $appVersion -PropertyType String -Force | Out-Null
New-ItemProperty -Path $uninstallKey -Name Publisher -Value 'CutTool' -PropertyType String -Force | Out-Null
New-ItemProperty -Path $uninstallKey -Name InstallLocation -Value $targetDir -PropertyType String -Force | Out-Null
New-ItemProperty -Path $uninstallKey -Name DisplayIcon -Value "$executable,0" -PropertyType String -Force | Out-Null
New-ItemProperty -Path $uninstallKey -Name UninstallString -Value $uninstallCmd -PropertyType String -Force | Out-Null
New-ItemProperty -Path $uninstallKey -Name QuietUninstallString -Value "$uninstallCmd -Silent" -PropertyType String -Force | Out-Null
New-ItemProperty -Path $uninstallKey -Name NoModify -Value 1 -PropertyType DWord -Force | Out-Null
New-ItemProperty -Path $uninstallKey -Name NoRepair -Value 1 -PropertyType DWord -Force | Out-Null
$estimatedKB = [int][math]::Ceiling(((Get-ChildItem -LiteralPath $targetDir -File -Recurse | Measure-Object -Property Length -Sum).Sum) / 1KB)
New-ItemProperty -Path $uninstallKey -Name EstimatedSize -Value $estimatedKB -PropertyType DWord -Force | Out-Null

$launched = $false
if (-not $NoLaunch) {
    Write-Host "[install] 正在启动 $executable ..." -ForegroundColor Green
    Start-Process -FilePath $executable -WorkingDirectory $targetDir
    $launched = $true
}

[pscustomobject]@{
    InstalledVersion  = $appVersion
    InstallDir        = $targetDir
    Executable        = $executable
    StartMenuShortcut = $startMenuShortcut
    SettingsPreserved = Test-Path -LiteralPath $settingsPath
    ModelsPreserved   = Test-Path -LiteralPath $modelsDir
    Launched          = $launched
}
