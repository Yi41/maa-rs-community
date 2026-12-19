#requires -Version 5.1
<#
.SYNOPSIS
  Starts the maad daemon in the foreground for the GUI verification session (Win11).
.DESCRIPTION
  Uses the default discovery file (%LOCALAPPDATA%\maa-rs\daemon.json) unless MAA_RS_DAEMON is
  already set in the environment. Keep this window open; stop the daemon from another terminal
  with:  target\debug\maa.exe rpc daemon.shutdown
.EXAMPLE
  powershell -ExecutionPolicy Bypass -File scripts\windows\run-daemon.ps1
#>
[CmdletBinding()]
param(
    [string]$Resource = "",
    [string]$Variant = "CN"
)
$Root = (Resolve-Path (Join-Path $PSScriptRoot "..\..")).Path
Set-Location $Root
# Keep native command output/messages UTF-8 on Windows PowerShell 5.1.
try { [Console]::OutputEncoding = New-Object System.Text.UTF8Encoding($false) } catch {}
$OutputEncoding = New-Object System.Text.UTF8Encoding($false)
if (-not $Resource) { $Resource = Join-Path $Root "vendor\MaaAssistantArknights\resource" }
$Maad = Join-Path $Root "target\debug\maad.exe"
if (-not (Test-Path $Maad)) { Write-Error "missing $Maad - run: cargo build -p maa-daemon"; exit 1 }
Write-Host "Starting maad (variant=$Variant, resource=$Resource)"
Write-Host "Discovery file: $(if ($env:MAA_RS_DAEMON) { $env:MAA_RS_DAEMON } else { Join-Path $env:LOCALAPPDATA 'maa-rs\daemon.json' })"
& $Maad --resource $Resource --variant $Variant
exit $LASTEXITCODE