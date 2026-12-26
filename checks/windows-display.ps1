$ErrorActionPreference = 'Stop'
if ($env:GITHUB_ACTIONS -ne 'true' -or $env:RUNNER_ENVIRONMENT -ne 'github-hosted') {
    throw 'Only run on an isolated GitHub-hosted VM'
}
if (-not [Environment]::UserInteractive -or (Get-Process -Id $PID).SessionId -eq 0) {
    Write-Output '::warning::No interactive Windows session. Live pattern check was not run.'
    exit 0
}
. "$PSScriptRoot\pattern.ps1"
$form = Show-FixturePattern
try {
    # The native test decodes and checks pixels in memory. No images leave the worker.
    $test = Start-Process -FilePath 'cargo' -ArgumentList @('test','--locked','-p','mcp-platform','interactive_primary_screen_png','--','--ignored') -NoNewWindow -PassThru
    while (-not $test.WaitForExit(50)) {
        [System.Windows.Forms.Application]::DoEvents()
    }
    if ($test.ExitCode -ne 0) { throw 'Live PNG validation failed' }
    Write-Output 'Interactive primary display PNG passed the color pattern check.'
} finally {
    $form.Close()
    $form.Dispose()
}
