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

cargo test --locked -p sustainer-mcp-server --features settings --bin sustainer-settings
if ($LASTEXITCODE -ne 0) { throw 'Settings editor checks failed' }
cargo test --locked -p sustainer-mcp-server --features settings --bin sustainer-settings notification_area_restores_local_window -- --ignored
if ($LASTEXITCODE -ne 0) { throw 'Windows tray checks failed' }
Write-Output 'Settings editor and notification area hide and restore verified.'

cargo test --release --locked -p sustainer-mcp-server --bin sustainer-mcp-server stress_ -- --ignored --nocapture --test-threads=1
if ($LASTEXITCODE -ne 0) { throw 'MCP release stress failed' }
