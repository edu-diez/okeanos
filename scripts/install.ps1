# Install okeanos from a GitHub release (Windows x86_64).
#
#   irm https://raw.githubusercontent.com/edu-diez/okeanos/main/scripts/install.ps1 | iex
#
# Environment:
#   OKEANOS_VERSION      release tag to install, e.g. v0.33.0 (default: latest)
#   OKEANOS_INSTALL_DIR  destination directory (default: %LOCALAPPDATA%\Programs\okeanos\bin)

$ErrorActionPreference = 'Stop'
$ProgressPreference = 'SilentlyContinue'
[Net.ServicePointManager]::SecurityProtocol = [Net.ServicePointManager]::SecurityProtocol -bor [Net.SecurityProtocolType]::Tls12

$repo = 'edu-diez/okeanos'
$version = if ($env:OKEANOS_VERSION) { $env:OKEANOS_VERSION } else { 'latest' }
$installDir = if ($env:OKEANOS_INSTALL_DIR) { $env:OKEANOS_INSTALL_DIR } else { Join-Path $env:LOCALAPPDATA 'Programs\okeanos\bin' }

if (-not [Environment]::Is64BitOperatingSystem) {
    throw 'No prebuilt binary for 32-bit Windows; build from source (see README).'
}

$target = 'x86_64-pc-windows-msvc'
$name = "okeanos-$target"
$archive = "$name.zip"
$base = if ($version -eq 'latest') {
    "https://github.com/$repo/releases/latest/download"
} else {
    "https://github.com/$repo/releases/download/$version"
}

$tmp = Join-Path ([IO.Path]::GetTempPath()) ("okeanos-install-" + [Guid]::NewGuid())
New-Item -ItemType Directory -Path $tmp | Out-Null
try {
    Write-Host "Downloading $archive ($version)..."
    Invoke-WebRequest "$base/$archive" -OutFile (Join-Path $tmp $archive)
    Invoke-WebRequest "$base/SHA256SUMS.txt" -OutFile (Join-Path $tmp 'SHA256SUMS.txt')

    $line = Get-Content (Join-Path $tmp 'SHA256SUMS.txt') | Where-Object { ($_ -split '\s+')[1] -eq $archive } | Select-Object -First 1
    if (-not $line) { throw "$archive not listed in SHA256SUMS.txt" }
    $expected = ($line -split '\s+')[0]
    $actual = (Get-FileHash (Join-Path $tmp $archive) -Algorithm SHA256).Hash
    if ($expected -ne $actual) { throw "Checksum mismatch for $archive (expected $expected, got $actual)" }

    Expand-Archive (Join-Path $tmp $archive) -DestinationPath $tmp -Force
    New-Item -ItemType Directory -Path $installDir -Force | Out-Null
    Copy-Item (Join-Path $tmp "$name\okeanos.exe") (Join-Path $installDir 'okeanos.exe') -Force
} finally {
    Remove-Item $tmp -Recurse -Force -ErrorAction SilentlyContinue
}

Write-Host "Installed okeanos to $installDir\okeanos.exe"

$userPath = [Environment]::GetEnvironmentVariable('Path', 'User')
$entries = @($userPath -split ';' | Where-Object { $_ })
if ($entries -notcontains $installDir) {
    [Environment]::SetEnvironmentVariable('Path', (($entries + $installDir) -join ';'), 'User')
    $env:Path = "$env:Path;$installDir"
    Write-Host "Added $installDir to your user PATH. Restart open terminals to pick it up."
}

& (Join-Path $installDir 'okeanos.exe') --version
