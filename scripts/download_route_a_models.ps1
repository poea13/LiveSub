$ErrorActionPreference = 'Stop'

$baseDir = Join-Path $env:LOCALAPPDATA 'LiveSub\models'
$zipDir  = Join-Path $baseDir 'streaming-zipformer-en'
$opusDir = Join-Path $baseDir 'opus-mt-en-zh'

New-Item -ItemType Directory -Force -Path $zipDir | Out-Null
New-Item -ItemType Directory -Force -Path $opusDir | Out-Null

$files = @(
    @{
        Dir  = $zipDir
        Name = 'encoder-epoch-99-avg-1-chunk-16-left-128.int8.onnx'
        Repo = 'csukuangfj/sherpa-onnx-streaming-zipformer-en-2023-06-26'
        Path = 'encoder-epoch-99-avg-1-chunk-16-left-128.int8.onnx'
    },
    @{
        Dir  = $zipDir
        Name = 'decoder-epoch-99-avg-1-chunk-16-left-128.int8.onnx'
        Repo = 'csukuangfj/sherpa-onnx-streaming-zipformer-en-2023-06-26'
        Path = 'decoder-epoch-99-avg-1-chunk-16-left-128.int8.onnx'
    },
    @{
        Dir  = $zipDir
        Name = 'joiner-epoch-99-avg-1-chunk-16-left-128.int8.onnx'
        Repo = 'csukuangfj/sherpa-onnx-streaming-zipformer-en-2023-06-26'
        Path = 'joiner-epoch-99-avg-1-chunk-16-left-128.int8.onnx'
    },
    @{
        Dir  = $zipDir
        Name = 'tokens.txt'
        Repo = 'csukuangfj/sherpa-onnx-streaming-zipformer-en-2023-06-26'
        Path = 'tokens.txt'
    },
    @{
        Dir  = $opusDir
        Name = 'encoder_model_quantized.onnx'
        Repo = 'Xenova/opus-mt-en-zh'
        Path = 'onnx/encoder_model_quantized.onnx'
    },
    @{
        Dir  = $opusDir
        Name = 'decoder_model_merged_quantized.onnx'
        Repo = 'Xenova/opus-mt-en-zh'
        Path = 'onnx/decoder_model_merged_quantized.onnx'
    },
    @{
        Dir  = $opusDir
        Name = 'tokenizer.json'
        Repo = 'Xenova/opus-mt-en-zh'
        Path = 'tokenizer.json'
    },
    @{
        Dir  = $opusDir
        Name = 'config.json'
        Repo = 'Xenova/opus-mt-en-zh'
        Path = 'config.json'
    }
)

$mirrors = @('https://huggingface.co', 'https://hf-mirror.com')

foreach ($f in $files) {
    $dst = Join-Path $f.Dir $f.Name
    if ((Test-Path $dst) -and ((Get-Item $dst).Length -gt 0)) {
        Write-Output "[SKIP] $($f.Name) already exists ($((Get-Item $dst).Length) bytes)"
        continue
    }
    $tmp = "$dst.part"
    $ok = $false
    foreach ($hostBase in $mirrors) {
        $url = "$hostBase/$($f.Repo)/resolve/main/$($f.Path)"
        Write-Output "[GET ] $($f.Name) from $hostBase ..."
        try {
            & curl.exe -L --fail --silent --show-error --retry 2 --connect-timeout 15 --max-time 300 -o $tmp $url
            if ($LASTEXITCODE -eq 0 -and (Test-Path $tmp) -and ((Get-Item $tmp).Length -gt 0)) {
                Move-Item -Path $tmp -Destination $dst -Force
                $mb = [math]::Round((Get-Item $dst).Length / 1MB, 2)
                Write-Output "[OK  ] $($f.Name) ($mb MB)"
                $ok = $true
                break
            }
        } catch {
            Write-Output "[WARN] failed from $hostBase : $($_.Exception.Message)"
        }
        if (Test-Path $tmp) { Remove-Item -Force $tmp }
    }
    if (-not $ok) {
        throw "Failed to download $($f.Name) from all mirrors"
    }
}

Write-Output "[DONE] Route A models ready at $baseDir"
