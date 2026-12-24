# OpenCut Windows 打包脚本（在 Windows 10 / 11 x64 上用 PowerShell 运行）
# 需要：
# - Rust（MSVC 工具链）、Node.js 22.18+；
# - PATH 里有完整版 ffmpeg（只用来生成测试素材，如 `winget install Gyan.FFmpeg`）；
# - Docker：编译随应用打包的 ffmpeg / whisper-cli。apps/desktop/src-tauri/binaries 里已有这三个 .exe 时不需要
$ErrorActionPreference = "Stop"
Set-Location (Join-Path $PSScriptRoot "..")

function Run([string]$exe, [string[]]$arguments) {
    & $exe @arguments
    if ($LASTEXITCODE -ne 0) { throw "[release-windows] 失败：$exe $($arguments -join ' ')" }
}

$bin = "apps/desktop/src-tauri/binaries"
$triple = "x86_64-pc-windows-msvc"
$tools = "ffmpeg", "ffprobe", "whisper-cli"
if ($tools | Where-Object { -not (Test-Path "$bin/$_-$triple.exe") }) {
    Write-Host "[release-windows] 1/4 编译 ffmpeg 与 whisper-cli"
    Run docker @("run", "--rm", "-v", "${PWD}:/src", "-w", "/src", "debian:trixie-slim", "bash", "scripts/build-tools-windows.sh")
}

Write-Host "[release-windows] 2/4 前后端校验"
if (-not (Test-Path node_modules)) { Run npm @("ci") }
Run npm @("test")
Run npm @("run", "typecheck")
# 桌面壳没有测试；它的测试程序缺少系统控件清单，在 Windows 上启动不了
Run cargo @("test", "--locked", "--workspace", "--exclude", "opencut-desktop")

Write-Host "[release-windows] 3/4 打包"
Run npx @("--workspace", "@opencut/desktop", "tauri", "build", "--config", (Resolve-Path "apps/desktop/src-tauri/tauri.release-windows.conf.json").Path)

Write-Host "[release-windows] 4/4 检查安装包"
$setup = Get-ChildItem target/release/bundle/nsis/*-setup.exe | Sort-Object LastWriteTime | Select-Object -Last 1
$dir = Join-Path ([IO.Path]::GetTempPath()) "opencut-install-check"
Start-Process $setup.FullName -ArgumentList "/S", "/D=$dir" -Wait
foreach ($f in "opencut-desktop.exe", "ffmpeg.exe", "ffprobe.exe", "whisper-cli.exe", "licenses/README.txt") {
    if (-not (Test-Path "$dir/$f")) { throw "[release-windows] 安装后缺少 $f" }
}
Run "$dir/ffmpeg.exe" @("-v", "error", "-version")
# 服务器版 Windows 可能没有媒体组件，只提示不算失败
& "$dir/ffmpeg.exe" -v error -f lavfi -i "testsrc2=s=1280x720:r=30:d=1" -pix_fmt yuv420p -c:v h264_mf -hw_encoding 0 -b:v 4M -f null -
if ($LASTEXITCODE -ne 0) { Write-Warning "本机没有系统自带的 H.264 编码组件，未能验证编码" }
$global:LASTEXITCODE = 0
Start-Process "$dir/uninstall.exe" -ArgumentList "/S" -Wait
Write-Host "[release-windows] 完成：$($setup.FullName)（$([math]::Round($setup.Length / 1MB)) MB）"
