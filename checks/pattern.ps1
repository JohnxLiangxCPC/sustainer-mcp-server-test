function Show-FixturePattern {
    Add-Type -AssemblyName System.Windows.Forms
    Add-Type -AssemblyName System.Drawing
    $form = [System.Windows.Forms.Form]::new()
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
    return $form
}
