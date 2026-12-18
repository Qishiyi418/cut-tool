param(
    [switch]$Clean,
    [switch]$SkipBuild
)

$ErrorActionPreference = 'Stop'

$repoRoot = [IO.Path]::GetFullPath((Split-Path -Parent $PSScriptRoot))
$distDir = Join-Path $repoRoot 'dist'
$releaseDir = Join-Path $repoRoot 'target\release'

$cargoBin = Join-Path $env:USERPROFILE '.cargo\bin'
if ((Test-Path -LiteralPath $cargoBin) -and ($env:Path -notlike "*$cargoBin*")) {
    $env:Path = "$cargoBin;$env:Path"
}

if (-not $SkipBuild) {
    $cargoCmd = Get-Command cargo -ErrorAction SilentlyContinue
    if (-not $cargoCmd) {
        throw '未找到 cargo，请先安装 Rust 工具链 (x86_64-pc-windows-msvc)。'
    }

    Push-Location -LiteralPath $repoRoot
    try {
        if ($Clean) {
            Write-Host '[build] 正在清理 Cargo 构建缓存...' -ForegroundColor Cyan
            & cargo clean
            if ($LASTEXITCODE -ne 0) {
                throw "cargo clean 失败，退出码: $LASTEXITCODE"
            }
        }

        Write-Host '[build] 正在构建 CutTool v3.0.0 Release 工作区...' -ForegroundColor Cyan
        & cargo build --release --workspace
        if ($LASTEXITCODE -ne 0) {
            throw "cargo build --release --workspace 失败，退出码: $LASTEXITCODE"
        }
    }
    finally {
        Pop-Location
    }
}

if (Test-Path -LiteralPath $distDir) {
    Remove-Item -LiteralPath $distDir -Recurse -Force
}
New-Item -ItemType Directory -Path $distDir -Force | Out-Null

$requiredBins = @(
    'cuttool.exe',
    'cuttool-ui.exe',
    'cuttool-ai.exe'
)

foreach ($binName in $requiredBins) {
    $src = Join-Path $releaseDir $binName
    if (-not (Test-Path -LiteralPath $src)) {
        throw "缺少 Release 产物: $src"
    }
    Copy-Item -LiteralPath $src -Destination (Join-Path $distDir $binName) -Force
}

# 复制 Release 输出目录中的运行时依赖 DLL（如 ort-sys 复制的 DirectML.dll 等）
if (Test-Path -LiteralPath $releaseDir) {
    $sidecarDlls = Get-ChildItem -LiteralPath $releaseDir -Filter '*.dll' -File -ErrorAction SilentlyContinue
    foreach ($dll in $sidecarDlls) {
        Copy-Item -LiteralPath $dll.FullName -Destination (Join-Path $distDir $dll.Name) -Force
    }
}

# 随分发包附带卸载脚本和许可证
$uninstallScript = Join-Path $PSScriptRoot 'uninstall.ps1'
if (Test-Path -LiteralPath $uninstallScript) {
    Copy-Item -LiteralPath $uninstallScript -Destination (Join-Path $distDir 'uninstall.ps1') -Force
}
$licenseFile = Join-Path $repoRoot 'LICENSE'
if (Test-Path -LiteralPath $licenseFile) {
    Copy-Item -LiteralPath $licenseFile -Destination (Join-Path $distDir 'LICENSE') -Force
}

Write-Host ''
Write-Host "[build] 已打包至: $distDir" -ForegroundColor Green
$stagedFiles = Get-ChildItem -LiteralPath $distDir -File | Sort-Object Name
$summary = foreach ($file in $stagedFiles) {
    [pscustomobject]@{
        File   = $file.Name
        Bytes  = $file.Length
        SizeMB = [math]::Round($file.Length / 1MB, 2)
    }
}
$summary | Format-Table -AutoSize | Out-Host

$totalBytes = ($stagedFiles | Measure-Object -Property Length -Sum).Sum
Write-Host ("总计: {0} 个文件, {1:N0} 字节 ({2:N2} MB)" -f $stagedFiles.Count, $totalBytes, ($totalBytes / 1MB)) -ForegroundColor Cyan
