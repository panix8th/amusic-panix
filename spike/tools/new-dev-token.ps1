<#
.SYNOPSIS
    Creates the Apple Music developer token (an ES256-signed JWT) for the
    Tempo Phase 0 spikes.

.DESCRIPTION
    Signs the token locally with your MusicKit private key (.p8). Nothing is
    sent anywhere. The token is written outside the repository, by default to
    %APPDATA%\TempoSpike\developer-token.jwt, where every spike looks for it.

        Header : {"alg":"ES256","kid":"<KeyId>"}
        Payload: {"iss":"<TeamId>","iat":<now>,"exp":<now + Days>}
                 plus "origin":[...] only if you pass -Origin

    Apple allows at most 15777000 seconds (about 182 days) between iat and exp.
    Leave -Origin out: with an origin claim, every API request must send a
    matching Origin header.

    Never commit the .p8 file or the token. Works in Windows PowerShell 5.1
    and PowerShell 7.

.EXAMPLE
    .\new-dev-token.ps1 -KeyPath C:\Keys\AuthKey_ABC123DEFG.p8 -KeyId ABC123DEFG -TeamId 1A2B3C4D5E
#>
[CmdletBinding()]
param(
    # The AuthKey_XXXXXXXXXX.p8 file downloaded from the Apple Developer site.
    [Parameter(Mandatory = $true)] [string] $KeyPath,
    # Key ID shown next to the key (10 characters).
    [Parameter(Mandatory = $true)] [ValidatePattern('^[A-Z0-9]{10}$')] [string] $KeyId,
    # Team ID from the Membership page (10 characters).
    [Parameter(Mandatory = $true)] [ValidatePattern('^[A-Z0-9]{10}$')] [string] $TeamId,
    # Lifetime in days (1 to 182).
    [ValidateRange(1, 182)] [int] $Days = 180,
    # Optional origin claim, e.g. https://engine.tempo.example (not recommended).
    [string[]] $Origin,
    [string] $OutFile
)

$ErrorActionPreference = 'Stop'
Set-StrictMode -Version 3

if (-not $OutFile) {
    if (-not $env:APPDATA) { throw 'APPDATA is not set: pass -OutFile' }
    $OutFile = Join-Path $env:APPDATA 'TempoSpike\developer-token.jwt'
}

function ConvertTo-Base64Url([byte[]] $Bytes) {
    [Convert]::ToBase64String($Bytes).TrimEnd('=').Replace('+', '-').Replace('/', '_')
}

# Minimal DER reader: tag, content start, content length.
function Read-DerNode([byte[]] $Der, [int] $Offset) {
    $tag = $Der[$Offset]
    $len = [int] $Der[$Offset + 1]
    $start = $Offset + 2
    if ($len -band 0x80) {
        $count = $len -band 0x7F
        $len = 0
        for ($k = 0; $k -lt $count; $k++) { $len = ($len -shl 8) -bor $Der[$start + $k] }
        $start += $count
    }
    [pscustomobject]@{ Tag = $tag; Start = $start; Length = $len; End = $start + $len }
}

function Get-Bytes([byte[]] $Der, [int] $Start, [int] $Length) {
    $out = New-Object byte[] $Length
    [Array]::Copy($Der, $Start, $out, 0, $Length)
    , $out
}

# Left-pad (or strip a sign byte) to exactly 32 bytes.
function ConvertTo-Fixed32([byte[]] $Bytes) {
    if ($Bytes.Length -eq 32) { return , $Bytes }
    if ($Bytes.Length -gt 32) { return , (Get-Bytes $Bytes ($Bytes.Length - 32) 32) }
    $out = New-Object byte[] 32
    [Array]::Copy($Bytes, 0, $out, 32 - $Bytes.Length, $Bytes.Length)
    , $out
}

# --- Read the PKCS#8 key: PrivateKeyInfo { version, algorithm, OCTET STRING { ECPrivateKey } }
$pem = Get-Content -Raw -LiteralPath $KeyPath
if ($pem -notmatch '-----BEGIN PRIVATE KEY-----([\s\S]+?)-----END PRIVATE KEY-----') {
    throw "$KeyPath is not a PKCS#8 PEM private key (expected Apple's AuthKey_XXXXXXXXXX.p8)."
}
[byte[]] $der = [Convert]::FromBase64String(($Matches[1] -replace '\s', ''))
$outer = Read-DerNode $der 0
$version = Read-DerNode $der $outer.Start
$algorithm = Read-DerNode $der $version.End
$algorithmHex = [BitConverter]::ToString((Get-Bytes $der $algorithm.Start $algorithm.Length))
# OID 1.2.840.10045.3.1.7 = P-256 (prime256v1)
if ($algorithmHex -notmatch '06-08-2A-86-48-CE-3D-03-01-07') { throw 'The key is not an EC P-256 key; MusicKit keys are.' }
$privateKey = Read-DerNode $der $algorithm.End
if ($privateKey.Tag -ne 0x04) { throw 'Unexpected PKCS#8 layout (no private key octet string).' }
$ecKey = Read-DerNode $der $privateKey.Start           # ECPrivateKey SEQUENCE
$ecVersion = Read-DerNode $der $ecKey.Start
$d = Read-DerNode $der $ecVersion.End                   # OCTET STRING: private scalar
$dBytes = ConvertTo-Fixed32 (Get-Bytes $der $d.Start $d.Length)
$x = $null; $y = $null
$pos = $d.End
while ($pos -lt $ecKey.End) {
    $node = Read-DerNode $der $pos
    if ($node.Tag -eq 0xA1) {                           # [1] publicKey BIT STRING
        $bits = Read-DerNode $der $node.Start
        # unused-bits byte, then 0x04 || X || Y
        if ($der[$bits.Start + 1] -ne 0x04 -or $bits.Length -ne 66) { throw 'Unexpected public key encoding in the .p8 file.' }
        $x = Get-Bytes $der ($bits.Start + 2) 32
        $y = Get-Bytes $der ($bits.Start + 34) 32
    }
    $pos = $node.End
}
if ($null -eq $x) { throw 'The .p8 file has no public key part; re-download the key from Apple.' }

$parameters = New-Object Security.Cryptography.ECParameters
$parameters.Curve = [Security.Cryptography.ECCurve+NamedCurves]::nistP256
$parameters.D = $dBytes
$point = New-Object Security.Cryptography.ECPoint
$point.X = $x
$point.Y = $y
$parameters.Q = $point
$ecdsa = [Security.Cryptography.ECDsa]::Create($parameters)

# --- Build and sign the token
$now = [DateTimeOffset]::UtcNow.ToUnixTimeSeconds()
$exp = $now + [int64] $Days * 86400
$header = [ordered]@{ alg = 'ES256'; kid = $KeyId }
$payload = [ordered]@{ iss = $TeamId; iat = $now; exp = $exp }
if ($Origin) { $payload['origin'] = @($Origin) }
$utf8 = New-Object Text.UTF8Encoding $false
$signingInput = (ConvertTo-Base64Url $utf8.GetBytes(($header | ConvertTo-Json -Compress))) + '.' +
                (ConvertTo-Base64Url $utf8.GetBytes(($payload | ConvertTo-Json -Compress)))
[byte[]] $data = [Text.Encoding]::ASCII.GetBytes($signingInput)
$sha256 = [Security.Cryptography.HashAlgorithmName]::SHA256
# .NET returns the IEEE P1363 form (r || s, 64 bytes), which is what JWS ES256 uses.
[byte[]] $signature = $ecdsa.SignData($data, $sha256)
if ($signature.Length -ne 64) { throw "Unexpected signature length $($signature.Length)." }
if (-not $ecdsa.VerifyData($data, $signature, $sha256)) {
    throw 'Self-check failed: the public key in the .p8 file does not match its private key.'
}
$jwt = $signingInput + '.' + (ConvertTo-Base64Url $signature)

$dir = Split-Path -Parent $OutFile
if ($dir) { New-Item -ItemType Directory -Force -Path $dir | Out-Null }
[IO.File]::WriteAllText($OutFile, $jwt, [Text.Encoding]::ASCII)

$expires = [DateTimeOffset]::FromUnixTimeSeconds($exp).ToLocalTime().ToString('yyyy-MM-dd HH:mm')
Write-Host "Developer token written to $OutFile"
Write-Host "  Key ID $KeyId, Team ID $TeamId, valid $Days days (until $expires)$(if ($Origin) { ", origin $($Origin -join ', ')" })"
Write-Host '  The spikes warn 14 days before it expires. Never commit the token or the .p8 file.'
