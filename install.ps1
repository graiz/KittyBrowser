# Install kb on Windows: downloads the latest release for this machine.
#
#   irm https://raw.githubusercontent.com/graiz/kittybrowser/main/install.ps1 | iex
#
# KB_INSTALL_DIR picks where kb goes (default %LOCALAPPDATA%\Programs\kb),
# and the folder is added to the user's PATH. When there is no release for
# this machine, it says how to build from source instead.
#
# Everything is in a function, called on the last line, so a download cut
# short runs nothing.

function Install-Kb {
    $ErrorActionPreference = 'Stop'
    $ProgressPreference = 'SilentlyContinue' # the progress bar slows Invoke-WebRequest down a lot

    function Say($message) { Write-Host "kb install: $message" }
    function Fail($message) {
        Write-Host "kb install: $message" -ForegroundColor Red
        throw "kb install failed"
    }

    $repo = if ($env:KB_REPO) { $env:KB_REPO } else { 'graiz/kittybrowser' }
    $dir = if ($env:KB_INSTALL_DIR) { $env:KB_INSTALL_DIR } else { Join-Path $env:LOCALAPPDATA 'Programs\kb' }

    # PROCESSOR_ARCHITEW6432 is set when an x64 machine runs a 32-bit shell.
    $machine = if ($env:PROCESSOR_ARCHITEW6432) { $env:PROCESSOR_ARCHITEW6432 } else { $env:PROCESSOR_ARCHITECTURE }
    switch ($machine) {
        'AMD64' { $arch = 'x86_64' }
        'ARM64' { $arch = 'aarch64' }
        default { Fail "no build for $machine" }
    }
    $target = "$arch-pc-windows-msvc"
    $url = "https://github.com/$repo/releases/latest/download/kb-$target.zip"

    $tmp = Join-Path ([IO.Path]::GetTempPath()) ("kb-install-" + [guid]::NewGuid())
    New-Item -ItemType Directory -Path $tmp | Out-Null
    try {
        $zip = Join-Path $tmp 'kb.zip'
        try {
            Invoke-WebRequest -Uri $url -OutFile $zip -UseBasicParsing
        } catch {
            $code = $_.Exception.Response.StatusCode.value__
            if ($code -eq 404) {
                Fail ("no release for $target yet. Build it from source instead: install Rust from https://rustup.rs " +
                      "and the Visual Studio C++ build tools, then run: cargo install --git https://github.com/$repo")
            }
            Fail "couldn't download ${url}: $($_.Exception.Message)"
        }

        # The sum comes from the same release, so this catches a damaged
        # download, not a tampered release.
        $sum = Join-Path $tmp 'kb.zip.sha256'
        try {
            Invoke-WebRequest -Uri "$url.sha256" -OutFile $sum -UseBasicParsing
        } catch {
            Fail "couldn't download the checksum; try again"
        }
        $want = ((Get-Content $sum -Raw).Trim() -split '\s+')[0].ToLowerInvariant()
        $got = (Get-FileHash $zip -Algorithm SHA256).Hash.ToLowerInvariant()
        if ($want -ne $got) { Fail "the download's checksum doesn't match; try again" }

        Expand-Archive -Path $zip -DestinationPath $tmp -Force
        New-Item -ItemType Directory -Path $dir -Force | Out-Null
        try {
            Copy-Item (Join-Path $tmp "kb-$target\kb.exe") (Join-Path $dir 'kb.exe') -Force
        } catch {
            Fail "couldn't replace $dir\kb.exe; quit any kb that is running (Ctrl+Q) and run this again"
        }
        Say "installed $dir\kb.exe"
    } finally {
        Remove-Item -Recurse -Force $tmp -ErrorAction SilentlyContinue
    }

    # Add the folder to the user's PATH, for new terminals and this one.
    $userPath = [Environment]::GetEnvironmentVariable('Path', 'User')
    $parts = if ($userPath) { $userPath -split ';' | Where-Object { $_ } } else { @() }
    if ($parts -notcontains $dir) {
        [Environment]::SetEnvironmentVariable('Path', (($parts + $dir) -join ';'), 'User')
        Say "added $dir to your PATH; terminals opened from now on will find kb"
    }
    if (($env:Path -split ';') -notcontains $dir) { $env:Path = "$env:Path;$dir" }

    $found = (Get-Command kb -ErrorAction SilentlyContinue | Select-Object -First 1).Source
    if ($found -and $found -ne (Join-Path $dir 'kb.exe')) {
        Say "another kb at $found comes first on your PATH; remove it, or run $dir\kb.exe"
    }
    Say "now run: kb doctor"
}

Install-Kb
