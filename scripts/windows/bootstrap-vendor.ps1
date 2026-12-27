#requires -Version 5.1
<#
.SYNOPSIS
  Fetches the pinned upstream snapshots into maa-rs\vendor (gitignored) on Windows.
.DESCRIPTION
  - Supports both repository layout (scripts\windows\bootstrap-vendor.ps1 -> fetches into
    repo root vendor\) and portable-zip layout (sibling to maad.exe -> fetches into
    script directory vendor\, skipping MaaTestSet by default unless -IncludeTestSet is passed).
  - Clones with `-c core.autocrlf=false -c core.eol=lf` and sets the same options in each
    vendor repository BEFORE any checkout, so line-ending sensitive files (notably
    resource\PaddleOCR\rec\keys.txt) are materialized with LF on Windows.
  - After checkout, verifies keys.txt SHA-256 against resource.lock. If an existing vendor
    checkout was created earlier with CRLF (Git for Windows default autocrlf=true), the file is
    normalized to LF in place and re-verified.
  - Native git stderr is tolerated under Windows PowerShell 5.1 (temporary
    $ErrorActionPreference = 'Continue'; exit codes are the source of truth).
.EXAMPLE
  powershell -ExecutionPolicy Bypass -File scripts\windows\bootstrap-vendor.ps1
.EXAMPLE
  powershell -ExecutionPolicy Bypass -File bootstrap-vendor.ps1 -ResourceOnly
.EXAMPLE
  powershell -ExecutionPolicy Bypass -File bootstrap-vendor.ps1 -IncludeTestSet
#>
[CmdletBinding()]
param(
    [switch]$ResourceOnly,
    [switch]$IncludeTestSet
)
$ErrorActionPreference = "Stop"
if ($ResourceOnly -and $IncludeTestSet) {
    throw "Cannot specify both -ResourceOnly and -IncludeTestSet."
}
$CandidateRepoRoot = Join-Path $PSScriptRoot "..\.."
$IsRepoLayout = Test-Path -LiteralPath (Join-Path $CandidateRepoRoot "Cargo.toml")
$Root = if ($IsRepoLayout) { (Resolve-Path -LiteralPath $CandidateRepoRoot).Path } else { $PSScriptRoot }
$FetchTestSet = if ($ResourceOnly) { $false } elseif ($IncludeTestSet) { $true } else { $IsRepoLayout }
Set-Location $Root
# Keep native command output/messages UTF-8 on Windows PowerShell 5.1.
try { [Console]::OutputEncoding = New-Object System.Text.UTF8Encoding($false) } catch {}
$OutputEncoding = New-Object System.Text.UTF8Encoding($false)

$ExpectedKeysSha256 = "b5f2bfe2bdd9448429e3e82b51c789775d9b42f2403d082b00662eb77e401c5d"  # resource.lock [ocr].rec_keys_sha256

function Invoke-Git([string[]]$gitArgs) {
    $prev = $ErrorActionPreference
    $ErrorActionPreference = "Continue"
    try {
        $raw = & git @gitArgs 2>&1
        $code = $LASTEXITCODE
    } finally {
        $ErrorActionPreference = $prev
    }
    foreach ($item in @($raw)) { Write-Host "  git> $item" }
    if ($code -ne 0) { throw "git $($gitArgs -join ' ') failed with exit $code" }
}

function Ensure-Repo([string]$url, [string]$dir, [string]$commit, [string]$checkoutPath) {
    if (-not (Test-Path (Join-Path $dir ".git"))) {
        if (Test-Path $dir) { Remove-Item -Recurse -Force $dir }
        Write-Host "cloning metadata: $url -> $dir"
        Invoke-Git @("clone", "-c", "core.autocrlf=false", "-c", "core.eol=lf", "--filter=blob:none", "--no-checkout", $url, $dir)
    }
    # Always enforce LF checkout settings inside the vendor repo (fresh and existing clones).
    Invoke-Git @("-C", $dir, "config", "core.autocrlf", "false")
    Invoke-Git @("-C", $dir, "config", "core.eol", "lf")
    Write-Host "checking out $commit ($checkoutPath)"
    if ($checkoutPath) {
        Invoke-Git @("-C", $dir, "checkout", $commit, "--", $checkoutPath)
    } else {
        Invoke-Git @("-C", $dir, "checkout", $commit)
    }
}

New-Item -ItemType Directory -Force -Path vendor | Out-Null

Ensure-Repo "https://github.com/MaaAssistantArknights/MaaAssistantArknights" "vendor\MaaAssistantArknights" "bf524a20b2c1028940f9fa00aeb46e11de65bde9" "resource"
if ($FetchTestSet) {
    Ensure-Repo "https://github.com/MaaAssistantArknights/MaaTestSet" "vendor\MaaTestSet" "dfb2238c3882a396026d9963e0b5c6fcc6c858c4" ""
} else {
    Write-Host "skipping MaaTestSet (resource-only / portable layout; pass -IncludeTestSet to fetch it)"
}

# ---------- CRLF guard: resource\PaddleOCR\rec\keys.txt must be LF and match resource.lock ----------
$keys = "vendor\MaaAssistantArknights\resource\PaddleOCR\rec\keys.txt"
$onnx = "vendor\MaaAssistantArknights\resource\PaddleOCR\rec\inference.onnx"
if (-not (Test-Path $onnx)) { throw "vendor incomplete: missing $onnx" }
if (-not (Test-Path $keys)) { throw "vendor incomplete: missing $keys" }

function Get-Sha256Hex([string]$path) {
    return (Get-FileHash -Path $path -Algorithm SHA256).Hash.ToLowerInvariant()
}

$sha = Get-Sha256Hex $keys
if ($sha -ne $ExpectedKeysSha256) {
    Write-Host "keys.txt SHA-256 mismatch ($sha != $ExpectedKeysSha256); checking for CRLF line endings..."
    $bytes = [System.IO.File]::ReadAllBytes((Resolve-Path $keys).Path)
    $out = New-Object System.Collections.Generic.List[byte]
    $crlf = 0
    for ($i = 0; $i -lt $bytes.Length; $i++) {
        if ($bytes[$i] -eq 13 -and ($i + 1) -lt $bytes.Length -and $bytes[$i + 1] -eq 10) {
            $crlf++
        } else {
            $out.Add($bytes[$i])
        }
    }
    if ($crlf -eq 0) {
        throw "keys.txt SHA-256 mismatch ($sha) and no CRLF bytes found; vendor snapshot is corrupt or resource.lock changed."
    }
    [System.IO.File]::WriteAllBytes((Resolve-Path $keys).Path, $out.ToArray())
    $sha = Get-Sha256Hex $keys
    Write-Host "normalized $crlf CRLF sequences to LF; keys.txt is now $($out.Count) bytes, sha256=$sha"
    if ($sha -ne $ExpectedKeysSha256) {
        throw "keys.txt still does not match resource.lock after LF normalization ($sha != $ExpectedKeysSha256)."
    }
} else {
    Write-Host "keys.txt OK (LF, sha256 matches resource.lock): $keys"
}

Write-Host "vendor ready: $(Join-Path $Root 'vendor')"