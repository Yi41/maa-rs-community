#requires -Version 5.1
<#
.SYNOPSIS
  Starts the maad daemon (in safe read-only default mode) if not already running,
  then locates and launches maa-desktop.exe.
.DESCRIPTION
  Supports both portable-zip layout (sibling maad.exe and maa-desktop.exe in this
  script's directory) and repository layout (target\release\maad.exe and
  apps\desktop\src-tauri\target\release\maa-desktop.exe, falling back to debug).

  Never passes --direct-input, --ai-allow-config-patch, or --allow-ai-consuming.
  Never prints discovery tokens.
.EXAMPLE
  powershell -ExecutionPolicy Bypass -File scripts\windows\start-maa-desktop.ps1
.EXAMPLE
  powershell -ExecutionPolicy Bypass -File scripts\windows\start-maa-desktop.ps1 -Build -NoLaunch
#>
[CmdletBinding()]
param(
    [switch]$Build,
    [string]$Resource = "",
    [string]$Variant = "CN",
    [string]$StateDir = "",
    [switch]$NoLaunch
)

Set-StrictMode -Version Latest
$ErrorActionPreference = "Stop"

# Keep native command output/messages UTF-8 on Windows PowerShell 5.1.
try { [Console]::OutputEncoding = New-Object System.Text.UTF8Encoding($false) } catch {}
$OutputEncoding = New-Object System.Text.UTF8Encoding($false)

$ScriptDir = $PSScriptRoot
$CandidateRepoRoot = Join-Path $ScriptDir "..\.."
$IsRepoLayout = Test-Path -LiteralPath (Join-Path $CandidateRepoRoot "Cargo.toml")
$RepoRoot = if ($IsRepoLayout) { (Resolve-Path -LiteralPath $CandidateRepoRoot).Path } else { $ScriptDir }

$DiscoveryPath = if ($env:MAA_RS_DAEMON) {
    $env:MAA_RS_DAEMON
} else {
    Join-Path $env:LOCALAPPDATA "maa-rs\daemon.json"
}
$RuntimeDir = Split-Path -Parent $DiscoveryPath
if (-not $RuntimeDir) {
    $RuntimeDir = Join-Path $env:LOCALAPPDATA "maa-rs"
}
$LastErrorPath = Join-Path $RuntimeDir "last_error.json"

function Format-ProcessArg {
    param([string]$Value)
    if ($Value -match '[\s"]') {
        return '"' + ($Value -replace '(\\*)"', '$1$1\"' -replace '(\\+)$', '$1$1') + '"'
    }
    return $Value
}

function Get-LiveMaadPidFromDiscovery {
    param([string]$Path)
    if (-not (Test-Path -LiteralPath $Path)) {
        return $null
    }
    try {
        # Never print raw file contents or token field.
        $raw = Get-Content -LiteralPath $Path -Raw -Encoding UTF8
        if ([string]::IsNullOrWhiteSpace($raw)) {
            return $null
        }
        $doc = $raw | ConvertFrom-Json
        if ($null -eq $doc -or $null -eq $doc.PSObject.Properties["pid"]) {
            return $null
        }
        $pidInt = 0
        if (-not [int]::TryParse([string]$doc.pid, [ref]$pidInt) -or $pidInt -le 0) {
            return $null
        }
        $proc = Get-Process -Id $pidInt -ErrorAction SilentlyContinue
        if ($null -ne $proc -and $proc.ProcessName -eq "maad") {
            return $pidInt
        }
    } catch {
        return $null
    }
    return $null
}

function Get-LiveMaadProcesses {
    $procs = Get-Process -Name "maad" -ErrorAction SilentlyContinue
    if ($null -eq $procs) {
        return @()
    }
    return @($procs)
}

function Wait-ForMaadDiscovery {
    param(
        [string]$Path,
        [int]$TimeoutSeconds = 8,
        [System.Diagnostics.Process]$StartedProcess = $null
    )
    $deadline = [DateTime]::UtcNow.AddSeconds($TimeoutSeconds)
    while ([DateTime]::UtcNow -lt $deadline) {
        $livePid = Get-LiveMaadPidFromDiscovery -Path $Path
        if ($null -ne $livePid) {
            return $livePid
        }
        if ($null -ne $StartedProcess) {
            $StartedProcess.Refresh()
            if ($StartedProcess.HasExited) {
                Write-Host "[start-maa-desktop] maad exited early with code $($StartedProcess.ExitCode)."
                return $null
            }
        }
        Start-Sleep -Milliseconds 200
    }
    return (Get-LiveMaadPidFromDiscovery -Path $Path)
}

# 1. Check for an existing live maad daemon.
$livePid = Get-LiveMaadPidFromDiscovery -Path $DiscoveryPath
if ($null -ne $livePid) {
    Write-Host "[start-maa-desktop] Reusing live maad (pid=$livePid, discovery=$DiscoveryPath)."
} else {
    $runningMaad = @(Get-LiveMaadProcesses)
    if ($runningMaad.Count -gt 0) {
        $pidsText = ($runningMaad | ForEach-Object { $_.Id }) -join ", "
        Write-Host "[start-maa-desktop] Detected running maad process (pid=$pidsText); waiting for discovery file..."
        $livePid = Wait-ForMaadDiscovery -Path $DiscoveryPath -TimeoutSeconds 8
        if ($null -ne $livePid) {
            Write-Host "[start-maa-desktop] Reusing live maad (pid=$livePid, discovery=$DiscoveryPath)."
        } else {
            Write-Error "[start-maa-desktop] maad process ($pidsText) is running, but no valid discovery file appeared at $DiscoveryPath within 8s. Check $LastErrorPath."
            exit 1
        }
    } else {
        # 2. Locate (or optionally build) release maad.exe.
        $siblingMaad = Join-Path $ScriptDir "maad.exe"
        $repoReleaseMaad = Join-Path $RepoRoot "target\release\maad.exe"
        $maadExe = $null

        if (Test-Path -LiteralPath $siblingMaad) {
            $maadExe = $siblingMaad
        } elseif ($IsRepoLayout -and (Test-Path -LiteralPath $repoReleaseMaad)) {
            $maadExe = $repoReleaseMaad
        } elseif ($Build -and $IsRepoLayout) {
            Write-Host "[start-maa-desktop] Building release maad and maa CLI..."
            Push-Location -LiteralPath $RepoRoot
            try {
                & cargo build --release --locked -p maa-daemon -p maa-cli
                $buildCode = $LASTEXITCODE
            } finally {
                Pop-Location
            }
            if ($buildCode -ne 0) {
                Write-Error "[start-maa-desktop] cargo build --release --locked -p maa-daemon -p maa-cli failed with exit code $buildCode."
                exit $buildCode
            }
            if (Test-Path -LiteralPath $repoReleaseMaad) {
                $maadExe = $repoReleaseMaad
            }
        }

        if (-not $maadExe) {
            Write-Error "[start-maa-desktop] Could not find maad.exe (checked '$siblingMaad' and '$repoReleaseMaad'). Re-run with -Build or run: cargo build --release --locked -p maa-daemon -p maa-cli"
            exit 1
        }

        # Default read-only safe mode: never pass --direct-input, --ai-allow-config-patch, or --allow-ai-consuming.
        $maadArgs = New-Object System.Collections.Generic.List[string]
        if (-not [string]::IsNullOrWhiteSpace($Resource)) {
            $maadArgs.Add("--resource")
            $maadArgs.Add($Resource)
        } else {
            $defaultResource = Join-Path $RepoRoot "vendor\MaaAssistantArknights\resource"
            if (Test-Path -LiteralPath $defaultResource) {
                $maadArgs.Add("--resource")
                $maadArgs.Add($defaultResource)
            }
        }
        if (-not [string]::IsNullOrWhiteSpace($Variant)) {
            $maadArgs.Add("--variant")
            $maadArgs.Add($Variant)
        }
        if (-not [string]::IsNullOrWhiteSpace($StateDir)) {
            $maadArgs.Add("--state-dir")
            $maadArgs.Add($StateDir)
        }

        Write-Host "[start-maa-desktop] Starting maad in read-only safe mode: $maadExe"
        $startParams = @{
            FilePath         = $maadExe
            WorkingDirectory = if ($IsRepoLayout -and $maadExe -eq $repoReleaseMaad) { $RepoRoot } else { Split-Path -Parent $maadExe }
            WindowStyle      = "Hidden"
            PassThru         = $true
        }
        if ($maadArgs.Count -gt 0) {
            $quoted = @($maadArgs | ForEach-Object { Format-ProcessArg $_ }) -join " "
            $startParams["ArgumentList"] = $quoted
        }

        $maadProc = Start-Process @startParams
        $livePid = Wait-ForMaadDiscovery -Path $DiscoveryPath -TimeoutSeconds 8 -StartedProcess $maadProc
        if ($null -eq $livePid) {
            Write-Error "[start-maa-desktop] Timed out waiting up to 8s for maad discovery file at $DiscoveryPath with a live maad PID. Check $LastErrorPath for startup failure details."
            exit 1
        }
        Write-Host "[start-maa-desktop] maad is online (pid=$livePid, discovery=$DiscoveryPath)."
    }
}

# 3. Locate (or optionally build) maa-desktop.exe.
$siblingDesktop = Join-Path $ScriptDir "maa-desktop.exe"
$repoReleaseDesktop = Join-Path $RepoRoot "apps\desktop\src-tauri\target\release\maa-desktop.exe"
$repoDebugDesktop = Join-Path $RepoRoot "apps\desktop\src-tauri\target\debug\maa-desktop.exe"
$desktopManifest = Join-Path $RepoRoot "apps\desktop\src-tauri\Cargo.toml"
$desktopExe = $null

if (Test-Path -LiteralPath $siblingDesktop) {
    $desktopExe = $siblingDesktop
} elseif ($IsRepoLayout -and (Test-Path -LiteralPath $repoReleaseDesktop)) {
    $desktopExe = $repoReleaseDesktop
} elseif ($Build -and $IsRepoLayout -and (Test-Path -LiteralPath $desktopManifest)) {
    Write-Host "[start-maa-desktop] Building release maa-desktop..."
    Push-Location -LiteralPath $RepoRoot
    try {
        & cargo build --manifest-path "apps\desktop\src-tauri\Cargo.toml" --release --locked
        $desktopBuildCode = $LASTEXITCODE
    } finally {
        Pop-Location
    }
    if ($desktopBuildCode -ne 0) {
        Write-Error "[start-maa-desktop] cargo build --manifest-path apps\desktop\src-tauri\Cargo.toml --release --locked failed with exit code $desktopBuildCode."
        exit $desktopBuildCode
    }
    if (Test-Path -LiteralPath $repoReleaseDesktop) {
        $desktopExe = $repoReleaseDesktop
    }
}

if (-not $desktopExe -and $IsRepoLayout -and (Test-Path -LiteralPath $repoDebugDesktop)) {
    $desktopExe = $repoDebugDesktop
    Write-Warning "[start-maa-desktop] Release maa-desktop.exe not found; falling back to debug build at '$repoDebugDesktop'. Run with -Build or scripts\windows\build-desktop.ps1 -Release for a release binary."
}

if (-not $desktopExe) {
    Write-Error "[start-maa-desktop] Could not find maa-desktop.exe (checked '$siblingDesktop', '$repoReleaseDesktop', '$repoDebugDesktop'). Re-run with -Build or scripts\windows\build-desktop.ps1 -Release."
    exit 1
}

if ($NoLaunch) {
    Write-Host "[start-maa-desktop] -NoLaunch specified; ready to launch: $desktopExe"
    exit 0
}

Write-Host "[start-maa-desktop] Launching desktop console: $desktopExe"
Start-Process -FilePath $desktopExe -WorkingDirectory (Split-Path -Parent $desktopExe) | Out-Null
exit 0
