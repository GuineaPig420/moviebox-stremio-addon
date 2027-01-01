# MovieBox Stremio Addon - Windows Service Installer
# Run this script as Administrator in PowerShell
#
# INSTALL:   .\install-service.ps1
# REMOVE:    .\install-service.ps1 -Remove
#
# Uses Windows Task Scheduler (no extra tools needed).
# The addon starts automatically on login and restarts if it crashes.

param(
    [switch]$Remove
)

$TaskName = "MovieBoxStremioAddon"
$ProjectDir = Split-Path -Parent $MyInvocation.MyCommand.Path

if ($Remove) {
    Unregister-ScheduledTask -TaskName $TaskName -Confirm:$false -ErrorAction SilentlyContinue
    Write-Host "Removed '$TaskName' from Task Scheduler." -ForegroundColor Green
    Write-Host "The addon will no longer start automatically."
    exit 0
}

# Build release binary first
Write-Host "Building release binary..." -ForegroundColor Cyan
Push-Location $ProjectDir
cargo build --release
if ($LASTEXITCODE -ne 0) {
    Write-Host "Build failed!" -ForegroundColor Red
    Pop-Location
    exit 1
}
Pop-Location

$ExePath = Join-Path $ProjectDir "target\release\moviebox-stremio-addon.exe"
if (-not (Test-Path $ExePath)) {
    Write-Host "Binary not found at $ExePath" -ForegroundColor Red
    exit 1
}

# Create a VBS launcher that runs the exe with no visible window
$VbsPath = Join-Path $ProjectDir "start-hidden.vbs"
$VbsContent = @"
Set WshShell = CreateObject("WScript.Shell")
WshShell.Run """$ExePath""", 0, False
"@
Set-Content -Path $VbsPath -Value $VbsContent -Encoding ASCII

# Remove existing task if present
Unregister-ScheduledTask -TaskName $TaskName -Confirm:$false -ErrorAction SilentlyContinue

$Action = New-ScheduledTaskAction -Execute "wscript.exe" -Argument """$VbsPath""" -WorkingDirectory $ProjectDir
$Trigger = New-ScheduledTaskTrigger -AtLogon
$Settings = New-ScheduledTaskSettingsSet -AllowStartIfOnBatteries -DontStopIfGoingOnBatteries -RestartCount 3 -RestartInterval (New-TimeSpan -Minutes 1) -ExecutionTimeLimit (New-TimeSpan -Days 365)
$Principal = New-ScheduledTaskPrincipal -UserId $env:USERNAME -LogonType Interactive -RunLevel Limited

Register-ScheduledTask -TaskName $TaskName -Action $Action -Trigger $Trigger -Settings $Settings -Principal $Principal -Description "MovieBox Stremio Addon - runs hidden on login"

# Start it now
Start-ScheduledTask -TaskName $TaskName

Write-Host ""
Write-Host "Installed! The addon will:" -ForegroundColor Green
Write-Host "  - Start automatically when you log in"
Write-Host "  - Restart up to 3 times if it crashes"
Write-Host "  - Run in the background (no terminal window needed)"
Write-Host ""
Write-Host "To remove:  .\install-service.ps1 -Remove" -ForegroundColor Yellow
Write-Host "To check:   Get-ScheduledTask -TaskName $TaskName" -ForegroundColor Yellow
Write-Host "To stop:    Stop-ScheduledTask -TaskName $TaskName" -ForegroundColor Yellow
