$ErrorActionPreference = 'Stop'
try {
    $archive = Join-Path $env:FRAMECORE_UPDATE_STAGE 'payload.zip'
    $blob = Join-Path $env:FRAMECORE_UPDATE_STAGE 'payload.blob.json'
    $payload = Get-Content -LiteralPath $blob -Raw | ConvertFrom-Json
    if ($payload.encoding -cne 'base64' -or $payload.size -lt 4096 -or $payload.size -gt 67108864) {
        exit 3
    }
    $bytes = [Convert]::FromBase64String($payload.content)
    if ($bytes.Length -ne $payload.size) {
        exit 3
    }
    [IO.File]::WriteAllBytes($archive, $bytes)
    Remove-Item -LiteralPath $blob
    if ((Get-FileHash -LiteralPath $archive -Algorithm SHA256).Hash -ine $env:FRAMECORE_UPDATE_HASH) {
        exit 2
    }

    Add-Type -AssemblyName System.IO.Compression.FileSystem
    $zip = [IO.Compression.ZipFile]::OpenRead($archive)
    try {
        $prefix = 'FrameCore-{0}-win-x64/' -f $env:FRAMECORE_UPDATE_VERSION
        foreach ($name in @('FrameCore.exe', $env:FRAMECORE_UPDATE_PRESENTMON)) {
            $entries = @($zip.Entries | Where-Object { $_.FullName -ceq ($prefix + $name) })
            if ($entries.Count -ne 1 -or $entries[0].Length -lt 4096 -or $entries[0].Length -gt 67108864) {
                exit 3
            }
            $output = Join-Path $env:FRAMECORE_UPDATE_STAGE $name
            [IO.Compression.ZipFileExtensions]::ExtractToFile($entries[0], $output, $false)
        }
    } finally {
        $zip.Dispose()
    }
    Remove-Item -LiteralPath $archive
} catch {
    exit 3
}
