[CmdletBinding()]
param(
    [string]$OutDir = "",
    [string]$PackageName = "",
    [switch]$ReleaseChecks,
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

    # Verify the produced PE machine type without launching the application.
    $Image = [IO.File]::ReadAllBytes($Exe)
    if ($Image.Length -lt 128 -or $Image[0] -ne 0x4d -or $Image[1] -ne 0x5a) { throw "Invalid Windows executable." }
    $PeOffset = [BitConverter]::ToInt32($Image, 0x3c)
    if ($PeOffset -lt 0 -or $PeOffset -gt ($Image.Length - 6) -or
        [BitConverter]::ToUInt32($Image, $PeOffset) -ne 0x00004550) { throw "Invalid PE header." }
    $ExpectedMachine = if ($Target.StartsWith("aarch64-")) { 0xaa64 } else { 0x8664 }
    if ([BitConverter]::ToUInt16($Image, ($PeOffset + 4)) -ne $ExpectedMachine) { throw "PE architecture does not match $Target." }

    if ($ReleaseChecks) {
        # The release must carry the real Windows icon and manifest resources.
        # Loading as a data file does not execute the program or touch monitors.
        Add-Type -TypeDefinition @'
using System;
using System.Runtime.InteropServices;
public static class KaijuReleaseResourceProbe {
    [DllImport("kernel32.dll", CharSet=CharSet.Unicode, SetLastError=true, ExactSpelling=true)]
    private static extern IntPtr LoadLibraryExW(string filename, IntPtr file, uint flags);
    [DllImport("kernel32.dll", CharSet=CharSet.Unicode, SetLastError=true, ExactSpelling=true)]
    private static extern IntPtr FindResourceW(IntPtr module, IntPtr name, IntPtr type);
    [DllImport("kernel32.dll", SetLastError=true)]
    private static extern bool FreeLibrary(IntPtr module);
    public static bool HasIconAndManifest(string filename) {
        IntPtr module = LoadLibraryExW(filename, IntPtr.Zero, 0x22); // datafile + image resource
        if (module == IntPtr.Zero) return false;
        try {
            return FindResourceW(module, (IntPtr)1, (IntPtr)14) != IntPtr.Zero
                && FindResourceW(module, (IntPtr)1, (IntPtr)24) != IntPtr.Zero;
        } finally { FreeLibrary(module); }
    }
}
'@
        if (-not [KaijuReleaseResourceProbe]::HasIconAndManifest($Exe)) {
            throw "Release executable is missing its icon or application manifest."
        }
    }

    if ($PackageName) {
        if ($PackageName -notmatch '^[A-Za-z0-9][A-Za-z0-9._-]{0,100}$' -or $PackageName.Contains("..")) {
            throw "PackageName must be a plain file basename."
        }
        $Name = $PackageName
    } else {
        $Stamp = Get-Date -Format "yyyyMMdd-HHmmss"
        $Name = "KaijusDashboard-$($Package.version)-$Target-$Stamp"
    }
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

    # Inspect the archive to guarantee a byte-identical, double-clickable EXE at the ZIP root.
    Add-Type -AssemblyName System.IO.Compression.FileSystem
    $Archive = [IO.Compression.ZipFile]::OpenRead($Zip)
    try {
        $Entries = @($Archive.Entries | ForEach-Object { $_.FullName.Replace("\", "/") })
        # Windows extraction is case-insensitive. Reject duplicate entry names
        # as well as unsafe paths rather than accepting an ambiguous package.
        $SeenEntries = [System.Collections.Generic.HashSet[string]]::new([System.StringComparer]::OrdinalIgnoreCase)
        foreach ($EntryName in $Entries) {
            if (-not $SeenEntries.Add($EntryName) -or $EntryName.StartsWith("/") -or
                $EntryName.Contains(":") -or (($EntryName -split "/") -contains "..")) {
                throw "Unsafe or duplicate archive entry: $EntryName."
            }
        }
        foreach ($Required in @("kaijus-dashboard.exe", "README.md", "LICENSE")) {
            if ($Required -cnotin $Entries) { throw "Package is missing $Required." }
            $RequiredEntry = $Archive.GetEntry($Required)
            if ($null -eq $RequiredEntry -or $RequiredEntry.Length -le 0) {
                throw "Package entry is empty: $Required."
            }
        }
        $ExeEntry = $Archive.GetEntry("kaijus-dashboard.exe")
        $Stream = $ExeEntry.Open()
        $Sha = [System.Security.Cryptography.SHA256]::Create()
        try {
            $ArchivedExeHash = [BitConverter]::ToString($Sha.ComputeHash($Stream)).Replace("-", "")
        } finally {
            $Stream.Dispose()
            $Sha.Dispose()
        }
        if ($ArchivedExeHash -ne (Get-FileHash -Algorithm SHA256 -LiteralPath $Exe).Hash) {
            throw "Archived dashboard executable differs from the verified build."
        }
        if ($ReleaseChecks) {
            if (-not ($Entries -like "third-party/*/LICENSE*") -or
                -not ($Entries -like "third-party/rust/licenses/*")) {
                throw "Release package is missing dependency or Rust license notices."
            }
        }
    } finally {
        $Archive.Dispose()
    }
    $Hash = (Get-FileHash -Algorithm SHA256 -LiteralPath $Zip).Hash.ToLowerInvariant()
    "$Hash  $([IO.Path]::GetFileName($Zip))" | Set-Content -Encoding ascii -LiteralPath "$Zip.sha256"
    Write-Host "Packaged $Zip"
    Write-Host "SHA256: $Hash"
} finally {
    Pop-Location
}
