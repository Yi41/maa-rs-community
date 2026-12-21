#requires -Version 5.1
<#
.SYNOPSIS
  Preflight guard for the ort-sys v2.0.0-rc.15 DirectML.dll Windows build issue.

.DESCRIPTION
  ort-sys `build/dynamic_link.rs` (L34-59) copies the cached DirectML.dll into
  `target\<profile>\DirectML.dll` and `target\<profile>\examples\DirectML.dll`.
  On Windows this can fail in two ways:
    - error 32 (file in use) when `fs::copy` overwrites a locked target;
    - error 5 (access denied) when a previously created symlink is removed with
      `fs::remove_file(&out_path).unwrap()` (e.g. after enabling Developer Mode).

  The stable workaround (verified on Win11, M1-A3) is to keep *real file copies* of
  DirectML.dll at target root/examples/deps paths. When a real file already exists, ort-sys sees
  `!out_path.exists()` as false and neither deletes nor copies anything.

  This helper:
    1. removes each path if it is a reparse point / symlink;
    2. copies a real DirectML.dll from another target path, ORT_DIRECTML_SOURCE, or
       the ort.pyke.io cache (%LOCALAPPDATA%\ort.pyke.io\dfbin\...) to all target paths;
    3. leaves existing real files untouched and never deletes any other target file.

  Dot-source this file and call `Invoke-OrtDirectmlGuard -Root <repo>` before cargo
  build/clippy/test steps. If no source DLL is available yet, it logs a warning and
  returns without failing (first build will populate the cache; if it then hits
  error 5/32, enable Developer Mode or run with CARGO_BUILD_JOBS=1).
#>

function Invoke-OrtDirectmlGuard {
    [CmdletBinding()]
    param(
        [Parameter(Mandatory = $true)][string]$Root,
        [string]$TargetProfile = "debug",
        [string]$LogPath = ""
    )

    function Guard-Log([string]$level, [string]$msg) {
        $line = "[{0}] ort-directml-guard {1}: {2}" -f (Get-Date -Format "HH:mm:ss"), $level, $msg
        Write-Host $line
        if ($LogPath) { Add-Content -Path $LogPath -Value $line -Encoding UTF8 }
    }

    $targetDir = Join-Path $Root ("target\" + $TargetProfile)
    $examplesDir = Join-Path $targetDir "examples"
    $depsDir = Join-Path $targetDir "deps"
    $paths = @((Join-Path $targetDir "DirectML.dll"), (Join-Path $examplesDir "DirectML.dll"), (Join-Path $depsDir "DirectML.dll"))

    $realSources = New-Object System.Collections.Generic.List[string]
    $needsCopy = New-Object System.Collections.Generic.List[string]
    $removedLinks = 0

    foreach ($p in $paths) {
        $item = Get-Item -LiteralPath $p -Force -ErrorAction SilentlyContinue
        if ($null -ne $item) {
            $attrs = [System.IO.File]::GetAttributes($p)
            $isLink = (($attrs -band [System.IO.FileAttributes]::ReparsePoint) -ne 0)
            if ($isLink) {
                try {
                    Remove-Item -LiteralPath $p -Force -ErrorAction Stop
                    $removedLinks++
                    Guard-Log "INFO" "removed DirectML symlink/reparse point: $p"
                } catch {
                    # Fall back to .NET delete (removes the link itself, not the target).
                    [System.IO.File]::Delete($p)
                    $removedLinks++
                    Guard-Log "INFO" "removed DirectML reparse point via .NET: $p ($($_.Exception.Message))"
                }
            } elseif ($item.Length -gt 0) {
                $realSources.Add($p)
            }
        }
    }

    foreach ($p in $paths) {
        $item = Get-Item -LiteralPath $p -Force -ErrorAction SilentlyContinue
        if ($null -eq $item) {
            $needsCopy.Add($p)
        } elseif ((($item.Attributes -band [System.IO.FileAttributes]::ReparsePoint) -ne 0)) {
            $needsCopy.Add($p)
        } elseif ($item.Length -le 0) {
            $needsCopy.Add($p)
        }
    }

    if ($needsCopy.Count -eq 0) {
        $size = 0
        $first = Get-Item -LiteralPath $paths[0] -Force -ErrorAction SilentlyContinue
        if ($first) { $size = $first.Length }
        Guard-Log "OK" ("real DirectML.dll copies already present at target\{0}\ and examples\ ({1} bytes); no action" -f $TargetProfile, $size)
        return [pscustomobject]@{ Status = "ok"; Source = $paths[0]; Copied = 0; RemovedLinks = $removedLinks }
    }

    $source = ""
    if ($env:ORT_DIRECTML_SOURCE -and (Test-Path -LiteralPath $env:ORT_DIRECTML_SOURCE -PathType Leaf)) {
        $source = $env:ORT_DIRECTML_SOURCE
    }
    if (-not $source) {
        foreach ($s in $realSources) {
            if ($s) { $source = $s; break }
        }
    }
    if (-not $source) {
        $localAppData = $env:LOCALAPPDATA
        if (-not $localAppData) { $localAppData = [Environment]::GetFolderPath("LocalApplicationData") }
        $cacheRoot = Join-Path $localAppData "ort.pyke.io\dfbin"
        if (Test-Path -LiteralPath $cacheRoot) {
            $cached = Get-ChildItem -LiteralPath $cacheRoot -Recurse -Filter "DirectML.dll" -ErrorAction SilentlyContinue |
                Where-Object { -not $_.PSIsContainer -and $_.Length -gt 0 } |
                Sort-Object Length -Descending |
                Select-Object -First 1
            if ($null -ne $cached) { $source = $cached.FullName }
        }
    }
    if (-not $source) {
        $buildDir = Join-Path $targetDir "build\ort-sys"
        if (Test-Path -LiteralPath $buildDir) {
            $built = Get-ChildItem -LiteralPath $buildDir -Recurse -Filter "DirectML.dll" -ErrorAction SilentlyContinue |
                Where-Object { -not $_.PSIsContainer -and $_.Length -gt 0 } |
                Sort-Object Length -Descending |
                Select-Object -First 1
            if ($null -ne $built) { $source = $built.FullName }
        }
    }

    if (-not $source) {
        Guard-Log "WARN" ("no real DirectML.dll source found yet; leaving target\{0}\ untouched. If ort-sys hits error 32/5, enable Windows Developer Mode or set CARGO_BUILD_JOBS=1, then rerun." -f $TargetProfile)
        return [pscustomobject]@{ Status = "no_source"; Source = ""; Copied = 0; RemovedLinks = $removedLinks }
    }

    $copied = 0
    foreach ($p in $needsCopy) {
        $dir = Split-Path -Parent $p
        if (-not (Test-Path -LiteralPath $dir)) {
            New-Item -ItemType Directory -Force -Path $dir | Out-Null
        }
        # Never copy a path onto itself.
        if ([System.String]::Equals([System.IO.Path]::GetFullPath($source), [System.IO.Path]::GetFullPath($p), [System.StringComparison]::OrdinalIgnoreCase)) {
            continue
        }
        [System.IO.File]::Copy($source, $p, $true)
        $copied++
        Guard-Log "INFO" ("copied real DirectML.dll ({0} bytes) -> {1}" -f (Get-Item -LiteralPath $p).Length, $p)
    }
    Guard-Log "OK" ("prepared real DirectML.dll copies from {0} (copied={1}, removed_links={2})" -f $source, $copied, $removedLinks)
    return [pscustomobject]@{ Status = "copied"; Source = $source; Copied = $copied; RemovedLinks = $removedLinks }
}
