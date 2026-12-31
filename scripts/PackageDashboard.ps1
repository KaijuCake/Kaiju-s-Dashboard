[CmdletBinding()]
param(
    [string]$OutDir = "",
    [ValidateSet("x86_64-pc-windows-msvc", "x86_64-pc-windows-gnu", "aarch64-pc-windows-msvc")]
    [string]$Target = "x86_64-pc-windows-msvc"
)

$ErrorActionPreference = "Stop"
$Root = (Resolve-Path (Join-Path $PSScriptRoot "..")).Path
if (-not $OutDir) { $OutDir = Join-Path $Root "dist" }
$OutDir = [IO.Path]::GetFullPath($OutDir)
New-Item -ItemType Directory -Force -Path $OutDir | Out-Null

Push-Location $Root
try {
    cargo build --release --locked --target $Target
    if ($LASTEXITCODE -ne 0) { throw "Dashboard build failed ($LASTEXITCODE)." }

    $CargoMetadata = cargo metadata --locked --filter-platform $Target --format-version 1 | ConvertFrom-Json
    if ($LASTEXITCODE -ne 0) { throw "Could not read Cargo metadata." }
    $Package = $CargoMetadata.packages | Where-Object name -eq "kaijus-dashboard" | Select-Object -First 1
    if (-not $Package) { throw "Dashboard package not found." }
    $Exe = Join-Path $CargoMetadata.target_directory "$Target/release/kaijus-dashboard.exe"
    if (-not (Test-Path -LiteralPath $Exe -PathType Leaf)) { throw "Dashboard executable was not produced." }

    $Stamp = Get-Date -Format "yyyyMMdd-HHmmss"
    $Name = "KaijusDashboard-$($Package.version)-$Target-$Stamp"
    $Stage = Join-Path $OutDir $Name
    $Zip = "$Stage.zip"
    if ((Test-Path -LiteralPath $Stage) -or (Test-Path -LiteralPath $Zip)) { throw "Package already exists: $Name." }
    New-Item -ItemType Directory -Path $Stage | Out-Null
    Copy-Item -LiteralPath $Exe -Destination $Stage
    Copy-Item -LiteralPath (Join-Path $Root "README.md"), (Join-Path $Root "LICENSE") -Destination $Stage
    $Notices = Join-Path $Stage "third-party"
    New-Item -ItemType Directory -Path $Notices | Out-Null
    foreach ($Dependency in $CargoMetadata.packages | Where-Object { $_.source }) {
        $DependencyDir = Split-Path -Parent $Dependency.manifest_path
        $Licenses = @(Get-ChildItem -LiteralPath $DependencyDir -File | Where-Object {
            $_.Name -match "^(LICENSE|LICENCE|COPYING|NOTICE)([-_.]|$)"
        })
        if ($Licenses.Count -gt 0) {
            $Dest = Join-Path $Notices "$($Dependency.name)-$($Dependency.version)"
            New-Item -ItemType Directory -Force -Path $Dest | Out-Null
            foreach ($License in $Licenses) { Copy-Item -LiteralPath $License.FullName -Destination $Dest }
        }
    }
    $SysRoot = rustc --print sysroot
    if ($LASTEXITCODE -eq 0 -and $SysRoot) {
        $RustDoc = Join-Path $SysRoot.Trim() "share/doc/rust"
        $RustNotices = Join-Path $Notices "rust"
        New-Item -ItemType Directory -Force -Path $RustNotices | Out-Null
        foreach ($File in @("COPYRIGHT-library.html", "licenses")) {
            $Source = Join-Path $RustDoc $File
            if (Test-Path -LiteralPath $Source) {
                Copy-Item -LiteralPath $Source -Destination $RustNotices -Recurse
            }
        }
    }
    Compress-Archive -LiteralPath (Get-ChildItem -LiteralPath $Stage | ForEach-Object FullName) -DestinationPath $Zip
    $Hash = (Get-FileHash -Algorithm SHA256 -LiteralPath $Zip).Hash.ToLowerInvariant()
    "$Hash  $([IO.Path]::GetFileName($Zip))" | Set-Content -Encoding ascii -LiteralPath "$Zip.sha256"
    Write-Host "Packaged $Zip"
    Write-Host "SHA256: $Hash"
} finally {
    Pop-Location
}
