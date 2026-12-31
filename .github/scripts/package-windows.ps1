[CmdletBinding()]
param(
    [Parameter(Mandatory)][ValidatePattern('^v\d+\.\d+\.\d+(-[0-9A-Za-z.-]+)?$')][string] $Tag,
    [string] $BuildDirectory = 'target/release',
    [string] $OutputDirectory = 'target/windows-package'
)

$ErrorActionPreference = 'Stop'
$root = (Resolve-Path (Join-Path $PSScriptRoot '../..')).Path
$build = (Resolve-Path -LiteralPath $BuildDirectory).Path
if (Test-Path -LiteralPath $OutputDirectory) {
    throw "Choose a new output directory to avoid packaging stale files: $OutputDirectory"
}
$dist = (New-Item -ItemType Directory -Path $OutputDirectory).FullName
$stage = (New-Item -ItemType Directory -Path (Join-Path $dist 'JobMother')).FullName
$version = $Tag.Substring(1)
$cli = Join-Path $build 'kura-cli.exe'
$actualVersion = & $cli --version
if ($LASTEXITCODE -ne 0 -or $actualVersion -ne "kura-cli $version") {
    throw "Unexpected CLI version: $actualVersion"
}
$desktop = Get-Item -LiteralPath (Join-Path $build 'jobmother.exe')
if ($desktop.VersionInfo.ProductVersion -ne $version) {
    throw "Unexpected desktop version: $($desktop.VersionInfo.ProductVersion)"
}

# An explicit allowlist keeps local data, configuration overrides and profiles out of the archive.
$files = [ordered]@{
    'jobmother.exe' = $desktop.FullName
    'kura-cli.exe' = $cli
    'README.md' = Join-Path $root 'README.md'
    'config.example.yaml' = Join-Path $root 'config.example.yaml'
    'LICENSE-APACHE' = Join-Path $root 'LICENSE-APACHE'
    'LICENSE-MIT' = Join-Path $root 'LICENSE-MIT'
    '快速开始.txt' = Join-Path $root 'docs/quickstart.zh-CN.txt'
}
foreach ($name in $files.Keys) {
    Copy-Item -LiteralPath $files[$name] -Destination (Join-Path $stage $name)
}
$archiveName = "JobMother-Windows-x64-$Tag.zip"
$archive = Join-Path $dist $archiveName
[IO.Compression.ZipFile]::CreateFromDirectory($stage, $archive, [IO.Compression.CompressionLevel]::Optimal, $true)
$zip = [IO.Compression.ZipFile]::OpenRead($archive)
try {
    if ($zip.Entries.Count -ne $files.Count) { throw 'Unexpected file count in portable archive' }
    foreach ($name in $files.Keys) {
        $entry = $zip.GetEntry("JobMother/$name")
        if ($null -eq $entry) { throw "Missing $name" }
        $stream = $entry.Open()
        try {
            $digest = (Get-FileHash -InputStream $stream -Algorithm SHA256).Hash
        } finally {
            $stream.Dispose()
        }
        if ($digest -ne (Get-FileHash -LiteralPath $files[$name] -Algorithm SHA256).Hash) {
            throw "Verification failed for $name"
        }
    }
} finally {
    $zip.Dispose()
}
$lines = foreach ($path in @($desktop.FullName, $cli, $archive)) {
    $sum = (Get-FileHash -LiteralPath $path -Algorithm SHA256).Hash.ToLowerInvariant()
    "$sum  $([IO.Path]::GetFileName($path))"
}
$lines | Set-Content -LiteralPath (Join-Path $dist 'SHA256SUMS.txt') -Encoding ascii
$lines
