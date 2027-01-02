# Run only in the certificate owner's profile, independently of the network process.
[CmdletBinding()]
param(
    [Parameter(Mandatory)][ValidatePattern('^[a-z0-9.-]+$')][string]$Domain,
    [switch]$Staging
)
$ErrorActionPreference = 'Stop'
$ProgressPreference = 'SilentlyContinue'
if (!$IsWindows -or $PSVersionTable.PSVersion -lt [version]'7.4' -or
    $Domain -notmatch '^[a-z0-9][a-z0-9.-]*\.[a-z]{2,}$' -or $Domain.Contains('..')) { throw 'Requires Windows, PowerShell 7.4+ and a DNS name' }
$root = Join-Path $env:LOCALAPPDATA 'Sunrise'
$certs = Join-Path $root 'Certificates'
$dir = Join-Path $root $Domain
$module = Join-Path $certs 'Posh-ACME\4.37.1\Posh-ACME.psd1'
$previous = $env:POSHACME_HOME
$lock = $null
$phase = 'local configuration'
try {
    $config = Import-Clixml -LiteralPath (Join-Path $certs "$Domain.xml")
    if ($config.Domain -cne $Domain -or $config.Token -isnot [securestring]) { throw 'Missing token' }
    $lock = [IO.File]::Open((Join-Path $certs "$Domain.lock"),'OpenOrCreate','ReadWrite','None')
    $env:POSHACME_HOME = Join-Path $certs "orders-$Domain"
    New-Item -ItemType Directory -Path $env:POSHACME_HOME -Force | Out-Null
    Import-Module $module -DisableNameChecking
    $phase = 'ACME directory and subscriber agreement'
    $server = if ($Staging) { 'LE_STAGE' } else { 'LE_PROD' }
    Set-PAServer $server | Out-Null
    if (!$Staging -and (Get-PAServer).meta.termsOfService -cne $config.Terms) { throw 'Review updated terms' }
    $phase = 'DNS-01 order'
    $argsDns = @{ CFToken = $config.Token }
    if ((Get-PAAccount) -and (Get-PAOrder -MainDomain $Domain -ErrorAction SilentlyContinue).status -eq 'valid' -and
        (Get-PACertificate -MainDomain $Domain -ErrorAction SilentlyContinue)) {
        Submit-Renewal -MainDomain $Domain -PluginArgs $argsDns | Out-Null
    } else {
        New-PACertificate $Domain -AcceptTOS -Plugin Cloudflare -PluginArgs $argsDns -DnsSleep 60 -CertKeyLength ec-256 | Out-Null
    }
    $phase = 'certificate validation'
    $cert = Get-PACertificate -MainDomain $Domain
    $leaf = [Security.Cryptography.X509Certificates.X509Certificate2]::CreateFromPemFile($cert.FullChainFile,$cert.KeyFile)
    if (!$leaf.HasPrivateKey -or !$leaf.MatchesHostname($Domain,$false,$false) -or
        $leaf.NotAfter -le (Get-Date) -or $leaf.NotBefore -gt (Get-Date)) { throw 'Invalid certificate' }
    if ($Staging) { Write-Output 'Staging order validated. No deployment.'; return }
    $chain = [Security.Cryptography.X509Certificates.X509Chain]::new()
    $chain.ChainPolicy.ExtraStore.ImportFromPemFile($cert.ChainFile)
    $chain.ChainPolicy.RevocationMode = 'NoCheck'
    $null = $chain.ChainPolicy.ApplicationPolicy.Add([Security.Cryptography.Oid]::new('1.3.6.1.5.5.7.3.1'))
    if (!$chain.Build($leaf)) { throw 'Untrusted chain' }
    $phase = 'atomic PEM update'
    New-Item -ItemType Directory -Path $dir -Force | Out-Null
    $path = Join-Path $dir 'tls.pem'
    $pem = [IO.File]::ReadAllText($cert.FullChainFile).Trim() + [Environment]::NewLine + [IO.File]::ReadAllText($cert.KeyFile).Trim() + [Environment]::NewLine
    if (!(Test-Path -LiteralPath $path) -or [IO.File]::ReadAllText($path) -cne $pem) {
        [IO.File]::WriteAllText("$path.new",$pem)
        [IO.File]::Move("$path.new",$path,$true)
    }
    Write-Output "TLS ready for $Domain until $($leaf.NotAfter.ToString('s'))"
} catch {
    # Never echo request headers, plugin arguments, DNS values or PEM material.
    $status = $_.Exception.Response.StatusCode
    $location = Split-Path -Leaf $_.InvocationInfo.ScriptName
    $line = $_.InvocationInfo.ScriptLineNumber
    Write-Error "Certificate check failed at $phase ($status $location $line). Existing TLS file retained." -ErrorAction Continue
    exit 1
} finally {
    if ($config.Token -is [securestring]) { $config.Token.Dispose() }
    if ($leaf) { $leaf.Dispose() }
    if ($chain) { $chain.Dispose() }
    if ($lock) { $lock.Dispose() }
    $env:POSHACME_HOME = $previous
}
