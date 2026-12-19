param(
    [string]$InstallDir = '',
    [switch]$PurgeData,
    [switch]$Silent
)

$ErrorActionPreference = 'Stop'

if ([string]::IsNullOrWhiteSpace($InstallDir)) {
    $scriptDir = [IO.Path]::GetFullPath($PSScriptRoot)
    if (Test-Path -LiteralPath (Join-Path $scriptDir 'cuttool.exe')) {
        $InstallDir = $scriptDir
    }
    else {
        $InstallDir = 'D:\CutTool'
    }
}

$targetDir = [IO.Path]::GetFullPath($InstallDir)
if ($targetDir.Length -le 3 -or $targetDir.TrimEnd('\').EndsWith(':')) {
    throw "安全校验失败：拒绝卸载磁盘根目录 ($targetDir)。"
}

$llamaDirs = @(
    (Join-Path $targetDir 'data\runtime\llama'),
    (Join-Path $env:LOCALAPPDATA 'CutTool\runtime\llama')
)

# 1. 停止所有正在运行的 CutTool 进程
$processNames = @('CutTool', 'cuttool', 'cuttool-ui', 'cuttool-ai', 'CutTool.Ocr')
foreach ($name in $processNames) {
    $procs = Get-Process -Name $name -ErrorAction SilentlyContinue
    foreach ($proc in $procs) {
        try {
            Stop-Process -Id $proc.Id -Force -ErrorAction SilentlyContinue
            Wait-Process -Id $proc.Id -Timeout 10 -ErrorAction SilentlyContinue
        }
        catch {
            # 忽略已退出的进程
        }
    }
}

$llamaProcs = Get-CimInstance Win32_Process -Filter "Name='llama-server.exe'" -ErrorAction SilentlyContinue
foreach ($lp in $llamaProcs) {
    if ($lp.ExecutablePath) {
        foreach ($dir in $llamaDirs) {
            if ($lp.ExecutablePath.StartsWith($dir, [StringComparison]::OrdinalIgnoreCase)) {
                Stop-Process -Id $lp.ProcessId -Force -ErrorAction SilentlyContinue
                Wait-Process -Id $lp.ProcessId -Timeout 10 -ErrorAction SilentlyContinue
                break
            }
        }
    }
}

Start-Sleep -Milliseconds 250

# 2. 移除开机启动注册表项
$runKey = 'HKCU:\Software\Microsoft\Windows\CurrentVersion\Run'
$runValue = (Get-ItemProperty -LiteralPath $runKey -Name CutTool -ErrorAction SilentlyContinue).CutTool
if ($null -ne $runValue) {
    Remove-ItemProperty -LiteralPath $runKey -Name CutTool -ErrorAction SilentlyContinue
}

# 3. 清理任何残留快捷方式
$shortcuts = @(
    (Join-Path ([Environment]::GetFolderPath('Programs')) 'CutTool.lnk'),
    (Join-Path ([Environment]::GetFolderPath('Desktop')) 'CutTool.lnk')
)
foreach ($lnkPath in $shortcuts) {
    if (Test-Path -LiteralPath $lnkPath) {
        Remove-Item -LiteralPath $lnkPath -Force -ErrorAction SilentlyContinue
    }
}

# 4. 移除 Windows 卸载注册表项
foreach ($key in @(
    'HKCU:\Software\Microsoft\Windows\CurrentVersion\Uninstall\CutTool',
    'HKCU:\Software\Microsoft\Windows\CurrentVersion\Uninstall\CutTool.Native'
)) {
    if (Test-Path -LiteralPath $key) {
        Remove-Item -LiteralPath $key -Recurse -Force -ErrorAction SilentlyContinue
    }
}

# 5. 清理任何旧版 C 盘残留数据目录
foreach ($legacyDir in @(
    (Join-Path $env:LOCALAPPDATA 'Programs\CutTool'),
    (Join-Path $env:APPDATA 'cuttool'),
    (Join-Path $env:LOCALAPPDATA 'CutTool'),
    (Join-Path $env:TEMP 'CutTool')
)) {
    if (Test-Path -LiteralPath $legacyDir) {
        Remove-Item -LiteralPath $legacyDir -Recurse -Force -ErrorAction SilentlyContinue
    }
}

# 6. 删除安装目录（默认保留 data\ 下配置与模型，加 -PurgeData 全部删除）
$scriptDir = [IO.Path]::GetFullPath($PSScriptRoot)
if (Test-Path -LiteralPath $targetDir) {
    if ($PurgeData) {
        if ($scriptDir.StartsWith($targetDir, [StringComparison]::OrdinalIgnoreCase)) {
            $escapedDir = $targetDir.Replace("'", "''")
            $cleanupCmd = "Start-Sleep -Milliseconds 800; if (Test-Path -LiteralPath '$escapedDir') { Remove-Item -LiteralPath '$escapedDir' -Recurse -Force -ErrorAction SilentlyContinue }"
            Start-Process -FilePath 'powershell.exe' -ArgumentList @(
                '-NoProfile', '-NonInteractive', '-WindowStyle', 'Hidden', '-Command', $cleanupCmd
            ) -WindowStyle Hidden
        }
        else {
            Remove-Item -LiteralPath $targetDir -Recurse -Force
        }
    }
    else {
        Get-ChildItem -LiteralPath $targetDir -Force | Where-Object { $_.Name -ne 'data' -and $_.Name -ne 'screenshots' } | ForEach-Object {
            if ($_.FullName -ne (Join-Path $scriptDir 'uninstall.ps1')) {
                Remove-Item -LiteralPath $_.FullName -Recurse -Force -ErrorAction SilentlyContinue
            }
        }
    }
}

if (-not $Silent) {
    $msg = if ($PurgeData) {
        "CutTool 已彻底卸载（含 $targetDir 全部数据与模型）。"
    }
    else {
        "CutTool 程序已移除（配置、模型与截图仍保留在 $targetDir\data，如需全部清除请使用 -PurgeData）。"
    }
    Write-Host "[uninstall] $msg" -ForegroundColor Green
}
