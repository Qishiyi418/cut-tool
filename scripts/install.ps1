param(
    [string]$InstallDir = 'D:\CutTool',
    [switch]$NoBuild,
    [switch]$NoLaunch,
    [switch]$CreateStartMenuShortcut,
    [switch]$CreateDesktopShortcut
)

$ErrorActionPreference = 'Stop'

$appVersion = '3.0.0'
$repoRoot = [IO.Path]::GetFullPath((Split-Path -Parent $PSScriptRoot))
$distDir = [IO.Path]::GetFullPath((Join-Path $repoRoot 'dist'))
$targetDir = [IO.Path]::GetFullPath($InstallDir)

if ($targetDir.Length -le 3 -or $targetDir.TrimEnd('\').EndsWith(':')) {
    throw "安全校验失败：拒绝直接安装到磁盘根目录 ($targetDir)。"
}

if (-not $NoBuild) {
    & (Join-Path $PSScriptRoot 'build.ps1') | Out-Host
}

foreach ($required in @('cuttool.exe', 'cuttool-ui.exe', 'cuttool-ai.exe')) {
    $stagedPath = Join-Path $distDir $required
    if (-not (Test-Path -LiteralPath $stagedPath)) {
        throw "未在 dist 目录找到必需文件: $stagedPath（请先运行 scripts\build.ps1）"
    }
}

$dataDir = Join-Path $targetDir 'data'
$settingsPath = Join-Path $dataDir 'settings.json'
$modelsDir = Join-Path $dataDir 'models'
$llamaRuntimeDir = Join-Path $dataDir 'runtime\llama'
$legacyLocalProgramsDir = Join-Path $env:LOCALAPPDATA 'Programs\CutTool'
$legacyLocalDataDir = Join-Path $env:LOCALAPPDATA 'CutTool'
$legacyRoamingDir = Join-Path $env:APPDATA 'cuttool'
$legacyTempDir = Join-Path $env:TEMP 'CutTool'

function Stop-CutToolProcesses {
    param(
        [string[]]$LlamaDirs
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

    $llamaProcs = Get-CimInstance Win32_Process -Filter "Name='llama-server.exe'" -ErrorAction SilentlyContinue
    foreach ($lp in $llamaProcs) {
        if ($lp.ExecutablePath) {
            foreach ($dir in $LlamaDirs) {
                if ($lp.ExecutablePath.StartsWith($dir, [StringComparison]::OrdinalIgnoreCase)) {
                    Stop-Process -Id $lp.ProcessId -Force -ErrorAction SilentlyContinue
                    Wait-Process -Id $lp.ProcessId -Timeout 10 -ErrorAction SilentlyContinue
                    break
                }
            }
        }
    }

    Start-Sleep -Milliseconds 300
}

Write-Host '[install] 正在停止正在运行的 CutTool 进程...' -ForegroundColor Cyan
Stop-CutToolProcesses -LlamaDirs @(
    $llamaRuntimeDir,
    (Join-Path $legacyLocalDataDir 'runtime\llama')
)

New-Item -ItemType Directory -Path $targetDir -Force | Out-Null
New-Item -ItemType Directory -Path $dataDir -Force | Out-Null

# 1. 无损迁移旧 C 盘配置、模型、运行时与缓存到 <InstallDir>\data\
if ((Test-Path -LiteralPath $legacyRoamingDir) -and -not $legacyRoamingDir.Equals($dataDir, [StringComparison]::OrdinalIgnoreCase)) {
    Write-Host "[install] 正在迁移配置 $legacyRoamingDir -> $dataDir ..." -ForegroundColor Cyan
    Get-ChildItem -LiteralPath $legacyRoamingDir -Force -ErrorAction SilentlyContinue | ForEach-Object {
        $dest = Join-Path $dataDir $_.Name
        if (-not (Test-Path -LiteralPath $dest)) {
            Move-Item -LiteralPath $_.FullName -Destination $dest -Force
        }
    }
    Remove-Item -LiteralPath $legacyRoamingDir -Recurse -Force -ErrorAction SilentlyContinue
}

if ((Test-Path -LiteralPath $legacyLocalDataDir) -and -not $legacyLocalDataDir.Equals($dataDir, [StringComparison]::OrdinalIgnoreCase)) {
    Write-Host "[install] 正在迁移模型与缓存 $legacyLocalDataDir -> $dataDir ..." -ForegroundColor Cyan
    foreach ($sub in @('models', 'runtime', 'cache')) {
        $srcSub = Join-Path $legacyLocalDataDir $sub
        $dstSub = Join-Path $dataDir $sub
        if (Test-Path -LiteralPath $srcSub) {
            if (-not (Test-Path -LiteralPath $dstSub)) {
                Move-Item -LiteralPath $srcSub -Destination $dstSub -Force
            }
            else {
                Get-ChildItem -LiteralPath $srcSub -Force | ForEach-Object {
                    $destItem = Join-Path $dstSub $_.Name
                    if (-not (Test-Path -LiteralPath $destItem)) {
                        Move-Item -LiteralPath $_.FullName -Destination $destItem -Force
                    }
                }
            }
        }
    }
    Remove-Item -LiteralPath $legacyLocalDataDir -Recurse -Force -ErrorAction SilentlyContinue
}

# 2. 清理旧 C 盘安装目录与临时目录
foreach ($oldDir in @($legacyLocalProgramsDir, $legacyTempDir)) {
    if ((Test-Path -LiteralPath $oldDir) -and -not ([IO.Path]::GetFullPath($oldDir)).Equals($targetDir, [StringComparison]::OrdinalIgnoreCase)) {
        Write-Host "[install] 正在清理旧 C 盘残留目录: $oldDir" -ForegroundColor DarkGray
        Remove-Item -LiteralPath $oldDir -Recurse -Force -ErrorAction SilentlyContinue
    }
}

# 3. 复制新版二进制与依赖到目标目录（如 D:\CutTool）
Write-Host "[install] 正在部署程序文件到 $targetDir ..." -ForegroundColor Cyan
Copy-Item -Path (Join-Path $distDir '*') -Destination $targetDir -Recurse -Force

$executable = Join-Path $targetDir 'cuttool.exe'

# 4. 默认不在 C 盘创建任何开始菜单或桌面快捷方式，并清理旧的 C 盘快捷方式
$startMenuShortcut = Join-Path ([Environment]::GetFolderPath('Programs')) 'CutTool.lnk'
$desktopShortcut = Join-Path ([Environment]::GetFolderPath('Desktop')) 'CutTool.lnk'
$shell = New-Object -ComObject WScript.Shell

if ($CreateStartMenuShortcut) {
    $smLink = $shell.CreateShortcut($startMenuShortcut)
    $smLink.TargetPath = $executable
    $smLink.WorkingDirectory = $targetDir
    $smLink.IconLocation = "$executable,0"
    $smLink.Description = 'CutTool v3.0 — 极速低内存截图 / OCR / 翻译'
    $smLink.Save()
}
elseif (Test-Path -LiteralPath $startMenuShortcut) {
    Remove-Item -LiteralPath $startMenuShortcut -Force -ErrorAction SilentlyContinue
}

if ($CreateDesktopShortcut) {
    $dtLink = $shell.CreateShortcut($desktopShortcut)
    $dtLink.TargetPath = $executable
    $dtLink.WorkingDirectory = $targetDir
    $dtLink.IconLocation = "$executable,0"
    $dtLink.Description = 'CutTool v3.0 — 极速低内存截图 / OCR / 翻译'
    $dtLink.Save()
}
elseif (Test-Path -LiteralPath $desktopShortcut) {
    Remove-Item -LiteralPath $desktopShortcut -Force -ErrorAction SilentlyContinue
}

# 5. 更新开机自启注册表路径（如果此前已开启自启）
$runKey = 'HKCU:\Software\Microsoft\Windows\CurrentVersion\Run'
$existingRun = (Get-ItemProperty -LiteralPath $runKey -Name CutTool -ErrorAction SilentlyContinue).CutTool
if ($null -ne $existingRun) {
    Set-ItemProperty -LiteralPath $runKey -Name CutTool -Value "`"$executable`"" -Force
}

# 6. 更新卸载注册表项（不写任何 C 盘文件）
Remove-Item -LiteralPath 'HKCU:\Software\Microsoft\Windows\CurrentVersion\Uninstall\CutTool.Native' -Recurse -Force -ErrorAction SilentlyContinue
$uninstallKey = 'HKCU:\Software\Microsoft\Windows\CurrentVersion\Uninstall\CutTool'
New-Item -Path $uninstallKey -Force | Out-Null
$uninstallScript = Join-Path $targetDir 'uninstall.ps1'
$uninstallCmd = "powershell.exe -NoProfile -ExecutionPolicy Bypass -File `"$uninstallScript`" -InstallDir `"$targetDir`""

New-ItemProperty -Path $uninstallKey -Name DisplayName -Value "CutTool $appVersion" -PropertyType String -Force | Out-Null
New-ItemProperty -Path $uninstallKey -Name DisplayVersion -Value $appVersion -PropertyType String -Force | Out-Null
New-ItemProperty -Path $uninstallKey -Name Publisher -Value 'CutTool' -PropertyType String -Force | Out-Null
New-ItemProperty -Path $uninstallKey -Name InstallLocation -Value $targetDir -PropertyType String -Force | Out-Null
New-ItemProperty -Path $uninstallKey -Name DisplayIcon -Value "$executable,0" -PropertyType String -Force | Out-Null
New-ItemProperty -Path $uninstallKey -Name UninstallString -Value $uninstallCmd -PropertyType String -Force | Out-Null
New-ItemProperty -Path $uninstallKey -Name QuietUninstallString -Value "$uninstallCmd -Silent" -PropertyType String -Force | Out-Null
New-ItemProperty -Path $uninstallKey -Name NoModify -Value 1 -PropertyType DWord -Force | Out-Null
New-ItemProperty -Path $uninstallKey -Name NoRepair -Value 1 -PropertyType DWord -Force | Out-Null
$estimatedKB = [int][math]::Ceiling(((Get-ChildItem -LiteralPath $targetDir -File -Recurse -ErrorAction SilentlyContinue | Measure-Object -Property Length -Sum).Sum) / 1KB)
New-ItemProperty -Path $uninstallKey -Name EstimatedSize -Value $estimatedKB -PropertyType DWord -Force | Out-Null

$launched = $false
if (-not $NoLaunch) {
    Write-Host "[install] 正在通过 Explorer 启动 $executable ..." -ForegroundColor Green
    Start-Process -FilePath 'explorer.exe' -ArgumentList "`"$executable`""
    $launched = $true
}

[pscustomobject]@{
    InstalledVersion   = $appVersion
    InstallDir         = $targetDir
    DataDir            = $dataDir
    Executable         = $executable
    SettingsPresent    = Test-Path -LiteralPath $settingsPath
    ModelsPresent      = Test-Path -LiteralPath $modelsDir
    StartMenuShortcut  = Test-Path -LiteralPath $startMenuShortcut
    DesktopShortcut    = Test-Path -LiteralPath $desktopShortcut
    Launched           = $launched
}
