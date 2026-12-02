param([string]$Version, [switch]$Release)

$ErrorActionPreference = 'Stop'
$metadata = cargo metadata --no-deps --format-version 1
if ($LASTEXITCODE -ne 0) { throw 'Could not read the Cargo package version' }
$package = ($metadata | ConvertFrom-Json).packages | Where-Object name -eq 'wakezilla'
if ($Version -and $Version -cne $package.version) { throw "Release tag does not match Cargo version $($package.version)" }
$Version = $package.version
if ($Version -notmatch '^(\d+)\.(\d+)\.(\d+)(?:[-+][0-9A-Za-z.+-]+)?$') { throw "Invalid version $Version" }
$numericVersion = (@([uint16]$Matches[1], [uint16]$Matches[2], [uint16]$Matches[3], 0) -join ',')

$kits = (Get-ItemProperty 'HKLM:\SOFTWARE\Microsoft\Windows Kits\Installed Roots').KitsRoot10
$rc = Get-ChildItem (Join-Path $kits 'bin\*\x64\rc.exe') |
    Sort-Object { [version]$_.Directory.Parent.Name } -Descending | Select-Object -First 1
if (-not $rc) { throw 'Windows SDK resource compiler (rc.exe) is required' }

$dir = New-Item -ItemType Directory -Force -Path 'target/windows-resources'
$source = Join-Path $dir "wakezilla-$Version.rc"
$resource = Join-Path $dir "wakezilla-$Version.res"
@"
1 VERSIONINFO
 FILEVERSION $numericVersion
 PRODUCTVERSION $numericVersion
 FILETYPE 1
BEGIN
 BLOCK "StringFileInfo"
 BEGIN
  BLOCK "040904B0"
  BEGIN
   VALUE "ProductName", "Wakezilla\0"
   VALUE "ProductVersion", "$Version\0"
   VALUE "FileVersion", "$Version\0"
  END
 END
 BLOCK "VarFileInfo"
 BEGIN
  VALUE "Translation", 0x409, 1200
 END
END
"@ | Set-Content -LiteralPath $source -Encoding Ascii
& $rc.FullName /nologo /fo $resource $source
if ($LASTEXITCODE -ne 0) { throw 'Could not compile the Windows version resource' }

$buildArgs = @()
if ($Release) { $buildArgs = @('--release', '--target', 'x86_64-pc-windows-msvc') }
foreach ($name in 'wakezilla', 'wakezilla-tray') {
    cargo rustc -p wakezilla --locked --features client-window --bin $name @buildArgs -- -C "link-arg=$resource"
    if ($LASTEXITCODE -ne 0) { throw "Could not build $name" }
}
