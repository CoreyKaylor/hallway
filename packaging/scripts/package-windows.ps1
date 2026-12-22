param(
    [Parameter(Mandatory = $true)][string]$Tag,
    [Parameter(Mandatory = $true)][string]$Target,
    [Parameter(Mandatory = $true)][string]$BinDir,
    [Parameter(Mandatory = $true)][string]$OutDir
)

$ErrorActionPreference = "Stop"

$RootDir = (Resolve-Path (Join-Path $PSScriptRoot "..\..")).Path
New-Item -ItemType Directory -Force -Path $OutDir | Out-Null

foreach ($bin in @("hallway.exe", "hallway-tui.exe", "hallway-cli.exe")) {
    $binPath = Join-Path $BinDir $bin
    if (-not (Test-Path $binPath)) {
        throw "Missing executable: $binPath"
    }
}

$ArchiveName = "hallway-$Tag-$Target"
$WorkDir = Join-Path ([System.IO.Path]::GetTempPath()) ("hallway-pkg-" + [System.Guid]::NewGuid().ToString("N"))
$StageDir = Join-Path $WorkDir $ArchiveName
New-Item -ItemType Directory -Force -Path $StageDir | Out-Null

try {
    Copy-Item (Join-Path $BinDir "hallway.exe") $StageDir
    Copy-Item (Join-Path $BinDir "hallway-tui.exe") $StageDir
    Copy-Item (Join-Path $BinDir "hallway-cli.exe") $StageDir
    Copy-Item (Join-Path $RootDir "README.md") $StageDir
    Copy-Item (Join-Path $RootDir "LICENSE-MIT") $StageDir
    Copy-Item (Join-Path $RootDir "LICENSE-APACHE") $StageDir
    Copy-Item (Join-Path $RootDir "NOTICE") $StageDir
    Copy-Item (Join-Path $RootDir "ATTRIBUTION.md") $StageDir
    Copy-Item (Join-Path $RootDir "THIRD_PARTY_LICENSES.txt") $StageDir
    Copy-Item (Join-Path $RootDir "PRIVACY.md") $StageDir

    $ZipPath = Join-Path (Resolve-Path $OutDir).Path "$ArchiveName.zip"
    if (Test-Path $ZipPath) {
        Remove-Item $ZipPath -Force
    }
    Compress-Archive -Path $StageDir -DestinationPath $ZipPath -CompressionLevel Optimal
} finally {
    if (Test-Path $WorkDir) {
        Remove-Item $WorkDir -Recurse -Force
    }
}
