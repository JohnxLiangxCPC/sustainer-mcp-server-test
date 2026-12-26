$ErrorActionPreference = 'Stop'
$root = Split-Path $PSScriptRoot
$env:TMP = $env:TEMP = "$root\temp"
$stage = 'initialization'
function Wait-FixtureSignal([string]$Flag) {
    $clock = [Diagnostics.Stopwatch]::StartNew()
    while (-not (Test-Path "$root\bin\$Flag")) {
        if ($clock.Elapsed.TotalSeconds -gt 10) { throw 'Fixture signal timeout' }
        Start-Sleep -Milliseconds 100
    }
}
function Invoke-FixtureRpc([string]$Method,[hashtable]$Body, [int]$ExpectedError = 0) {
    $msg = @{jsonrpc='2.0';id=1;method=$Method;params=$Body} | ConvertTo-Json -Compress -Depth 8
    $proc.StandardInput.WriteLine($msg)
    $reply = $proc.StandardOutput.ReadLine()
    if (-not $reply) {throw 'No reply'}
    $message = $reply | ConvertFrom-Json
    if ($message.jsonrpc -ne '2.0' -or $message.id -ne 1 -or [int]$message.error.code -ne $ExpectedError) {throw 'Invalid response'}
    return $message.result
}
try {
    if ($root -notmatch '^C:\\mcp[0-9a-f]{10}$' -or [Security.Principal.WindowsIdentity]::GetCurrent().Name.Split('\')[-1] -ne (Split-Path $root -Leaf)) {throw 'Invalid test scope'}
    $stage = 'isolated ACL checks'
    & "$PSScriptRoot\denials.exe" $root
    if ($LASTEXITCODE -ne 0) { throw 'ACL check failed' }
    $start = New-Object System.Diagnostics.ProcessStartInfo
    $start.FileName = "$PSScriptRoot\service.exe"
    $start.UseShellExecute = $false
    $start.RedirectStandardInput = $true
    $start.RedirectStandardOutput = $true
    $start.RedirectStandardError = $true
    $reject = @{writable='Invalid configuration at modules.common';overlap='Invalid configuration at modules.common.read_roots';alias='AUDIT_UNAVAILABLE';unprotected='AUDIT_UNAVAILABLE';invalid='Invalid configuration at line'}
    foreach ($variant in $reject.Keys) {
        $stage = "startup rejection ($variant)"
        $start.Arguments = "$root\$variant.toml"
        $proc = [Diagnostics.Process]::Start($start)
        $proc.StandardInput.Close()
        if (-not $proc.WaitForExit(5000) -or $proc.ExitCode -ne 1 -or $proc.StandardOutput.ReadToEnd()) { throw 'Unsafe startup' }
        if (-not $proc.StandardError.ReadToEnd().Contains($reject[$variant])) { throw 'Unexpected startup error' }
    }
    foreach ($variant in @('config','disabled','none','x11','auto','command','automation')) {
        $start.Arguments = "$root\$variant.toml"
        $proc = [Diagnostics.Process]::Start($start)
        $null = Invoke-FixtureRpc 'initialize' @{protocolVersion='2025-11-25';capabilities=@{};clientInfo=@{name='test';version='1'}}
        $proc.StandardInput.WriteLine('{"jsonrpc":"2.0","method":"notifications/initialized"}')
        $stage = "discovery ($variant)"
        $tools = (Invoke-FixtureRpc 'tools/list' @{}).tools
        $names = @($tools | ForEach-Object { $_.name })
        $expected = if ($variant -eq 'disabled') {4} else {5}
        if ($variant -eq 'command') { $expected += 1 }
        if ($variant -eq 'automation') { $expected += 19 }
        $capture = 'common__desktop__screen__capture'
        $live = $variant -eq 'auto' -and $names -contains $capture
        if ($live) { $expected += 1 }
        if ($names.Count -ne $expected -or (-not $live -and $names -contains $capture)) {throw 'Unexpected discovery'}
        if ($variant -ne 'disabled' -and $names -notcontains 'common__filesystem__file__read') {throw 'Missing read'}
        $stage = 'task creation'
        $created = Invoke-FixtureRpc 'tools/call' @{name='task_create';arguments=@{}}
        $id = $created.structuredContent.task_id
        if (-not $id) {throw 'Missing task id'}
        if ($variant -eq 'command') {
            $stage = 'isolated command profile'
            $cmd = Invoke-FixtureRpc 'tools/call' @{name='common__system__command__run';arguments=@{task_id=$id;profile='check'}}
            if ($cmd.isError -or $cmd.structuredContent.exit_code -ne 0 -or $cmd.structuredContent.stdout.Trim() -ne 'synthetic-marker') { throw 'Command output' }
        }
        if ($variant -eq 'automation') {
            $stage = 'binary upload'
            $up = (Invoke-FixtureRpc 'tools/call' @{name='common__transfer__upload__begin';arguments=@{task_id=$id;path='project/source.bin';size=4}}).structuredContent.upload_id
            if (-not $up) {throw 'Begin failed'}
            $chunk = Invoke-FixtureRpc 'tools/call' @{name='common__transfer__upload__chunk';arguments=@{task_id=$id;upload_id=$up;offset=0;data='AAEC/w=='}}
            if ($chunk.structuredContent.next_offset -ne 4) {throw 'Chunk failed'}
            $published = Invoke-FixtureRpc 'tools/call' @{name='common__transfer__upload__finish';arguments=@{task_id=$id;upload_id=$up}}
            if ($published.isError) {throw 'Upload failed'}
            $stage = 'isolated terminal'
            $sid = (Invoke-FixtureRpc 'tools/call' @{name='common__terminal__session__create';arguments=@{task_id=$id;shell='cmd'}}).structuredContent.session_id
            if (-not $sid) {throw 'Session failed'}
            $build = Invoke-FixtureRpc 'tools/call' @{name='common__terminal__command__execute';arguments=@{task_id=$id;session_id=$sid;command='copy /b project\source.bin artifact.bin';timeout_secs=5}}
            if ($build.structuredContent.exit_code -ne 0) {throw 'Artifact failed'}
            $closed = Invoke-FixtureRpc 'tools/call' @{name='common__terminal__session__close';arguments=@{task_id=$id;session_id=$sid}}
            if ($closed.structuredContent.state -ne 'closed') {throw 'Session cleanup failed'}
            $stage = 'download'
            $chunk = Invoke-FixtureRpc 'tools/call' @{name='common__transfer__download__chunk';arguments=@{task_id=$id;path='artifact.bin';offset=0}}
            if ($chunk.structuredContent.data -ne 'AAEC/w==') {throw 'Download mismatch'}
            $stage = 'automation application launch'
            $app = @{task_id=$id;profile='editor'}
            $a = Invoke-FixtureRpc 'tools/call' @{name='common__system__application__launch';arguments=$app}
            if (-not $a.structuredContent.started) { throw 'Application was not launched' }
            $stage = 'physical display geometry'
            $scene = Invoke-FixtureRpc 'tools/call' @{name='common__desktop__screen__observe';arguments=@{task_id=$id}}
            if (-not $scene.structuredContent.displays) { throw 'No active display' }
            $stage = 'isolated focused window'
            $list = @{name='common__desktop__window__list';arguments=@{task_id=$id}}
            for ($k=0;$k -lt 40;$k++) {
                Start-Sleep -Milliseconds 100
                $windows = (Invoke-FixtureRpc 'tools/call' $list).structuredContent.windows
                if ($windows.Count -eq 1 -and $windows[0].focused) { break }
            }
            if ($windows.Count -ne 1 -or -not $windows[0].focused) {throw 'Missing target'}
            $w = $windows[0]
            $stage = 'window capture'
            $crop = Invoke-FixtureRpc 'tools/call' @{name='common__desktop__window__capture';arguments=@{task_id=$id;window_id=$w.window_id}}
            if ($crop.content[0].mimeType -ne 'image/png' -or $crop.structuredContent.width -ne $w.bounds.width) {throw 'Crop failed'}
            $stage = 'scaled JPEG'
            $small = Invoke-FixtureRpc 'tools/call' @{name='common__desktop__window__capture';arguments=@{task_id=$id;window_id=$w.window_id;max_width=160;format='jpeg';cursor=$true}}
            if ($small.content[0].mimeType -ne 'image/jpeg' -or $small.structuredContent.width -ne 160 -or -not $small.content[0].data.StartsWith('/9j/')) {throw 'JPEG failed'}
            $stage = 'scaled batch click and replay'
            $batch = @{name='common__desktop__actions__execute';arguments=@{task_id=$id;window_id=$w.window_id;space='capture_px';capture_id=$small.structuredContent.capture_id;capture_after=$true;idempotency_key=[guid]::NewGuid().ToString();actions=@(@{action='click';x=40;y=12})}}
            $result = Invoke-FixtureRpc 'tools/call' $batch
            $replay = Invoke-FixtureRpc 'tools/call' $batch
            if ($result.structuredContent.completed -ne 1 -or $result.content[0].mimeType -ne 'image/png' -or $result.structuredContent.capture_id -ne $replay.structuredContent.capture_id) {throw 'Recapture failed'}
            $w = (Invoke-FixtureRpc 'tools/call' $list).structuredContent.windows[0]
            $stage = 'physical click'
            $click = @{name='common__desktop__mouse__click';arguments=@{task_id=$id;window_id=$w.window_id;x=($w.bounds.x + 60);y=($w.bounds.y + 30)}}
            if ((Invoke-FixtureRpc 'tools/call' $click).structuredContent.accepted_events -ne 3) {throw 'Click failed'}
            $stage = 'one-use reference'
            if ((Invoke-FixtureRpc 'tools/call' $click).structuredContent.code -ne 'TARGET_CHANGED') {throw 'Replay accepted'}
            Start-Sleep -Milliseconds 200
            foreach ($value in @('semantic-check','')) {
                $stage = 'UIA snapshot'
                $win = (Invoke-FixtureRpc 'tools/call' $list).structuredContent.windows[0]
                $tree = Invoke-FixtureRpc 'tools/call' @{name='common__desktop__ui__snapshot';arguments=@{task_id=$id;window_id=$win.window_id}}
                if (-not $tree.structuredContent.elements) {throw 'UI snapshot failed'}
                $stage = 'UIA edit search'
                $search = Invoke-FixtureRpc 'tools/call' @{name='common__desktop__ui__search';arguments=@{task_id=$id;window_id=$win.window_id;role='edit'}}
                $edit = $search.structuredContent.elements[0]
                if (-not $edit.element_id -or $edit.actions -notcontains 'set_text') {throw 'Missing edit provider'}
                if (-not $value) {
                    $stage = 'UIA read text'
                    $read = Invoke-FixtureRpc 'tools/call' @{name='common__desktop__ui__read_text';arguments=@{task_id=$id;window_id=$win.window_id;element_id=$edit.element_id}}
                    if ($read.structuredContent.text.Trim() -ne 'semantic-check') {throw 'Wrong UIA value'}
                }
                $stage = 'UIA set text'
                $action = Invoke-FixtureRpc 'tools/call' @{name='common__desktop__ui__action';arguments=@{task_id=$id;window_id=$win.window_id;element_id=$edit.element_id;action='set_text';text=$value}}
                if (-not $action.structuredContent.dispatched) {throw 'UIA action failed'}
            }
            $stage = 'type into own editor'
            $fresh = (Invoke-FixtureRpc 'tools/call' $list).structuredContent.windows[0]
            if (-not $fresh.focused -or $fresh.window_id -eq $w.window_id) {throw 'Observation failed'}
            $typed = Invoke-FixtureRpc 'tools/call' @{name='common__desktop__keyboard__type';arguments=@{task_id=$id;window_id=$fresh.window_id;text='synthetic-marker'}}
            if ($typed.structuredContent.accepted_events -ne 32) { throw 'Text failed' }
            $stage = 'verify text received by the editor'
            for ($k=0;$k -lt 40;$k++) {
                Start-Sleep -Milliseconds 100
                $state = (Invoke-FixtureRpc 'tools/call' @{name='common__system__application__status';arguments=$app}).structuredContent
                if ($state.state -eq 'exited') {break}
            }
            if ($state.state -ne 'exited' -or $state.exit_code -ne 0) { throw 'Wrong control contents' }
        }
        $stage = 'direct call checks'
        $null = Invoke-FixtureRpc 'tools/call' @{name='delete_logs';arguments=@{password='synthetic-marker'}} -32601
        $null = Invoke-FixtureRpc 'tools/call' @{name='task_create';arguments=@{password='synthetic-marker'}} -32602
        if (-not $live) { $null = Invoke-FixtureRpc 'tools/call' @{name=$capture;arguments=@{task_id=$id}} -32601 }
        if ($variant -eq 'disabled') {
            $null = Invoke-FixtureRpc 'tools/call' @{name='common__filesystem__file__read';arguments=@{task_id=$id;path='bom.txt'}} -32601
        }
        if ($variant -eq 'config' -or $variant -eq 'none') {
            $stage = "queue lifecycle ($variant)"
            $queued = (Invoke-FixtureRpc 'tools/call' @{name='task_create';arguments=@{}}).structuredContent
            if ($queued.state -ne 'queued') { throw 'Queue rejected' }
            $cancel = Invoke-FixtureRpc 'tools/call' @{name='task_cancel';arguments=@{task_id=$queued.task_id}}
            if ($cancel.structuredContent.state -ne 'cancelled') { throw 'Cancellation failed' }
            $queued = (Invoke-FixtureRpc 'tools/call' @{name='task_create';arguments=@{}}).structuredContent
            Start-Sleep -Milliseconds 1350
            $expired = Invoke-FixtureRpc 'tools/call' @{name='task_status';arguments=@{task_id=$queued.task_id}}
            if ($expired.structuredContent.state -ne 'expired') { throw 'Expiry failed' }
            $deny = Invoke-FixtureRpc 'tools/call' @{name='common__filesystem__file__read';arguments=@{task_id=$id;path="$root\logs\audit.log"}}
            if ($deny.structuredContent.code -ne 'PATH_DENIED') { throw 'Log access' }
            [IO.File]::WriteAllText("$root\temp\correlation",$deny.structuredContent.request_id)
        }
        if ($variant -eq 'config') {
            $stage = 'live outage'
            [IO.File]::WriteAllText("$root\temp\pause",'')
            Wait-FixtureSignal 'paused'
            $fault = Invoke-FixtureRpc 'tools/call' @{name='common__filesystem__file__read';arguments=@{task_id=$id;path='bom.txt'}}
            if ($fault.structuredContent.code -ne 'AUDIT_UNAVAILABLE') { throw 'Unsafe dispatch' }
            [IO.File]::WriteAllText("$root\temp\resume",'')
            Wait-FixtureSignal 'resumed'
        }
        $stage = 'file checks'
        if ($variant -ne 'disabled') {
            foreach ($path in @('outside-link','oversized.txt','bom.txt')) {
                $reply = Invoke-FixtureRpc 'tools/call' @{name='common__filesystem__file__read';arguments=@{task_id=$id;path=$path}}
                if ($path -eq 'outside-link' -and $reply.structuredContent.code -ne 'PATH_DENIED') {throw 'Unsafe link'}
                if ($path -eq 'oversized.txt' -and $reply.structuredContent.code -ne 'READ_LIMIT_EXCEEDED') {throw 'Oversized'}
                if ($path -eq 'bom.txt' -and ($reply.structuredContent.text -ne 'R1,10k' -or $reply.structuredContent.bytes -ne 6)) {throw 'Read mismatch'}
            }
        }
        if ($live) {
            $stage = 'interactive MCP pattern'
            . "$PSScriptRoot\pattern.ps1"
            $form = Show-FixturePattern
            try {
                $reply = Invoke-FixtureRpc 'tools/call' @{name=$capture;arguments=@{task_id=$id}}
                $image = $reply.content[0]
                if ($reply.isError -or $image.mimeType -ne 'image/png') {throw 'No image'}
                $stream = [IO.MemoryStream]::new([Convert]::FromBase64String($image.data))
                $bmp = [Drawing.Bitmap]::new($stream)
                try {
                    if ($bmp.Width -ne $reply.structuredContent.width -or $bmp.Height -ne $reply.structuredContent.height) {throw 'Dimension mismatch'}
                    $colors = @([Drawing.Color]::Red,[Drawing.Color]::Lime,[Drawing.Color]::Blue,[Drawing.Color]::White)
                    for ($i=0;$i -lt 4;$i++) {
                        $x = [int]($bmp.Width * (1 + 2 * ($i % 2)) / 4)
                        $y = [int]($bmp.Height * (1 + 2 * [Math]::Floor($i / 2)) / 4)
                        if ($bmp.GetPixel($x,$y).ToArgb() -ne $colors[$i].ToArgb()) {throw 'Color mismatch'}
                    }
                    $checked = $true
                } finally {
                    $bmp.Dispose()
                    $stream.Dispose()
                }
            } finally {
                $form.Close()
                $form.Dispose()
            }
        }
        $stage = 'task finish'
        $done = Invoke-FixtureRpc 'tools/call' @{name='task_finish';arguments=@{task_id=$id}}
        if ($done.structuredContent.state -ne 'completed') {throw 'Cleanup failed'}
        $proc.StandardInput.Close()
        if (-not $proc.WaitForExit(10000) -or $proc.ExitCode -ne 0) {throw 'Shutdown failed'}
        if ($proc.StandardOutput.ReadToEnd() -or $proc.StandardError.ReadToEnd() -match 'synthetic-marker|iVBORw0KGgo|R1,10k|bom\.txt|outside-link|C:\\') {throw 'Stream contract failed'}
    }
    $stage = 'protected storage and terminal simulations'
    $env:SUSTAINER_TEST_LOG_ROOT = "$root\logs"
    $storage = & "$PSScriptRoot\mcp_logging.exe" --ignored deployed_identity_date_and_storage_faults
    if ($LASTEXITCODE -ne 0 -or -not ($storage -match '1 passed')) { throw 'Deployment verification failed' }
    $terminal = & "$PSScriptRoot\dispatch.exe" audit_failure_stops_dispatch_and_terminal_failure_preserves_result
    if ($LASTEXITCODE -ne 0 -or -not ($terminal -match '1 passed')) { throw 'Terminal verification failed' }
    $summary = if ($checked) {'MCP image decoded and four colors verified.'} else {'No interactive service session. Image check skipped.'}
    Set-Content -Path "$root\temp\status" -Value "Windows deployment checks passed. $summary"
} catch {
    $reason=$_.Exception.GetBaseException().GetType().Name
    if ($proc -and $proc.HasExited) {
        $line=$proc.StandardError.ReadLine()
        if ($line -in @('Unsafe service identity','Configuration unavailable or unprotected','Unsafe logging scope','AUDIT_UNAVAILABLE','DEVICE_BUSY','Invalid configuration at modules.common.read_roots')) { $reason=$line }
    }
    Set-Content -Path "$root\temp\status" -Value "Failed during $stage ($reason)"
    exit 1
}
