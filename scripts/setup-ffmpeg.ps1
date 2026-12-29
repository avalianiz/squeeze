# Windows x64: install Tauri FFmpeg/ffprobe sidecars for this host.
#
# Prefer downloading CI-built Squeeze-minimal artifacts (small). Falls back to
# instructions if none are available — Windows source builds use the Linux
# mingw cross job in GitHub Actions (see .github/workflows/build-ffmpeg.yml).
#
# Usage:
#   powershell -ExecutionPolicy Bypass -File scripts/setup-ffmpeg.ps1
#   powershell -ExecutionPolicy Bypass -File scripts/setup-ffmpeg.ps1 -Tag ffmpeg-sidecars-2
#   powershell -ExecutionPolicy Bypass -File scripts/setup-ffmpeg.ps1 -Force

param(
    [string]$Tag = $env:SQUEEZE_FFMPEG_TAG,
    [switch]$Force
)

$ErrorActionPreference = "Stop"

if (-not $IsWindows -and $env:OS -ne "Windows_NT") {
    Write-Error "setup-ffmpeg.ps1 is for Windows. On macOS/Linux use scripts/setup-ffmpeg.sh."
    exit 1
}

$TargetTriple = "x86_64-pc-windows-msvc"
$RepoRoot = Split-Path -Parent $PSScriptRoot
$BinariesDir = Join-Path $RepoRoot "src-tauri\binaries"
$FfmpegOut = Join-Path $BinariesDir "ffmpeg-$TargetTriple.exe"
$FfprobeOut = Join-Path $BinariesDir "ffprobe-$TargetTriple.exe"

function Show-SidecarSizes {
    param([string]$FfmpegPath, [string]$FfprobePath)
    $ffMb = [math]::Round((Get-Item -LiteralPath $FfmpegPath).Length / 1MB, 1)
    $fpMb = [math]::Round((Get-Item -LiteralPath $FfprobePath).Length / 1MB, 1)
    Write-Host "  $FfmpegPath ($ffMb MB)"
    Write-Host "  $FfprobePath ($fpMb MB)"
}

if (-not $Force -and (Test-Path -LiteralPath $FfmpegOut) -and (Test-Path -LiteralPath $FfprobeOut)) {
    Write-Host "FFmpeg sidecars already present (Windows x64):"
    Show-SidecarSizes -FfmpegPath $FfmpegOut -FfprobePath $FfprobeOut
    exit 0
}

New-Item -ItemType Directory -Force -Path $BinariesDir | Out-Null

function Get-RepoSlug {
    try {
        $url = git -C $RepoRoot remote get-url origin 2>$null
        if ($url -match 'github\.com[:/](.+?)(?:\.git)?$') {
            return $Matches[1]
        }
    } catch {}
    return $null
}

$LockPath = Join-Path $RepoRoot "scripts\ffmpeg\sidecars.lock"

# The release tag and per-asset sha256 in scripts/ffmpeg/sidecars.lock.
function Read-SidecarLock {
    $lock = @{ Tag = $null; Hashes = @{} }
    foreach ($line in Get-Content -LiteralPath $LockPath) {
        $parts = $line.Trim() -split '\s+'
        if ($parts.Count -ne 2 -or $parts[0].StartsWith("#")) { continue }
        if ($parts[0] -eq "tag") {
            $lock.Tag = $parts[1]
        } elseif ($parts[0].Length -eq 64) {
            $lock.Hashes[$parts[1]] = $parts[0].ToLowerInvariant()
        }
    }
    return $lock
}

function Install-FromGitHubRelease {
    $repo = Get-RepoSlug
    if (-not $repo) {
        return $false
    }

    $assetName = "squeeze-ffmpeg-$TargetTriple.zip"
    $apiBase = "https://api.github.com/repos/$repo"
    $headers = @{
        "User-Agent" = "squeeze-setup-ffmpeg"
        "Accept"     = "application/vnd.github+json"
    }
    $lock = Read-SidecarLock
    $useTag = if ($Tag) { $Tag } else { $lock.Tag }

    Write-Host "Fetching release metadata for $useTag"
    $release = Invoke-RestMethod -Uri "$apiBase/releases/tags/$useTag" -Headers $headers
    $asset = $release.assets | Where-Object { $_.name -eq $assetName } | Select-Object -First 1
    if (-not $asset) {
        Write-Host "Release $useTag has no asset named $assetName"
        return $false
    }

    $TempDir = Join-Path ([System.IO.Path]::GetTempPath()) ("squeeze-ffmpeg-" + [guid]::NewGuid().ToString("N"))
    New-Item -ItemType Directory -Force -Path $TempDir | Out-Null
    try {
        $ZipPath = Join-Path $TempDir $assetName
        Write-Host "Downloading $($asset.browser_download_url) ..."
        Invoke-WebRequest -Uri $asset.browser_download_url -OutFile $ZipPath -UseBasicParsing

        # The locked release is checked against sidecars.lock, any other
        # release against its own SHA256SUMS.
        if ($useTag -eq $lock.Tag) {
            $expected = $lock.Hashes[$assetName]
        } else {
            $sums = $release.assets | Where-Object { $_.name -eq "SHA256SUMS" } | Select-Object -First 1
            if (-not $sums) {
                throw "Release $useTag has no SHA256SUMS, refusing an unchecked download."
            }
            $sumsText = (Invoke-WebRequest -Uri $sums.browser_download_url -UseBasicParsing).Content
            if ($sumsText -is [byte[]]) { $sumsText = [System.Text.Encoding]::UTF8.GetString($sumsText) }
            $expected = ($sumsText -split "`n" |
                Where-Object { $_ -match "^([0-9a-fA-F]{64})\s+\*?$([regex]::Escape($assetName))\s*$" } |
                ForEach-Object { $Matches[1].ToLowerInvariant() } |
                Select-Object -First 1)
        }
        if (-not $expected) {
            throw "No sha256 known for $assetName in $useTag."
        }
        $actual = (Get-FileHash -LiteralPath $ZipPath -Algorithm SHA256).Hash.ToLowerInvariant()
        if ($actual -ne $expected) {
            throw "sha256 of $assetName is $actual, expected $expected."
        }
        Write-Host "sha256 ok: $assetName"

        Expand-Archive -LiteralPath $ZipPath -DestinationPath $TempDir -Force

        $ExtractedFfmpeg = Get-ChildItem -Path $TempDir -Recurse -Filter "ffmpeg-$TargetTriple.exe" |
            Select-Object -First 1
        $ExtractedFfprobe = Get-ChildItem -Path $TempDir -Recurse -Filter "ffprobe-$TargetTriple.exe" |
            Select-Object -First 1

        if (-not $ExtractedFfmpeg -or -not $ExtractedFfprobe) {
            throw "Zip did not contain ffmpeg/ffprobe sidecars for $TargetTriple."
        }

        Copy-Item -LiteralPath $ExtractedFfmpeg.FullName -Destination $FfmpegOut -Force
        Copy-Item -LiteralPath $ExtractedFfprobe.FullName -Destination $FfprobeOut -Force
        return $true
    }
    finally {
        if (Test-Path -LiteralPath $TempDir) {
            Remove-Item -LiteralPath $TempDir -Recurse -Force -ErrorAction SilentlyContinue
        }
    }
}

$ok = $false
try {
    $ok = Install-FromGitHubRelease
} catch {
    Write-Host "Download failed: $_"
    $ok = $false
}

if (-not $ok) {
    Write-Host ""
    Write-Host "No prebuilt Squeeze-minimal FFmpeg sidecars were found for this repo yet."
    Write-Host "Build them via GitHub Actions:"
    Write-Host "  - Workflow: Build FFmpeg sidecars (.github/workflows/build-ffmpeg.yml)"
    Write-Host "  - Then re-run: npm run setup:ffmpeg"
    Write-Host ""
    Write-Host "Or copy CI artifacts manually into:"
    Write-Host "  $BinariesDir"
    Write-Host "    ffmpeg-$TargetTriple.exe"
    Write-Host "    ffprobe-$TargetTriple.exe"
    Write-Host ""
    Write-Host "Or build them from source in Docker (Git Bash):"
    Write-Host "  bash scripts/ffmpeg/docker-build.sh"
    exit 1
}

Write-Host "Installed Windows x64 sidecars:"
Show-SidecarSizes -FfmpegPath $FfmpegOut -FfprobePath $FfprobeOut

# Quick capability check when the binary can run locally.
try {
    $encoders = & $FfmpegOut -hide_banner -encoders 2>&1 | Out-String
    if ($encoders -notmatch "libx264") {
        Write-Warning "libx264 encoder not listed - sidecar may be incomplete."
    }
    if ($encoders -notmatch "\baac\b") {
        Write-Warning "aac encoder not listed - sidecar may be incomplete."
    }
} catch {
    Write-Warning "Could not run capability check: $_"
}
