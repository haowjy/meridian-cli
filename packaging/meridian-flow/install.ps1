$ErrorActionPreference = 'Stop'

$Repo = if ($env:MERIDIAN_FLOW_REPO) { $env:MERIDIAN_FLOW_REPO } else { 'haowjy/meridian-cli' }
$Version = if ($env:MERIDIAN_FLOW_VERSION) { $env:MERIDIAN_FLOW_VERSION } else { 'latest' }
$InstallDir = if ($env:MERIDIAN_FLOW_INSTALL_DIR) {
    $env:MERIDIAN_FLOW_INSTALL_DIR
} else {
    Join-Path $env:LOCALAPPDATA 'meridian-flow\bin'
}

$Arch = [System.Runtime.InteropServices.RuntimeInformation]::OSArchitecture
if ($Arch -ne [System.Runtime.InteropServices.Architecture]::X64) {
    throw "Unsupported Windows architecture: $Arch (only x86_64 is currently supported)."
}

$Archive = 'meridian-flow-x86_64-pc-windows-msvc.zip'
if ($Version -eq 'latest') {
    $Releases = Invoke-RestMethod `
        -Uri "https://api.github.com/repos/$Repo/releases?per_page=100" `
        -Headers @{ Accept = 'application/vnd.github+json'; 'User-Agent' = 'meridian-flow-installer' }
    $Release = $Releases | Where-Object {
        -not $_.draft -and -not $_.prerelease -and $_.tag_name -like 'meridian-flow-v*'
    } | Select-Object -First 1
    if (-not $Release) {
        throw "Could not find any meridian-flow-v* release in $Repo."
    }
    $Tag = $Release.tag_name
} else {
    if ($Version.StartsWith('meridian-flow-v')) {
        $Tag = $Version
    } elseif ($Version.StartsWith('v')) {
        $Tag = "meridian-flow-$Version"
    } else {
        $Tag = "meridian-flow-v$Version"
    }
}
$BaseUrl = "https://github.com/$Repo/releases/download/$Tag"

$TmpDir = Join-Path ([System.IO.Path]::GetTempPath()) ("meridian-flow-install-" + [System.Guid]::NewGuid().ToString('N'))
New-Item -ItemType Directory -Path $TmpDir -Force | Out-Null

try {
    $ArchivePath = Join-Path $TmpDir $Archive
    $SumsPath = Join-Path $TmpDir 'SHA256SUMS'

    Write-Host "Downloading $Archive from $BaseUrl..."
    Invoke-WebRequest -Uri "$BaseUrl/$Archive" -OutFile $ArchivePath
    Invoke-WebRequest -Uri "$BaseUrl/SHA256SUMS" -OutFile $SumsPath

    $ExpectedSha = $null
    foreach ($Line in Get-Content -Path $SumsPath) {
        if ($Line -match '^\s*([0-9a-fA-F]{64})\s+\*?(.+?)\s*$') {
            if ($Matches[2] -eq $Archive) {
                $ExpectedSha = $Matches[1].ToLowerInvariant()
                break
            }
        }
    }
    if (-not $ExpectedSha) {
        throw "SHA256SUMS does not contain an entry for $Archive"
    }

    $ActualSha = (Get-FileHash -Path $ArchivePath -Algorithm SHA256).Hash.ToLowerInvariant()
    if ($ActualSha -ne $ExpectedSha) {
        throw "SHA256 mismatch for $Archive`n  expected: $ExpectedSha`n  actual:   $ActualSha"
    }

    $ExtractDir = Join-Path $TmpDir 'extract'
    Expand-Archive -Path $ArchivePath -DestinationPath $ExtractDir -Force

    New-Item -ItemType Directory -Path $InstallDir -Force | Out-Null
    foreach ($Bin in @('meridian-flow.exe', 'meridian-hold.exe')) {
        $Src = Join-Path $ExtractDir $Bin
        if (-not (Test-Path -Path $Src -PathType Leaf)) {
            throw "Archive is missing expected binary $Bin"
        }
        $Dest = Join-Path $InstallDir $Bin
        if (Test-Path -Path $Dest -PathType Leaf) {
            $OldDest = [System.IO.Path]::ChangeExtension($Dest, '.old.exe')
            Remove-Item -Path $OldDest -Force -ErrorAction SilentlyContinue
            Move-Item -Path $Dest -Destination $OldDest -Force
        }
        Copy-Item -Path $Src -Destination $Dest -Force
    }

    $UserPath = [Environment]::GetEnvironmentVariable('Path', 'User')
    $PathEntries = if ($UserPath) { $UserPath -split ';' | Where-Object { $_ -ne '' } } else { @() }
    if ($PathEntries -notcontains $InstallDir) {
        $NewPath = (@($PathEntries) + $InstallDir) -join ';'
        [Environment]::SetEnvironmentVariable('Path', $NewPath, 'User')
        $env:Path = "$InstallDir;$env:Path"
        Write-Host "Added $InstallDir to your user PATH."
    }

    Write-Host "Installed meridian-flow.exe and meridian-hold.exe to $InstallDir"
    Write-Host ''
    Write-Host 'Next steps:'
    Write-Host '  1. Sign in:                  meridian-flow login'
    Write-Host '  2. Start background daemon:  meridian-flow service install'
} finally {
    if (Test-Path -Path $TmpDir) {
        Remove-Item -Path $TmpDir -Recurse -Force
    }
}
