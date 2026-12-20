param(
    [switch]$Build
)

$ErrorActionPreference = "Stop"

$repoRoot = Split-Path -Parent $PSScriptRoot
$releaseExe = Join-Path $repoRoot "target\release\querydeck-gpui.exe"

if ($Build -or -not (Test-Path $releaseExe)) {
    Write-Host "Building QueryDeck (release)..." -ForegroundColor Cyan
    Push-Location $repoRoot
    try {
        cargo build --release -p querydeck-gpui
        if ($LASTEXITCODE -ne 0) {
            throw "cargo build failed with exit code $LASTEXITCODE"
        }
    } finally {
        Pop-Location
    }
}

$installDir = Join-Path $env:LOCALAPPDATA "Programs\QueryDeck"
$installedExe = Join-Path $installDir "QueryDeck.exe"

New-Item -ItemType Directory -Force -Path $installDir | Out-Null

# Ensure QueryDeck is not currently running from the install directory
$running = Get-Process -Name "QueryDeck" -ErrorAction SilentlyContinue | Where-Object {
    $_.Path -eq $installedExe
}
if ($running) {
    Write-Host "Stopping running QueryDeck instance..." -ForegroundColor Yellow
    $running | Stop-Process -Force
    Start-Sleep -Milliseconds 300
}

Copy-Item -Path $releaseExe -Destination $installedExe -Force

# Create Start Menu shortcut
$startMenuPrograms = Join-Path $env:APPDATA "Microsoft\Windows\Start Menu\Programs"
$shortcutPath = Join-Path $startMenuPrograms "QueryDeck.lnk"

$wsh = New-Object -ComObject WScript.Shell
$shortcut = $wsh.CreateShortcut($shortcutPath)
$shortcut.TargetPath = $installedExe
$shortcut.WorkingDirectory = $installDir
$shortcut.IconLocation = "$installedExe,0"
$shortcut.Description = "QueryDeck — Native SQL Desktop Client"
$shortcut.Save()

# Register App Paths so Win+R -> QueryDeck works too
$appPathsKey = "HKCU:\Software\Microsoft\Windows\CurrentVersion\App Paths\QueryDeck.exe"
New-Item -Path $appPathsKey -Force | Out-Null
Set-ItemProperty -Path $appPathsKey -Name "(Default)" -Value $installedExe
Set-ItemProperty -Path $appPathsKey -Name "Path" -Value $installDir

Write-Host ""
Write-Host "QueryDeck installed successfully!" -ForegroundColor Green
Write-Host "  Executable : $installedExe"
Write-Host "  Start Menu : $shortcutPath"
