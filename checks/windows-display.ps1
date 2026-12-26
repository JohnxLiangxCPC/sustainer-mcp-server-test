$ErrorActionPreference = 'Stop'
if ($env:GITHUB_ACTIONS -ne 'true' -or $env:RUNNER_ENVIRONMENT -ne 'github-hosted') {
    throw 'Only run on an isolated GitHub-hosted VM'
}
if (-not [Environment]::UserInteractive -or (Get-Process -Id $PID).SessionId -eq 0) {
    Write-Output '::warning::No interactive Windows session. Live pattern check was not run.'
    exit 0
}
Add-Type -AssemblyName System.Windows.Forms
Add-Type -AssemblyName System.Drawing
$form = [System.Windows.Forms.Form]::new()
try {
    $form.Text = 'Synthetic color pattern'
    $form.FormBorderStyle = [System.Windows.Forms.FormBorderStyle]::None
    $form.StartPosition = [System.Windows.Forms.FormStartPosition]::Manual
    $form.Bounds = [System.Windows.Forms.Screen]::PrimaryScreen.Bounds
    $form.TopMost = $true
    $form.Add_Paint({
        param($sender, $eventArgs)
        $w = [int][Math]::Ceiling($sender.ClientSize.Width / 2)
        $h = [int][Math]::Ceiling($sender.ClientSize.Height / 2)
        $eventArgs.Graphics.FillRectangle([System.Drawing.Brushes]::Red, 0, 0, $w, $h)
        $eventArgs.Graphics.FillRectangle([System.Drawing.Brushes]::Lime, $w, 0, $w, $h)
        $eventArgs.Graphics.FillRectangle([System.Drawing.Brushes]::Blue, 0, $h, $w, $h)
        $eventArgs.Graphics.FillRectangle([System.Drawing.Brushes]::White, $w, $h, $w, $h)
    })
    $form.Show()
    $form.Refresh()
    [System.Windows.Forms.Application]::DoEvents()
    if (-not $form.Visible) { throw 'Pattern window unavailable' }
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
