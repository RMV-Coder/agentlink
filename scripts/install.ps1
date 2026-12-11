# agentlink installer for Windows.
#
#   irm https://github.com/RMV-Coder/agentlink/releases/latest/download/install.ps1 | iex
#
# Downloads the release archive for this machine, checks its SHA-256, puts
# agentlink.exe in %USERPROFILE%\.agentlink\bin and adds that folder to your
# user PATH. It does not register agentlink with Claude Code or Codex: run
# `agentlink install` afterwards for that.
#
# Options (as environment variables, so they work through `| iex`):
#   AGENTLINK_VERSION      a tag such as v0.1.0 (default: the latest release)
#   AGENTLINK_INSTALL_DIR  where to put agentlink.exe
#   AGENTLINK_NO_MODIFY_PATH=1  leave PATH alone

$ErrorActionPreference = 'Stop'
$ProgressPreference = 'SilentlyContinue'
[Net.ServicePointManager]::SecurityProtocol = [Net.SecurityProtocolType]::Tls12

$repo = 'RMV-Coder/agentlink'

function Get-AgentlinkTarget {
    $arch = $env:PROCESSOR_ARCHITEW6432
    if (-not $arch) { $arch = $env:PROCESSOR_ARCHITECTURE }
    if ($arch -eq 'AMD64') { return 'x86_64-pc-windows-msvc' }
    # Windows on ARM runs x64 binaries through emulation.
    if ($arch -eq 'ARM64') { return 'x86_64-pc-windows-msvc' }
    throw "agentlink has no Windows build for $arch."
}

function Get-AgentlinkVersion {
    if ($env:AGENTLINK_VERSION) { return $env:AGENTLINK_VERSION }
    $release = Invoke-RestMethod -Uri "https://api.github.com/repos/$repo/releases/latest" -Headers @{ 'User-Agent' = 'agentlink-installer' }
    return $release.tag_name
}

function Install-Agentlink {
    $target = Get-AgentlinkTarget
    $version = Get-AgentlinkVersion
    $dir = $env:AGENTLINK_INSTALL_DIR
    # Not under AppData: a packaged app (the Claude desktop app) redirects
    # AppData writes of whatever it starts, agentlink's own included.
    if (-not $dir) { $dir = Join-Path $env:USERPROFILE '.agentlink\bin' }

    $name = "agentlink-$version-$target"
    $base = "https://github.com/$repo/releases/download/$version"
    $tmp = Join-Path ([IO.Path]::GetTempPath()) ("agentlink-install-" + [Guid]::NewGuid().ToString('N'))
    New-Item -ItemType Directory -Path $tmp | Out-Null
    try {
        Write-Host "Downloading agentlink $version ($target)..."
        $zip = Join-Path $tmp "$name.zip"
        Invoke-WebRequest -Uri "$base/$name.zip" -OutFile $zip -UseBasicParsing
        $sumFile = Join-Path $tmp "$name.zip.sha256"
        Invoke-WebRequest -Uri "$base/$name.zip.sha256" -OutFile $sumFile -UseBasicParsing

        $expected = ((Get-Content $sumFile -Raw).Trim() -split '\s+')[0].ToLowerInvariant()
        $actual = (Get-FileHash -Algorithm SHA256 -Path $zip).Hash.ToLowerInvariant()
        if ($expected -ne $actual) {
            throw "Checksum mismatch for $name.zip (expected $expected, got $actual). Nothing was installed."
        }

        Expand-Archive -Path $zip -DestinationPath $tmp -Force
        $exe = Join-Path $tmp "$name\agentlink.exe"
        if (-not (Test-Path $exe)) { throw "The archive has no agentlink.exe." }

        New-Item -ItemType Directory -Path $dir -Force | Out-Null
        $dest = Join-Path $dir 'agentlink.exe'
        try {
            Copy-Item -Path $exe -Destination $dest -Force
        } catch {
            # A running exe can't be overwritten on Windows, but it can be
            # renamed. The broker keeps running the old copy until it restarts.
            try {
                $old = Join-Path $dir 'agentlink.old.exe'
                Remove-Item -Path $old -Force -ErrorAction SilentlyContinue
                Rename-Item -Path $dest -NewName 'agentlink.old.exe'
                Copy-Item -Path $exe -Destination $dest -Force
                Write-Host 'agentlink was running; the old copy is agentlink.old.exe. Restart the broker to use the new one.'
            } catch {
                throw "Couldn't replace $dest. Stop agentlink (the broker or a chat page) and run the installer again."
            }
        }
        Write-Host "Installed $dest"
    } finally {
        Remove-Item -Recurse -Force $tmp -ErrorAction SilentlyContinue
    }

    if ($env:AGENTLINK_NO_MODIFY_PATH -ne '1') {
        $userPath = [Environment]::GetEnvironmentVariable('Path', 'User')
        $parts = @()
        if ($userPath) { $parts = $userPath -split ';' | Where-Object { $_ } }
        if ($parts -notcontains $dir) {
            [Environment]::SetEnvironmentVariable('Path', (($parts + $dir) -join ';'), 'User')
            Write-Host "Added $dir to your user PATH. Open a new terminal to use it."
        }
        if (($env:Path -split ';') -notcontains $dir) { $env:Path = "$env:Path;$dir" }
    }

    $first = Get-Command agentlink -ErrorAction SilentlyContinue | Select-Object -First 1
    if ($first -and ($first.Source -ne (Join-Path $dir 'agentlink.exe'))) {
        Write-Warning "Another agentlink comes first on PATH: $($first.Source). Remove it, or run the one in $dir."
    }

    Write-Host ''
    Write-Host 'Next: register agentlink with Claude Code and Codex:'
    Write-Host '  agentlink install'
    Write-Host '  agentlink doctor'
}

Install-Agentlink
