# Builds the program: release\win-unpacked\ (what install:local uses) and
# release\ConnectD-<version>-win-x64.zip (what goes on GitHub). Run with `npm run dist:win`.

$ErrorActionPreference = 'Stop'
$root = Split-Path $PSScriptRoot
Set-Location $root

$version = (Get-Content package.json -Raw | ConvertFrom-Json).version
$cargo = Get-Content src-tauri\Cargo.toml -Raw
if ($cargo -notmatch "(?m)^version = `"$([regex]::Escape($version))`"") {
  throw "src-tauri\Cargo.toml has another version than package.json ($version). Run: npm run version:sync"
}

& npx tauri build --no-bundle
if ($LASTEXITCODE -ne 0) { throw "tauri build failed ($LASTEXITCODE)" }

$target = Join-Path $root 'src-tauri\target\release'
$out = Join-Path $root 'release\win-unpacked'
if (Test-Path $out) { Remove-Item $out -Recurse -Force }
New-Item -ItemType Directory -Force $out | Out-Null
# The GNU toolchain links the WebView2 loader dynamically; the program doesn't start without it.
foreach ($f in 'ConnectD.exe', 'WebView2Loader.dll') { Copy-Item (Join-Path $target $f) $out }

$zip = Join-Path $root "release\ConnectD-$version-win-x64.zip"
if (Test-Path $zip) { Remove-Item $zip -Force }
Compress-Archive -Path (Join-Path $out '*') -DestinationPath $zip -CompressionLevel Optimal

$exe = Get-Item (Join-Path $out 'ConnectD.exe')
Write-Output ("ConnectD {0}: program {1:N1} MB, zip {2:N1} MB" -f $exe.VersionInfo.ProductVersion, ($exe.Length / 1MB), ((Get-Item $zip).Length / 1MB))
