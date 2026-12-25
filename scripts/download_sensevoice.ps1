param(
    [string]$TargetDir = (Join-Path $env:LOCALAPPDATA "LiveSub\models\sherpa-onnx-sense-voice-zh-en-ja-ko-yue-int8-2025-09-09"),
    [switch]$Force
)

$ErrorActionPreference = "Stop"

New-Item -ItemType Directory -Force -Path $TargetDir | Out-Null

$files = @(
    @{
        Name   = "model.int8.onnx"
        Sha256 = "c71f0ce00bec95b07744e116345e33d8cbbe08cef896382cf907bf4b51a2cd51"
        UrlMs  = "https://modelscope.cn/models/poloniumrock/SenseVoiceSmallOnnx/resolve/master/model.int8.onnx"
        UrlGh  = "https://github.com/k2-fsa/sherpa-onnx/releases/download/asr-models/sherpa-onnx-sense-voice-zh-en-ja-ko-yue-int8-2025-09-09.tar.bz2"
    },
    @{
        Name   = "tokens.txt"
        Sha256 = "f449eb28dc567533d7fa59be34e2abca8784f771850c78a47fb731a31429a1dc"
        UrlMs  = "https://modelscope.cn/models/poloniumrock/SenseVoiceSmallOnnx/resolve/master/tokens.txt"
        UrlGh  = ""
    }
)

function Test-FileSha256([string]$Path, [string]$Expected) {
    if (-not (Test-Path $Path)) { return $false }
    $actual = (Get-FileHash -Path $Path -Algorithm SHA256).Hash.ToLowerInvariant()
    return $actual -eq $Expected.ToLowerInvariant()
}

$needGhFallback = $false
foreach ($f in $files) {
    $dest = Join-Path $TargetDir $f.Name
    if (-not $Force -and (Test-FileSha256 $dest $f.Sha256)) {
        Write-Host "[OK] $($f.Name) already present and SHA256 verified." -ForegroundColor Green
        continue
    }

    Write-Host "[DL] Downloading $($f.Name) from ModelScope..." -ForegroundColor Cyan
    $tmp = "$dest.part"
    try {
        Invoke-WebRequest -Uri $f.UrlMs -OutFile $tmp -UseBasicParsing -TimeoutSec 180
        if (Test-FileSha256 $tmp $f.Sha256) {
            Move-Item -Force -Path $tmp -Destination $dest
            Write-Host "[OK] $($f.Name) verified." -ForegroundColor Green
        } else {
            Remove-Item -Force -ErrorAction SilentlyContinue $tmp
            Write-Warning "$($f.Name) SHA256 mismatch from ModelScope."
            $needGhFallback = $true
        }
    } catch {
        Remove-Item -Force -ErrorAction SilentlyContinue $tmp
        Write-Warning "ModelScope download failed for $($f.Name): $($_.Exception.Message)"
        $needGhFallback = $true
    }
}

if ($needGhFallback) {
    $ghArchiveUrl = "https://github.com/k2-fsa/sherpa-onnx/releases/download/asr-models/sherpa-onnx-sense-voice-zh-en-ja-ko-yue-int8-2025-09-09.tar.bz2"
    $ghArchiveSha = "7305f7905bfcf77fa0b39388a313f3da35c68d971661a65475b56fb2162c8e63"
    $archivePath = Join-Path $env:TEMP "sensevoice-int8-2025-09-09.tar.bz2"

    Write-Host "[DL] Falling back to GitHub release archive..." -ForegroundColor Yellow
    Invoke-WebRequest -Uri $ghArchiveUrl -OutFile $archivePath -UseBasicParsing -TimeoutSec 300
    if (-not (Test-FileSha256 $archivePath $ghArchiveSha)) {
        Remove-Item -Force -ErrorAction SilentlyContinue $archivePath
        throw "GitHub archive SHA256 verification failed!"
    }

    $extractRoot = Join-Path $env:TEMP "sensevoice-extract"
    if (Test-Path $extractRoot) { Remove-Item -Recurse -Force $extractRoot }
    New-Item -ItemType Directory -Force -Path $extractRoot | Out-Null
    tar -xjf $archivePath -C $extractRoot

    $subDir = Join-Path $extractRoot "sherpa-onnx-sense-voice-zh-en-ja-ko-yue-int8-2025-09-09"
    Copy-Item -Force (Join-Path $subDir "model.int8.onnx") (Join-Path $TargetDir "model.int8.onnx")
    Copy-Item -Force (Join-Path $subDir "tokens.txt") (Join-Path $TargetDir "tokens.txt")
    Remove-Item -Force -ErrorAction SilentlyContinue $archivePath
    Remove-Item -Recurse -Force -ErrorAction SilentlyContinue $extractRoot
}

foreach ($f in $files) {
    $dest = Join-Path $TargetDir $f.Name
    if (-not (Test-FileSha256 $dest $f.Sha256)) {
        throw "Final SHA256 verification failed for $dest"
    }
}

Write-Host "[DONE] SenseVoice-Small INT8 ready at: $TargetDir" -ForegroundColor Green
