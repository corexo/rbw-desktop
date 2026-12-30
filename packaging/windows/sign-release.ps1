# Build a signed release separately from the unsigned Windows smoke artifacts.
[CmdletBinding(PositionalBinding = $false)]
param(
    [switch] $Sign,
    [Parameter(Mandatory)] [ValidatePattern('\A[0-9a-fA-F]{40}\z')] [string] $Thumbprint,
    [Parameter(Mandatory)] [uri] $TimestampUrl,
    [Parameter(Mandatory)] [ValidatePattern('\A[0-9]+(\.[0-9]+){3}\z')] [string] $SdkVersion,
    [Parameter(Mandatory)] [string] $NsisZip
)

Set-StrictMode -Version Latest
$ErrorActionPreference = 'Stop'
if (-not $Sign) { throw 'Signing requires explicit -Sign consent.' }
if (-not $TimestampUrl.IsAbsoluteUri -or $TimestampUrl.Scheme -ne 'https' -or
    $TimestampUrl.UserInfo -or $TimestampUrl.Query -or $TimestampUrl.Fragment) {
    throw 'Use an HTTPS RFC 3161 endpoint without credentials, query or fragment.'
}

$sdkRoot = [Environment]::GetFolderPath('ProgramFilesX86')
$signTool = Join-Path $sdkRoot "Windows Kits\10\bin\$SdkVersion\x64\signtool.exe"
if (-not (Test-Path -LiteralPath $signTool -PathType Leaf)) { throw 'Windows SDK SignTool not found.' }
$archive = (Get-Item -LiteralPath $NsisZip).FullName
$target = (Get-Item -LiteralPath (Join-Path $PSScriptRoot '..\..\target')).FullName
$source = Join-Path $target 'packages\Fastwarden'
$output = Join-Path $target 'signed-windows'
if (Test-Path -LiteralPath $output) { throw "Refusing to overwrite $output" }

function Assert-NoLink([string] $Path) {
    if ([IO.File]::GetAttributes($Path) -band [IO.FileAttributes]::ReparsePoint) {
        throw "Refusing linked release input: $Path"
    }
}

function Sign-ReleaseFile([string] $Path) {
    # Without /sm, SignTool uses the current user's store. Never auto-select a signer.
    & $signTool sign /s My /sha1 $Thumbprint /fd SHA256 /tr $TimestampUrl.AbsoluteUri /td SHA256 $Path
    if ($LASTEXITCODE -ne 0) { throw "Signing or timestamping failed: $Path" }
    & $signTool verify /pa /all /tw $Path
    if ($LASTEXITCODE -ne 0) { throw "Authenticode verification failed: $Path" }
    $signature = Get-AuthenticodeSignature -LiteralPath $Path
    if ($signature.Status -ne 'Valid' -or $signature.SignatureType -ne 'Authenticode' -or
        -not $signature.TimeStamperCertificate -or $signature.SignerCertificate.Thumbprint -ne $Thumbprint) {
        throw "Expected an embedded, timestamped signature from the selected certificate: $Path"
    }
}

# Sign private copies. Publish both artifacts together only after all four checks pass.
$browserSource = Join-Path $source 'browser-extension'
Assert-NoLink $target
Assert-NoLink (Join-Path $target 'packages')
Assert-NoLink $source
Assert-NoLink $browserSource
$work = New-Item -ItemType Directory -Path (Join-Path $target ('.signing-' + [guid]::NewGuid()))
try {
    $payload = Join-Path $work.FullName 'Fastwarden'
    $installerDir = Join-Path $work.FullName 'installer'
    $browser = Join-Path $payload 'browser-extension'
    [void] [IO.Directory]::CreateDirectory($browser)
    $executables = 'Fastwarden.exe', 'rbw.exe', 'rbw-agent.exe'
    foreach ($name in $executables + @('LICENSE.txt', 'rbw-ng-LICENSE.txt')) {
        $inputPath = Join-Path $source $name
        Assert-NoLink $inputPath
        [IO.File]::Copy($inputPath, (Join-Path $payload $name))
    }
    foreach ($asset in (Get-ChildItem -LiteralPath $browserSource -File)) {
        Assert-NoLink $asset.FullName
        if ($asset.Extension -notin '.js', '.html', '.png', '.json') {
            throw "Unexpected browser asset: $($asset.Name)"
        }
        [IO.File]::Copy($asset.FullName, (Join-Path $browser $asset.Name))
    }
    foreach ($name in $executables) {
        Sign-ReleaseFile (Join-Path $payload $name)
    }

    # Compare unsigned wrappers of the same signed payload, then sign just once.
    & python.exe -I (Join-Path $PSScriptRoot 'build-installer.py') $payload $installerDir --nsis-zip $archive
    if ($LASTEXITCODE -ne 0) { throw 'Installer packaging or reproducibility check failed.' }
    $installer = Join-Path $installerDir 'Fastwarden-Setup-Windows-x64.exe'
    Sign-ReleaseFile $installer
    $hash = (Get-FileHash -LiteralPath $installer -Algorithm SHA256).Hash.ToLowerInvariant()
    $fileName = [IO.Path]::GetFileName($installer)
    [IO.File]::WriteAllText("$installer.sha256", "$hash  $fileName`n", [Text.Encoding]::ASCII)
    [IO.Directory]::Move($work.FullName, $output)
    Write-Host "Verified signed Windows release: $output"
} finally {
    if (Test-Path -LiteralPath $work.FullName) {
        Remove-Item -LiteralPath $work.FullName -Recurse -Force
    }
}
