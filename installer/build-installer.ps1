$ErrorActionPreference = "Stop"

$repoRoot = Split-Path -Parent $PSScriptRoot
Push-Location $repoRoot

try {
    Write-Host "Building VoiceFlow (release)..." -ForegroundColor Cyan
    cargo build --release
    if ($LASTEXITCODE -ne 0) {
        throw "cargo build --release failed"
    }

    if (-not (Get-Command wix -ErrorAction SilentlyContinue)) {
        Write-Host ""
        Write-Host "WiX Toolset CLI ('wix') was not found on PATH." -ForegroundColor Yellow
        Write-Host "Install WiX v4/v5 via: dotnet tool install --global wix"
        Write-Host "Then re-run: .\installer\build-installer.ps1"
        exit 1
    }

    $outPath = Join-Path $repoRoot "target\VoiceFlow-0.1.0-x64.msi"
    Write-Host "Building MSI installer -> $outPath" -ForegroundColor Cyan
    wix build (Join-Path $PSScriptRoot "VoiceFlow.wxs") -arch x64 -o $outPath
    if ($LASTEXITCODE -ne 0) {
        throw "wix build failed"
    }

    Write-Host "Installer built successfully: $outPath" -ForegroundColor Green
} finally {
    Pop-Location
}
