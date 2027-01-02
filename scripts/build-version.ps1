# Windows version resources for the two desktop executables and the UMDF DLL.
[CmdletBinding()]
param(
    [Parameter(Mandatory)][ValidateSet('sunrise-web.exe','sunrise-vdd-setup.exe','SunriseVdd.dll')]
    [string]$FileName,
    [Parameter(Mandatory)][string]$OutputDirectory
)
$ErrorActionPreference='Stop'
$root=Split-Path -Parent $PSScriptRoot
$rc=Join-Path ${env:ProgramFiles(x86)} 'Windows Kits\10\bin\10.0.26100.0\x64\rc.exe'
if((Get-Content -LiteralPath "$root\crates\sunrise-web\Cargo.toml" -Raw) -cnotmatch '(?m)^version = "(\d+\.\d+\.\d+)"\s*$'){
    throw 'Expected a numeric desktop release version'
}
$product=$Matches[1]
$version="$product.0"
$type=1
switch -CaseSensitive ($FileName){
    'sunrise-web.exe' {$description='Sunrise desktop host'}
    'sunrise-vdd-setup.exe' {$description='Sunrise virtual display setup'}
    'SunriseVdd.dll' {
        $description='Sunrise virtual display driver'
        $type=2
        if((Get-Content -LiteralPath "$root\drivers\sunrise-vdd\SunriseVdd.inf" -Raw) -cnotmatch '(?m)^DriverVer=\d+/\d+/\d+,(\d+\.\d+\.\d+\.\d+)\s*$'){
            throw 'Expected a numeric driver version'
        }
        $version=$Matches[1]
    }
    default {throw 'Unknown release file'}
}
$null=New-Item -ItemType Directory -Force -Path $OutputDirectory
$source=Join-Path $OutputDirectory "$FileName.rc"
$resource=Join-Path $OutputDirectory "$FileName.res"
@"
1 VERSIONINFO
FILEVERSION $($version.Replace('.',','))
PRODUCTVERSION $($product.Replace('.',',')),0
FILEFLAGSMASK 0x3fL
FILEFLAGS 0
FILEOS 0x40004L
FILETYPE $type
FILESUBTYPE 0
BEGIN
  BLOCK "StringFileInfo"
  BEGIN
    BLOCK "040904b0"
    BEGIN
      VALUE "CompanyName", "Sunrise contributors\0"
      VALUE "FileDescription", "$description\0"
      VALUE "FileVersion", "$version\0"
      VALUE "InternalName", "$([IO.Path]::GetFileNameWithoutExtension($FileName))\0"
      VALUE "OriginalFilename", "$FileName\0"
      VALUE "ProductName", "Sunrise\0"
      VALUE "ProductVersion", "$product\0"
    END
  END
  BLOCK "VarFileInfo"
  BEGIN
    VALUE "Translation", 0x0409, 1200
  END
END
"@ | Set-Content -LiteralPath $source -Encoding ascii
& $rc /nologo /fo $resource $source | Out-Host
if($LASTEXITCODE){throw "Cannot build Windows version information for $FileName"}
(Resolve-Path -LiteralPath $resource).Path
