param(
    [switch]$PurgeData,
    [switch]$Silent
)

$ErrorActionPreference = 'Stop'

$programsRoot = [IO.Path]::GetFullPath((Join-Path $env:LOCALAPPDATA 'Programs'))
$installDir = [IO.Path]::GetFullPath((Join-Path $programsRoot 'CutTool'))
if (-not $installDir.StartsWith($programsRoot + [IO.Path]::DirectorySeparatorChar, [StringComparison]::OrdinalIgnoreCase)) {
    throw '安全校验失败：拒绝卸载非 LocalAppData\Programs 下的目录。'
}

$llamaRuntimeDir = [IO.Path]::GetFullPath((Join-Path $env:LOCALAPPDATA 'CutTool\runtime\llama'))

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
    if ($lp.ExecutablePath -and $lp.ExecutablePath.StartsWith($llamaRuntimeDir, [StringComparison]::OrdinalIgnoreCase)) {
        Stop-Process -Id $lp.ProcessId -Force -ErrorAction SilentlyContinue
        Wait-Process -Id $lp.ProcessId -Timeout 10 -ErrorAction SilentlyContinue
    }
}

Start-Sleep -Milliseconds 250

# 2. 移除开机启动注册表项
$runKey = 'HKCU:\Software\Microsoft\Windows\CurrentVersion\Run'
$runValue = (Get-ItemProperty -LiteralPath $runKey -Name CutTool -ErrorAction SilentlyContinue).CutTool
if ($null -ne $runValue) {
    Remove-ItemProperty -LiteralPath $runKey -Name CutTool -ErrorAction SilentlyContinue
}

# 3. 移除开始菜单与桌面快捷方式
$shell = New-Object -ComObject WScript.Shell
$shortcuts = @(
    (Join-Path ([Environment]::GetFolderPath('Programs')) 'CutTool.lnk'),
    (Join-Path ([Environment]::GetFolderPath('Desktop')) 'CutTool.lnk')
)
foreach ($lnkPath in $shortcuts) {
    if (Test-Path -LiteralPath $lnkPath) {
        try {
            $lnk = $shell.CreateShortcut($lnkPath)
            if (-not $lnk.TargetPath -or [IO.Path]::GetFullPath($lnk.TargetPath).StartsWith($installDir, [StringComparison]::OrdinalIgnoreCase)) {
                Remove-Item -LiteralPath $lnkPath -Force -ErrorAction SilentlyContinue
            }
        }
        catch {
            Remove-Item -LiteralPath $lnkPath -Force -ErrorAction SilentlyContinue
        }
    }
}

# 4. 移除 Windows 卸载注册表项（含旧版 CutTool.Native）
foreach ($key in @(
    'HKCU:\Software\Microsoft\Windows\CurrentVersion\Uninstall\CutTool',
    'HKCU:\Software\Microsoft\Windows\CurrentVersion\Uninstall\CutTool.Native'
)) {
    if (Test-Path -LiteralPath $key) {
        Remove-Item -LiteralPath $key -Recurse -Force -ErrorAction SilentlyContinue
    }
}

# 5. 可选：清除用户设置、本地模型、翻译缓存与临时文件
if ($PurgeData) {
    $dataDirs = @(
        (Join-Path $env:APPDATA 'cuttool'),
        (Join-Path $env:LOCALAPPDATA 'CutTool'),
        (Join-Path $env:TEMP 'CutTool')
    )
    foreach ($dir in $dataDirs) {
        if (Test-Path -LiteralPath $dir) {
            Remove-Item -LiteralPath $dir -Recurse -Force -ErrorAction SilentlyContinue
        }
    }
}

# 6. 删除安装目录（若当前脚本位于安装目录内则延迟自删）
$scriptDir = [IO.Path]::GetFullPath($PSScriptRoot)
if (Test-Path -LiteralPath $installDir) {
    if ($scriptDir.StartsWith($installDir, [StringComparison]::OrdinalIgnoreCase)) {
        $escapedDir = $installDir.Replace("'", "''")
        $cleanupCmd = "Start-Sleep -Milliseconds 800; if (Test-Path -LiteralPath '$escapedDir') { Remove-Item -LiteralPath '$escapedDir' -Recurse -Force -ErrorAction SilentlyContinue }"
        Start-Process -FilePath 'powershell.exe' -ArgumentList @(
            '-NoProfile', '-NonInteractive', '-WindowStyle', 'Hidden', '-Command', $cleanupCmd
        ) -WindowStyle Hidden
    }
    else {
        Remove-Item -LiteralPath $installDir -Recurse -Force
    }
}

if (-not $Silent) {
    $msg = if ($PurgeData) {
        'CutTool 已卸载，并已清理用户配置、本地模型与缓存数据。'
    }
    else {
        'CutTool 已卸载（用户配置与本地模型已保留，如需全部清除请使用 -PurgeData）。'
    }
    Write-Host "[uninstall] $msg" -ForegroundColor Green
}
