$ErrorActionPreference = 'Stop'
$stage = $env:FRAMECORE_UPDATE_STAGE
$target = $env:FRAMECORE_UPDATE_TARGET
$directory = [IO.Path]::GetDirectoryName($target)
$pending = Join-Path $directory ('.framecore-update-' + [Guid]::NewGuid().ToString('N'))
$backup = Join-Path $pending 'previous.exe'
$dependency = $env:FRAMECORE_UPDATE_PRESENTMON
$failure = $env:FRAMECORE_UPDATE_FAILURE
$exited = $false
$replaced = $false
$preserveBackup = $false
try {
    $old = Get-Process -Id ([int]$env:FRAMECORE_UPDATE_PID) -ErrorAction SilentlyContinue
    if ($old -and -not $old.WaitForExit(30000)) {
        throw 'FrameCore is still running'
    }
    $exited = $true
    [IO.Directory]::CreateDirectory($pending) | Out-Null
    $new = Join-Path $pending 'FrameCore.exe'
    [IO.File]::Copy((Join-Path $stage 'FrameCore.exe'), $new)
    $presentMon = Join-Path $directory $dependency
    $downloadedPresentMon = Join-Path $stage $dependency
    if ([IO.File]::Exists($presentMon)) {
        if ((Get-FileHash -LiteralPath $presentMon).Hash -ne (Get-FileHash -LiteralPath $downloadedPresentMon).Hash) {
            throw 'The installed PresentMon differs from this release'
        }
    } else {
        $newPresentMon = Join-Path $pending $dependency
        [IO.File]::Copy($downloadedPresentMon, $newPresentMon)
        [IO.File]::Move($newPresentMon, $presentMon)
    }

    [IO.File]::Replace($new, $target, $backup)
    $replaced = $true
    Remove-Item -LiteralPath $failure -ErrorAction SilentlyContinue
    $restarted = Start-Process -FilePath $target -WorkingDirectory $directory -PassThru
    if ($restarted.WaitForExit(1500)) {
        throw 'Updated FrameCore failed during launch'
    }
} catch {
    $details = $_.Exception.GetType().Name
    try {
        if ($replaced -and [IO.File]::Exists($backup)) {
            [IO.File]::Replace($backup, $target, (Join-Path $pending 'failed.exe'))
        }
    } catch {
        $preserveBackup = $true
        $details += '; backup: ' + $backup
    }
    [IO.File]::WriteAllText($failure, $details)
    if ($exited -and -not $preserveBackup) {
        Start-Process -FilePath $target -WorkingDirectory $directory -ErrorAction SilentlyContinue
    }
    exit 1
} finally {
    if (-not $preserveBackup) {
        Remove-Item -LiteralPath $pending -Recurse -Force -ErrorAction SilentlyContinue
    }
    Remove-Item -LiteralPath $stage -Recurse -Force -ErrorAction SilentlyContinue
}
