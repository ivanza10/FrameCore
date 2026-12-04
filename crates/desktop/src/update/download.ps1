$ErrorActionPreference = 'Stop'
try {
    Invoke-WebRequest -UseBasicParsing -Uri $env:FRAMECORE_UPDATE_URL `
        -Headers @{ Accept = $env:FRAMECORE_UPDATE_MEDIA } `
        -MaximumRedirection 0 -TimeoutSec 30 -OutFile $env:FRAMECORE_UPDATE_OUTPUT
} catch {
    exit 1
}
