# 构建 Windows 绿色便携版 (.zip) 和 Inno Setup 安装包 (.exe)。
# 用法:
#   pwsh packaging/build_windows.ps1
#   pwsh packaging/build_windows.ps1 -Arch arm64
param(
    [ValidateSet("x64", "arm64")]
    [string]$Arch = "x64",
    [switch]$SkipInstaller
)

$ErrorActionPreference = "Stop"
$RepoRoot = Resolve-Path (Join-Path $PSScriptRoot "..")
Set-Location $RepoRoot

$BinName = "pdf-ofd-pages"
$CargoToml = Get-Content -Raw (Join-Path $RepoRoot "crates/app/Cargo.toml")
if ($CargoToml -notmatch '(?m)^version\s*=\s*"([^"]+)"') {
    throw "无法从 crates/app/Cargo.toml 读取版本号"
}
$Version = $Matches[1]

$RustTarget = switch ($Arch) {
    "x64"   { "x86_64-pc-windows-msvc" }
    "arm64" { "aarch64-pc-windows-msvc" }
}

Write-Host "正在构建 Windows 通用桌面版 ($RustTarget)..."
cargo build --release --locked --target $RustTarget
if ($LASTEXITCODE -ne 0) {
    throw "cargo build 失败 (退出码 $LASTEXITCODE)"
}

$BinaryPath = Join-Path $RepoRoot "target/$RustTarget/release/$BinName.exe"
if (-not (Test-Path $BinaryPath)) {
    throw "未找到编译产物：$BinaryPath"
}

$DistDir = Join-Path $RepoRoot "dist"
New-Item -ItemType Directory -Force -Path $DistDir | Out-Null

# 1. 组装绿色便携版 .zip
$StageRoot = Join-Path ([System.IO.Path]::GetTempPath()) ("$BinName-win-" + [System.Guid]::NewGuid().ToString("N"))
$BundleDir = Join-Path $StageRoot "${BinName}_${Version}_windows_${Arch}"
$LicenseDir = Join-Path $BundleDir "licenses"
New-Item -ItemType Directory -Force -Path $LicenseDir | Out-Null

try {
    Copy-Item $BinaryPath (Join-Path $BundleDir "$BinName.exe")
    Copy-Item "LICENSE" $LicenseDir
    Copy-Item "NOTICE" $LicenseDir
    Copy-Item "licenses/ofdrw-rs-NOTICE" $LicenseDir
    Copy-Item "licenses/LicenseRef-Slint-Royalty-free-2.0.md" $LicenseDir
    Copy-Item "assets/fonts/OFL.txt" (Join-Path $LicenseDir "OFL-fonts.txt")

    $ZipPath = Join-Path $DistDir "${BinName}_${Version}_windows_${Arch}_portable.zip"
    if (Test-Path $ZipPath) {
        Remove-Item -Force $ZipPath
    }
    Compress-Archive -Path $BundleDir -DestinationPath $ZipPath -CompressionLevel Optimal
    Write-Host "已生成便携版：$ZipPath"
} finally {
    if (Test-Path $StageRoot) {
        Remove-Item -Recurse -Force $StageRoot
    }
}

# 2. 若已安装 Inno Setup (iscc)，同步生成标准安装程序 .exe
if (-not $SkipInstaller) {
    $Iscc = Get-Command iscc -ErrorAction SilentlyContinue | Select-Object -ExpandProperty Source -First 1
    if (-not $Iscc) {
        $Candidates = @(
            "${env:ProgramFiles(x86)}\Inno Setup 6\ISCC.exe",
            "${env:ProgramFiles}\Inno Setup 6\ISCC.exe"
        )
        $Iscc = $Candidates | Where-Object { Test-Path $_ } | Select-Object -First 1
    }

    if ($Iscc) {
        $IssFile = Join-Path $PSScriptRoot "windows.iss"
        & $Iscc `
            "/DMyAppVersion=$Version" `
            "/DMyAppArch=$Arch" `
            "/DMyBinaryPath=$BinaryPath" `
            "/DMyOutputDir=$DistDir" `
            $IssFile
        if ($LASTEXITCODE -ne 0) {
            throw "Inno Setup 打包失败 (退出码 $LASTEXITCODE)"
        }
        Write-Host "已生成安装程序：$(Join-Path $DistDir "${BinName}_${Version}_windows_${Arch}_setup.exe")"
    } else {
        Write-Warning "未检测到 Inno Setup (ISCC.exe)，已跳过 .exe 安装程序构建，仅输出便携版 .zip。"
    }
}
