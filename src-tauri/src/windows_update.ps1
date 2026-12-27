$ErrorActionPreference = 'Stop'
$stage = $env:QDL_UPDATE_STAGE
$installer = $env:QDL_UPDATE_SETUP
$app = $env:QDL_UPDATE_APP
$previousPid = [int]$env:QDL_UPDATE_PARENT
$kind = $env:QDL_UPDATE_KIND
$portable = $kind -eq 'portable'
$isMsi = $kind -eq 'msi'
$cleanupSource = $env:QDL_UPDATE_CLEANUP_SOURCE
if ((Split-Path $installer) -ne $stage -or (Split-Path $stage -Leaf) -notlike 'qdl-update-*') {
    exit 1
}
if ($portable -and (Split-Path $stage) -ne (Split-Path $app)) { exit 1 }

$backup = Join-Path $stage 'previous.exe'
$replaced = $false
$keepStage = $false
$closed = $false
$started = $null

function Test-DirWritable([string]$dirPath) {
    try {
        $probe = Join-Path $dirPath (".qdl-write-probe-" + [Guid]::NewGuid().ToString("N"))
        [IO.File]::WriteAllText($probe, "ok")
        Remove-Item -LiteralPath $probe -Force -ErrorAction SilentlyContinue
        return $true
    } catch {
        return $false
    }
}

function Move-WithRetry([string]$src, [string]$dst) {
    for ($i = 0; $i -lt 16; $i++) {
        try {
            Move-Item -LiteralPath $src -Destination $dst -Force
            return $true
        } catch {
            Start-Sleep -Milliseconds 250
        }
    }
    return $false
}

function Resolve-LaunchExe([string]$preferred, [string]$dirPath) {
    if (Test-Path -LiteralPath $preferred -PathType Leaf) { return $preferred }
    foreach ($candidate in @('QuarkDriveLite.exe', 'quark-drive-lite-tauri.exe', 'quark-mini.exe')) {
        $p = Join-Path $dirPath $candidate
        if (Test-Path -LiteralPath $p -PathType Leaf) { return $p }
    }
    return $preferred
}

try {
    $previous = Get-Process -Id $previousPid -ErrorAction SilentlyContinue
    if ($previous -and !$previous.WaitForExit(40000)) {
        throw 'The previous application has not closed.'
    }
    Start-Sleep -Milliseconds 400
    $closed = $true
    $installDirectory = Split-Path $app

    if ($portable) {
        Add-Type -AssemblyName System.IO.Compression.FileSystem
        $archive = [IO.Compression.ZipFile]::OpenRead($installer)
        $next = Join-Path $stage 'next.exe'
        try {
            # The release contains one app executable and an optional readme.
            # Write to the fixed staging path, independent of the ZIP entry's path.
            $entries = @($archive.Entries | Where-Object { $_.FullName -match '^(?:[^/\\]+/)?[^/\\]+\.exe$' })
            if ($entries.Count -ne 1 -or $entries[0].Length -lt 1 -or $entries[0].Length -gt 512MB) {
                throw 'Invalid portable release archive.'
            }
            [IO.Compression.ZipFileExtensions]::ExtractToFile($entries[0], $next)
        } finally {
            $archive.Dispose()
        }
        if (-not (Move-WithRetry $app $backup)) { throw 'Could not back up previous executable.' }
        if (-not (Move-WithRetry $next $app)) { throw 'Could not place new executable.' }
        $replaced = $true
    } elseif ($isMsi) {
        $msiArgs = "/i `"$installer`" /qn /norestart"
        $needsElevation = -not (Test-DirWritable $installDirectory)
        if ($needsElevation) {
            $setup = Start-Process -FilePath 'msiexec.exe' -ArgumentList $msiArgs -Verb RunAs -Wait -PassThru
        } else {
            $setup = Start-Process -FilePath 'msiexec.exe' -ArgumentList $msiArgs -WindowStyle Hidden -Wait -PassThru
        }
        if ($setup.ExitCode -ne 0 -and $setup.ExitCode -ne 3010) {
            throw "MSI installer exited with $($setup.ExitCode)."
        }
    } else {
        # NSIS requires /D= to be the last, unquoted parameter.
        $nsisArgs = "/S /D=$installDirectory"
        $needsElevation = -not (Test-DirWritable $installDirectory)
        if ($needsElevation) {
            $setup = Start-Process -FilePath $installer -ArgumentList $nsisArgs -Verb RunAs -Wait -PassThru
        } else {
            $setup = Start-Process -FilePath $installer -ArgumentList $nsisArgs -WindowStyle Hidden -Wait -PassThru
        }
        if ($setup.ExitCode -ne 0) { throw "The installer exited with $($setup.ExitCode)." }
    }

    $launchExe = Resolve-LaunchExe $app $installDirectory
    $env:QDL_REPLACEMENT_STAGE = $stage
    try {
        $started = Start-Process -FilePath $launchExe -WorkingDirectory (Split-Path $launchExe) -PassThru
    } finally {
        Remove-Item Env:QDL_REPLACEMENT_STAGE -ErrorAction SilentlyContinue
    }
    $ready = Join-Path $stage 'ready'
    for ($attempt = 0; $attempt -lt 45; $attempt++) {
        if ($started.HasExited) { break }
        if (Test-Path -LiteralPath $ready -PathType Leaf) {
            $readyPid = ''
            try { $readyPid = [IO.File]::ReadAllText($ready).Trim() } catch { $readyPid = '' }
            if ($readyPid -eq [string]$started.Id) {
                Start-Sleep -Seconds 1
                if (!$started.HasExited) {
                    if ($cleanupSource -and (Test-Path -LiteralPath $cleanupSource -PathType Leaf)) {
                        try {
                            $item = Get-Item -LiteralPath $cleanupSource -Force
                            if (($item.Attributes -band [IO.FileAttributes]::ReparsePoint) -eq 0) {
                                Remove-Item -LiteralPath $cleanupSource -Force -ErrorAction SilentlyContinue
                            }
                        } catch { }
                    }
                    exit 0
                }
                break
            }
        }
        Start-Sleep -Seconds 1
    }
    throw 'The updated application did not finish starting.'
} catch {
    [Console]::Error.WriteLine($_.Exception.Message)
    $status = 'failed'
    if ($portable -and (Test-Path -LiteralPath $backup -PathType Leaf)) {
        $keepStage = $true
        if ($started -and !$started.HasExited) {
            $started.Kill()
            if (!$started.WaitForExit(5000)) { exit 1 }
        }
        if ($replaced -and (Test-Path -LiteralPath $app -PathType Leaf)) {
            if (-not (Move-WithRetry $app (Join-Path $stage 'failed.exe'))) { exit 1 }
        }
        if (-not (Move-WithRetry $backup $app)) { exit 1 }
        $keepStage = $false
        $status = 'restored'
    } elseif ($started -and !$started.HasExited) {
        $keepStage = $true
    }
    if ($closed) {
        $result = Join-Path $stage 'result'
        try {
            [IO.File]::WriteAllText($result, $status)
            Move-Item -LiteralPath $result -Destination $env:QDL_UPDATE_STATUS -Force
        } catch { }
        $relaunchExe = Resolve-LaunchExe $app (Split-Path $app)
        if ((!$started -or $started.HasExited) -and (Test-Path -LiteralPath $relaunchExe -PathType Leaf)) {
            Start-Process -FilePath $relaunchExe -WorkingDirectory (Split-Path $relaunchExe)
        }
    }
    exit 1
} finally {
    if (!$keepStage) {
        Remove-Item -LiteralPath $stage -Recurse -Force -ErrorAction SilentlyContinue
    }
}
