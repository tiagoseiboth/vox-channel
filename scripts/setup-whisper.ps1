param(
    [ValidateSet("base", "small")]
    [string]$Model = "base",
    [switch]$Force
)

$ErrorActionPreference = "Stop"

$ProjectRoot = Split-Path -Parent $PSScriptRoot
$RuntimeDir = Join-Path $ProjectRoot "runtime\whisper"
$ModelsDir = Join-Path $ProjectRoot "models"

New-Item -ItemType Directory -Force -Path $RuntimeDir | Out-Null
New-Item -ItemType Directory -Force -Path $ModelsDir | Out-Null

$WhisperVersion = "v1.8.4"
$WhisperZipUrl = "https://github.com/ggml-org/whisper.cpp/releases/download/$WhisperVersion/whisper-bin-x64.zip"
$ServerExe = Join-Path $RuntimeDir "whisper-server.exe"

if ($Force -or -not (Test-Path $ServerExe)) {
    $ZipPath = Join-Path $RuntimeDir "whisper-bin-x64.zip"
    Write-Host "[VoxChannel] Baixando whisper.cpp $WhisperVersion (Windows x64)..."
    Invoke-WebRequest -Uri $WhisperZipUrl -OutFile $ZipPath -UseBasicParsing

    $ExtractTemp = Join-Path $RuntimeDir "_extract"
    if (Test-Path $ExtractTemp) {
        Remove-Item -Recurse -Force $ExtractTemp
    }
    Expand-Archive -Path $ZipPath -DestinationPath $ExtractTemp -Force

    # Alguns releases colocam arquivos dentro de Release/ ou na raiz do zip
    $Files = Get-ChildItem -Path $ExtractTemp -Recurse -File
    foreach ($f in $Files) {
        Copy-Item -Path $f.FullName -Destination (Join-Path $RuntimeDir $f.Name) -Force
    }

    Remove-Item -Recurse -Force $ExtractTemp
    Remove-Item -Force $ZipPath

    if (-not (Test-Path $ServerExe)) {
        throw "whisper-server.exe não encontrado após extração em $RuntimeDir"
    }
    Write-Host "[VoxChannel] Runtime extraído em $RuntimeDir"
} else {
    Write-Host "[VoxChannel] Runtime já presente em $ServerExe (pulando download)."
}

$ModelFile = if ($Model -eq "small") { "ggml-small-q5_1.bin" } else { "ggml-base-q5_1.bin" }
$ModelUrl = "https://huggingface.co/ggerganov/whisper.cpp/resolve/main/$ModelFile"
$ModelDest = Join-Path $ModelsDir $ModelFile

if ($Force -or -not (Test-Path $ModelDest)) {
    Write-Host "[VoxChannel] Baixando modelo $ModelFile..."
    Invoke-WebRequest -Uri $ModelUrl -OutFile $ModelDest -UseBasicParsing
    Write-Host "[VoxChannel] Modelo salvo em $ModelDest"
} else {
    Write-Host "[VoxChannel] Modelo já presente em $ModelDest (pulando download)."
}

Write-Host "[VoxChannel] Setup concluído."
