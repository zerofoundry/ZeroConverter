#Requires -Version 7.2
param(
    [string]$SignedDirectory,
    [string]$UnsignedInstaller,
    [string]$ExpectedCertificateSha256
)

Set-StrictMode -Version Latest
$ErrorActionPreference = 'Stop'

function New-SignPathTestRootStore {
    # CurrentUser Root can open a Windows trust dialog and block a headless job.
    # This machine store is used only after the disposable-hosted-runner guard below.
    [System.Security.Cryptography.X509Certificates.X509Store]::new('Root', 'LocalMachine')
}

function Test-SignPathTestAdministrator {
    $identity = [Security.Principal.WindowsIdentity]::GetCurrent()
    try {
        $principal = [Security.Principal.WindowsPrincipal]::new($identity)
        $principal.IsInRole([Security.Principal.WindowsBuiltInRole]::Administrator)
    }
    finally { $identity.Dispose() }
}

function Invoke-SignPathTestVerification {
    param(
        [Parameter(Mandatory)][string]$SignedDirectory,
        [Parameter(Mandatory)][string]$UnsignedInstaller,
        [Parameter(Mandatory)][string]$ExpectedCertificateSha256
    )

    # The test root must never be installed on a developer's PC or persistent runner.
    if (!$IsWindows -or $env:GITHUB_ACTIONS -ne 'true' -or
        $env:RUNNER_ENVIRONMENT -ne 'github-hosted' -or $env:RUNNER_OS -ne 'Windows' -or
        $env:GITHUB_REPOSITORY -ne 'zerofoundry/ZeroConverter' -or $env:GITHUB_REF -ne 'refs/heads/main') {
        throw 'Test-certificate verification requires the main branch on a disposable GitHub-hosted Windows runner.'
    }
    if (!(Test-SignPathTestAdministrator)) {
        throw 'Temporary LocalMachine trust requires administrator privileges on the disposable hosted runner.'
    }
    if ($ExpectedCertificateSha256 -notmatch '\A[0-9A-Fa-f]{64}\z') {
        throw 'Expected certificate SHA-256 must contain exactly 64 hexadecimal characters.'
    }
    if (!(Test-Path -LiteralPath $UnsignedInstaller -PathType Leaf)) {
        throw 'Unsigned installer is missing.'
    }
    $files = @(Get-ChildItem -LiteralPath $SignedDirectory -Recurse -File -Force)
    if ($files.Count -ne 1 -or $files[0].Name -cne [IO.Path]::GetFileName($UnsignedInstaller)) {
        throw 'Signed output must contain exactly the installer filename that was submitted.'
    }

    Write-Host 'Reading the embedded Authenticode signature before temporary trust.'
    $signature = Get-AuthenticodeSignature -LiteralPath $files[0].FullName
    Write-Host "Initial signature status: $($signature.Status)"
    if (!$signature.SignerCertificate -or $signature.SignatureType -ne 'Authenticode') {
        throw 'Installer has no embedded Authenticode signer certificate.'
    }
    $certificate = $signature.SignerCertificate
    $fingerprint = $certificate.GetCertHashString([Security.Cryptography.HashAlgorithmName]::SHA256)
    if ($fingerprint -ne $ExpectedCertificateSha256) {
        throw 'Signer certificate does not match the pinned SHA-256 fingerprint.'
    }
    # An untrusted self-signed certificate can report NotTrusted or UnknownError.
    # HashMismatch and all other failures must stop before changing the trust store.
    if ($signature.Status -notin 'Valid', 'NotTrusted', 'UnknownError') {
        throw "Installer signature failed before trust: $($signature.Status)"
    }

    Write-Host "Matched pinned test certificate SHA-256: $fingerprint"
    $store = New-SignPathTestRootStore
    $added = $false
    try {
        Write-Host 'Opening LocalMachine Root on the disposable GitHub-hosted runner.'
        $store.Open([Security.Cryptography.X509Certificates.OpenFlags]::ReadWrite)
        $existing = $store.Certificates.Find(
            [Security.Cryptography.X509Certificates.X509FindType]::FindByThumbprint,
            $certificate.Thumbprint, $false)
        if ($existing.Count -eq 0) {
            Write-Host 'Adding only the pinned test certificate for temporary verification.'
            $added = $true
            $store.Add($certificate)
            Write-Host 'Temporary test certificate added.'
        }
        Write-Host 'Checking Authenticode integrity after temporary trust.'
        $verified = Get-AuthenticodeSignature -LiteralPath $files[0].FullName
        Write-Host "Verified signature status: $($verified.Status)"
        if ($verified.Status -ne 'Valid') {
            throw "Installer signature failed after temporary trust: $($verified.Status)"
        }
        if (!$verified.SignerCertificate -or $verified.SignatureType -ne 'Authenticode' -or
            $verified.SignerCertificate.GetCertHashString([Security.Cryptography.HashAlgorithmName]::SHA256) -ne $ExpectedCertificateSha256) {
            throw 'Verified installer signer does not match the pinned certificate.'
        }
        if (!$verified.TimeStamperCertificate) {
            throw 'Signed installer has no Authenticode timestamp.'
        }
        Write-Host "Timestamp signer: $($verified.TimeStamperCertificate.Subject)"
    }
    finally {
        try {
            if ($added) {
                Write-Host 'Removing the temporary test certificate.'
                $store.Remove($certificate)
                Write-Host 'Temporary test certificate removed.'
            }
        }
        finally {
            $store.Close()
            Write-Host 'Temporary trust store closed.'
        }
    }

    Write-Host "Verified test signer: $($certificate.Subject)"
    Write-Host "Signed installer SHA-256: $((Get-FileHash -LiteralPath $files[0].FullName -Algorithm SHA256).Hash)"
}

if ($MyInvocation.InvocationName -ne '.') {
    Invoke-SignPathTestVerification -SignedDirectory $SignedDirectory -UnsignedInstaller $UnsignedInstaller -ExpectedCertificateSha256 $ExpectedCertificateSha256
}
