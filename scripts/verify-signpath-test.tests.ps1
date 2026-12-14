#Requires -Version 7.2
# Synthetic signatures and an in-memory store: never install a certificate on this machine.
Set-StrictMode -Version Latest
$ErrorActionPreference = 'Stop'
. "$PSScriptRoot/verify-signpath-test.ps1"

$temporary = Join-Path ([IO.Path]::GetTempPath()) ("signpath-verifier-" + [guid]::NewGuid())
$environmentNames = 'GITHUB_ACTIONS', 'RUNNER_ENVIRONMENT', 'RUNNER_OS', 'GITHUB_REPOSITORY', 'GITHUB_REF'
$savedEnvironment = @{}
foreach ($name in $environmentNames) { $savedEnvironment[$name] = [Environment]::GetEnvironmentVariable($name, 'Process') }
$rsa = [Security.Cryptography.RSA]::Create(2048)
$request = [Security.Cryptography.X509Certificates.CertificateRequest]::new(
    'CN=ZeroConverter synthetic verification test', $rsa,
    [Security.Cryptography.HashAlgorithmName]::SHA256, [Security.Cryptography.RSASignaturePadding]::Pkcs1)
$certificate = $request.CreateSelfSigned([DateTimeOffset]::UtcNow.AddDays(-1), [DateTimeOffset]::UtcNow.AddDays(1))
$pin = $certificate.GetCertHashString([Security.Cryptography.HashAlgorithmName]::SHA256)
$fakeStore = [pscustomobject]@{ Certificates = [Security.Cryptography.X509Certificates.X509Certificate2Collection]::new() }
$fakeStore | Add-Member ScriptMethod Open { param($flags) $script:operations.Open++ }
$fakeStore | Add-Member ScriptMethod Add { param($cert) $script:operations.Add++; [void]$this.Certificates.Add($cert) }
$fakeStore | Add-Member ScriptMethod Remove { param($cert) $script:operations.Remove++; $this.Certificates.Remove($cert) }
$fakeStore | Add-Member ScriptMethod Close { $script:operations.Close++ }

function Test-SignPathTestAdministrator { $script:isAdministrator }
function New-SignPathTestRootStore { $script:operations.Create++; $script:fakeStore }
function Get-AuthenticodeSignature {
    param([string]$LiteralPath)
    $script:signatureCalls++
    if ($script:signatureCalls -eq 1) { return $script:before }
    return $script:after
}
function Invoke-Case {
    param([string]$Name, [scriptblock]$Arrange, [string]$ExpectedError, [int]$Trust = 0, [int]$Adds = -1)
    $env:GITHUB_ACTIONS = 'true'
    $env:RUNNER_ENVIRONMENT = 'github-hosted'
    $env:RUNNER_OS = 'Windows'
    $env:GITHUB_REPOSITORY = 'zerofoundry/ZeroConverter'
    $env:GITHUB_REF = 'refs/heads/main'
    $script:operations = @{ Create = 0; Open = 0; Add = 0; Remove = 0; Close = 0 }
    $script:isAdministrator = $true
    $script:signatureCalls = 0
    $script:fakeStore.Certificates.Clear()
    $script:before = [pscustomobject]@{ Status = 'NotTrusted'; SignerCertificate = $certificate; SignatureType = 'Authenticode'; TimeStamperCertificate = $certificate }
    $script:after = [pscustomobject]@{ Status = 'Valid'; SignerCertificate = $certificate; SignatureType = 'Authenticode'; TimeStamperCertificate = $certificate }
    $script:arguments = @{ SignedDirectory = "$temporary/signed"; UnsignedInstaller = "$temporary/ZeroConverter_0.2.5_x64-setup.exe"; ExpectedCertificateSha256 = $pin }
    Get-ChildItem -LiteralPath "$temporary/signed" -File | Remove-Item -Force
    Set-Content -LiteralPath "$temporary/signed/ZeroConverter_0.2.5_x64-setup.exe" -Value 'synthetic signed fixture'
    & $Arrange
    $failure = $null
    try { Invoke-SignPathTestVerification @script:arguments *> $null }
    catch { $failure = $_.Exception.Message }
    if ($ExpectedError) {
        if (!$failure -or $failure -notmatch $ExpectedError) { throw "$($Name): unexpected result: $failure" }
    }
    elseif ($failure) { throw "$($Name): $failure" }
    if ($Adds -lt 0) { $Adds = $Trust }
    foreach ($operation in 'Create', 'Open', 'Close') {
        if ($script:operations[$operation] -ne $Trust) { throw "$($Name): unexpected $operation operation" }
    }
    foreach ($operation in 'Add', 'Remove') {
        if ($script:operations[$operation] -ne $Adds) { throw "$($Name): unexpected $operation operation" }
    }
    $remaining = if ($Trust -eq 1 -and $Adds -eq 0) { 1 } else { 0 }
    if ($script:fakeStore.Certificates.Count -ne $remaining) { throw "$($Name): trust cleanup failed" }
    Write-Host "PASS $Name"
}

try {
    New-Item -ItemType Directory -Path "$temporary/signed" -Force | Out-Null
    Set-Content -LiteralPath "$temporary/ZeroConverter_0.2.5_x64-setup.exe" -Value 'synthetic unsigned fixture'
    Invoke-Case 'local PC rejected before trust' { $env:GITHUB_ACTIONS = '' } 'disposable GitHub-hosted'
    Invoke-Case 'persistent runner rejected before trust' { $env:RUNNER_ENVIRONMENT = 'self-hosted' } 'disposable GitHub-hosted'
    Invoke-Case 'non-main branch rejected' { $env:GITHUB_REF = 'refs/heads/feature' } 'main branch'
    Invoke-Case 'non-admin runner rejected before trust' { $script:isAdministrator = $false } 'requires administrator privileges'
    Invoke-Case 'malformed pin rejected' { $script:arguments.ExpectedCertificateSha256 = 'bad' } '64 hexadecimal'
    Invoke-Case 'different version filename rejected' {
        Rename-Item -LiteralPath "$temporary/signed/ZeroConverter_0.2.5_x64-setup.exe" -NewName 'ZeroConverter_0.2.4_x64-setup.exe'
    } 'exactly the installer filename'
    Invoke-Case 'extra output rejected' { Set-Content -LiteralPath "$temporary/signed/extra.txt" -Value 'extra' } 'exactly the installer filename'
    Invoke-Case 'missing signer rejected' { $script:before.SignerCertificate = $null } 'no embedded Authenticode'
    Invoke-Case 'wrong certificate rejected before trust' { $script:arguments.ExpectedCertificateSha256 = '0' * 64 } 'pinned SHA-256'
    Invoke-Case 'tampered signature rejected before trust' { $script:before.Status = 'HashMismatch' } 'failed before trust'
    Invoke-Case 'invalid signature still fails after trust and cleans up' { $script:after.Status = 'HashMismatch' } 'failed after temporary trust' 1
    Invoke-Case 'missing timestamp rejected and cleans up' { $script:after.TimeStamperCertificate = $null } 'no Authenticode timestamp' 1
    Invoke-Case 'pinned valid signature passes and cleans up' {} '' 1
    Invoke-Case 'unknown trust status rechecked after trust' { $script:before.Status = 'UnknownError' } '' 1
    Invoke-Case 'preexisting certificate is preserved' { [void]$script:fakeStore.Certificates.Add($certificate) } '' 1 0
    Write-Host 'All SignPath verifier regression checks passed (mocked trust store only).'
}
finally {
    foreach ($name in $environmentNames) { [Environment]::SetEnvironmentVariable($name, $savedEnvironment[$name], 'Process') }
    $certificate.Dispose()
    $rsa.Dispose()
    if (Test-Path -LiteralPath $temporary) { Remove-Item -LiteralPath $temporary -Recurse -Force }
}
