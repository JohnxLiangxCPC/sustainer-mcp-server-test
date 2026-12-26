$ErrorActionPreference = 'Stop'
$root = Split-Path $PSScriptRoot
$env:TMP = $env:TEMP = "$root\temp"
$stage = 'initialization'
function Invoke-FixtureRpc([string]$Method,[hashtable]$Body) {
    $msg = @{jsonrpc='2.0';id=1;method=$Method;params=$Body} | ConvertTo-Json -Compress -Depth 8
    $proc.StandardInput.WriteLine($msg)
    $reply = $proc.StandardOutput.ReadLine()
    if (-not $reply) {throw 'No reply'}
    return ($reply | ConvertFrom-Json).result
}
try {
    $start = New-Object System.Diagnostics.ProcessStartInfo
    $start.FileName = "$PSScriptRoot\service.exe"
    $start.Arguments = "$root\config.toml"
    $start.UseShellExecute = $false
    $start.RedirectStandardInput = $true
    $start.RedirectStandardOutput = $true
    $start.RedirectStandardError = $true
    $proc = [Diagnostics.Process]::Start($start)
    $null = Invoke-FixtureRpc 'initialize' @{protocolVersion='2025-11-25';capabilities=@{};clientInfo=@{name='test';version='1'}}
    $proc.StandardInput.WriteLine('{"jsonrpc":"2.0","method":"notifications/initialized"}')
    $stage = 'task creation'
    $created = Invoke-FixtureRpc 'tools/call' @{name='task_create';arguments=@{}}
    $id = $created.structuredContent.task_id
    if (-not $id) {throw 'Missing task id'}
    $stage = 'file checks'
    foreach ($path in @('outside-link','oversized.txt','bom.txt')) {
        $reply = Invoke-FixtureRpc 'tools/call' @{name='common__filesystem__file__read';arguments=@{task_id=$id;path=$path}}
        if ($path -eq 'outside-link' -and $reply.structuredContent.code -ne 'PATH_DENIED') {throw 'Unsafe link'}
        if ($path -eq 'oversized.txt' -and $reply.structuredContent.code -ne 'READ_LIMIT_EXCEEDED') {throw 'Oversized'}
        if ($path -eq 'bom.txt' -and ($reply.structuredContent.text -ne 'R1,10k' -or $reply.structuredContent.bytes -ne 6)) {throw 'Read mismatch'}
    }
    $stage = 'task finish'
    $done = Invoke-FixtureRpc 'tools/call' @{name='task_finish';arguments=@{task_id=$id}}
    if ($done.structuredContent.state -ne 'completed') {throw 'Cleanup failed'}
    $proc.StandardInput.Close()
    if (-not $proc.WaitForExit(10000) -or $proc.ExitCode -ne 0) {throw 'Shutdown failed'}
    Set-Content -Path "$root\temp\status" -Value 'Windows deployment checks passed.'
} catch {
    $reason='unavailable'
    if ($proc -and $proc.HasExited) {
        $line=$proc.StandardError.ReadLine()
        if ($line -in @('Unsafe service identity','Configuration unavailable or unprotected','Unsafe logging scope','AUDIT_UNAVAILABLE','DEVICE_BUSY','Invalid configuration at modules.common.read_roots')) { $reason=$line }
    }
    Set-Content -Path "$root\temp\status" -Value "Failed during $stage ($reason)"
    exit 1
}
