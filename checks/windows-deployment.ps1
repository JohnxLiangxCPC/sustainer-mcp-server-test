# A fresh GitHub-hosted VM is the only supported location for this fixture.
$ErrorActionPreference = 'Stop'
if ($env:GITHUB_ACTIONS -ne 'true' -or $env:RUNNER_ENVIRONMENT -ne 'github-hosted') {
    throw 'Isolated GitHub-hosted Windows runner required'
}
function Set-FixtureAcl([string]$Path, [string]$Rights) {
    $entry = "*$($account.SID.Value):$Rights"
    icacls $Path /grant:r $entry | Out-Null
    if ($LASTEXITCODE -ne 0) { throw 'Could not grant fixture rights' }
    icacls $Path /setowner '*S-1-5-32-544' | Out-Null
    if ($LASTEXITCODE -ne 0) { throw 'Could not assign fixture ownership' }
}
# This test-only user has no administrator membership. Its random credential
# remains in this process and is never passed as a command line argument.
$name = 'mcp' + [guid]::NewGuid().ToString('N').Substring(0,10)
$secret = ConvertTo-SecureString ('Test!7' + [guid]::NewGuid().ToString('N')) -AsPlainText -Force
$account = New-LocalUser -Name $name -Password $secret -AccountExpires (Get-Date).AddHours(1)
try {
    $users = Get-LocalGroup -SID 'S-1-5-32-545'
    if (-not (Get-LocalGroupMember -Group $users | Where-Object SID -eq $account.SID)) {
        Add-LocalGroupMember -Group $users -Member $account
    }
    $root = "C:\$name"
    New-Item -ItemType Directory -Path $root | Out-Null
    icacls $root /inheritance:r /grant:r '*S-1-5-32-544:(OI)(CI)F' '*S-1-5-18:(OI)(CI)F' | Out-Null
    if ($LASTEXITCODE -ne 0) { throw 'Root ACL failed' }
    Set-FixtureAcl $root '(RX)'
    foreach ($dir in @('Input','logs','temp','bin')) {
        New-Item -ItemType Directory -Path "$root\$dir" | Out-Null
    }
    Set-FixtureAcl "$root\Input" '(OI)(CI)(RX)'
    Set-FixtureAcl "$root\bin" '(OI)(CI)(RX)'
    Set-FixtureAcl "$root\temp" '(OI)(CI)(M)'
    Set-FixtureAcl "$root\logs" '(RX)'
    foreach ($stream in @('system','tool','audit','error')) {
        $file = "$root\logs\$stream.log"
        New-Item -ItemType File -Path $file | Out-Null
        Set-FixtureAcl $file '(AD,RA,RC,S)'
    }
    New-Item -ItemType Directory "$root\shadow" | Out-Null
    Set-FixtureAcl "$root\shadow" '(RX)'
    New-Item -ItemType File "$root\shadow\audit.log" | Out-Null
    Set-FixtureAcl "$root\shadow\audit.log" '(AD,RA,RC,S)'
    $directoryId = (fsutil file queryfileid "$root\logs")
    if ($LASTEXITCODE -ne 0 -or -not $directoryId) { throw 'Missing directory identity' }
    $prefix = '{"request_id":"fixture","event":"FIXTURE"}' + (' ' * 1048576) + [char]10
    [IO.File]::AppendAllText("$root\logs\system.log", $prefix)
    $cfg = (Get-Content -Raw examples/windows.toml).Replace('C:\Fixture',$root).Replace('1048576','6').Replace('max_file_size_mb = 100','max_file_size_mb = 1').Replace('queue_timeout_secs = 120','queue_timeout_secs = 1').Replace(', "desktop.screen.capture"','')
    New-Item -ItemType Junction -Path "$root\alias" -Target "$root\logs" | Out-Null
    $profiles = $cfg.Replace('"filesystem.file.read"', '"filesystem.file.read", "system.command.run"') + @"

[modules.common.commands.check]
executable = 'C:\Windows\System32\cmd.exe'
working_directory = 'C:\Windows\System32'
args = ['/d', '/a', '/c', 'echo synthetic-marker']
timeout_secs = 5
"@
    [IO.File]::WriteAllText("$root\command.toml", $profiles)
    Set-FixtureAcl "$root\command.toml" '(R)'
    $automation = $cfg.Replace('"filesystem.file.read"', '"filesystem.file.read", "system.application.launch", "system.application.status", "desktop.screen.observe", "desktop.window.list", "desktop.window.capture", "desktop.mouse.click", "desktop.keyboard.type", "desktop.ui.snapshot", "desktop.ui.search", "desktop.ui.read_text", "desktop.ui.action", "desktop.actions.execute", "terminal.session.create", "terminal.command.execute", "terminal.session.close", "transfer.upload.begin", "transfer.upload.chunk", "transfer.upload.finish", "transfer.download.chunk"') + @"

isolated_terminal = true
workspace_root = '$root\temp'
terminal_shells = {cmd = 'C:\Windows\System32\cmd.exe'}
isolated_desktop = true
desktop_programs = ['$root\bin\edit.exe']

[modules.common.applications.editor]
executable = '$root\bin\edit.exe'
working_directory = '$root\bin'
"@
    [IO.File]::WriteAllText("$root\automation.toml", $automation)
    Set-FixtureAcl "$root\automation.toml" '(R)'
    $denied = @{
        writable = $profiles.Replace("working_directory = 'C:\Windows\System32'", "working_directory = '$root\temp'")
        overlap = $cfg.Replace('\Input','\LoGs')
        unprotected = $cfg.Replace('\logs','\temp')
        alias = $cfg.Replace('\logs','\alias')
        invalid = $cfg.Replace('backend = "auto"','backend = "unknown"')
    }
    foreach ($variant in $denied.Keys) {
        [IO.File]::WriteAllText("$root\$variant.toml",$denied[$variant])
        Set-FixtureAcl "$root\$variant.toml" '(R)'
    }
    [IO.File]::WriteAllText("$root\config.toml", $cfg.Replace('level = "info"','level = "trace"'))
    Set-FixtureAcl "$root\config.toml" '(R)'
    foreach ($variant in @('none', 'disabled', 'x11', 'auto')) {
        $copy = $cfg.Replace('"filesystem.file.read"', '"filesystem.file.read", "desktop.screen.capture"')
        $copy = $copy.Replace('level = "info"','level = "error"')
        if ($variant -eq 'disabled') {
            $copy = $copy.Replace('enabled = true','enabled = false')
        } else {
            $copy = $copy.Replace('backend = "auto"', ('backend = "' + $variant + '"'))
        }
        [IO.File]::WriteAllText("$root\$variant.toml", $copy)
        Set-FixtureAcl "$root\$variant.toml" '(R)'
    }
    New-Item -ItemType Directory "$root\check" | Out-Null
    New-Item -ItemType Directory "$root\check\empty" | Out-Null
    [IO.File]::WriteAllText("$root\check\fixture",'marker')
    Set-FixtureAcl "$root\check" '(RX)'
    Set-FixtureAcl "$root\check\empty" '(RX)'
    Set-FixtureAcl "$root\check\fixture" '(AD,RA,RC,S)'
    $created = (Get-Item "$root\check").CreationTimeUtc
    [IO.File]::WriteAllText("$root\Input\bom.txt",'R1,10k')
    [IO.File]::WriteAllText("$root\Input\oversized.txt",'R1,10k!')
    New-Item -ItemType SymbolicLink -Path "$root\Input\outside-link" -Target "$root\config.toml" | Out-Null
    Copy-Item target\debug\sustainer-mcp-server.exe "$root\bin\service.exe"
    rustc +stable --edition 2024 checks/windows-denials.rs -o "$root\bin\denials.exe"
    if ($LASTEXITCODE -ne 0) { throw 'Failed to compile ACL fixture' }
    rustc +stable --edition 2024 checks/windows-edit.rs -o "$root\bin\edit.exe"
    if ($LASTEXITCODE -ne 0) { throw 'Failed to compile isolated editor' }
    Set-FixtureAcl "$root\bin\edit.exe" '(RX)'
    $build = cargo +stable test --locked --no-run --message-format=json -p mcp-logging -p mcp-router
    if ($LASTEXITCODE -ne 0) { throw 'Fixture compilation failed' }
    foreach ($json in $build) {
        $item = ConvertFrom-Json $json
        if ($item.reason -eq 'compiler-artifact' -and $item.profile.test -and $item.executable -and $item.target.name -in @('mcp_logging','dispatch')) {
            Copy-Item $item.executable "$root\bin\$($item.target.name).exe"
        }
    }
    Copy-Item checks\pattern.ps1 "$root\bin\pattern.ps1"
    Copy-Item checks\windows-client.ps1 "$root\bin\client.ps1"
    $credential = [PSCredential]::new("$env:COMPUTERNAME\$name",$secret)
    $worker = Start-Process -FilePath "$env:SystemRoot\System32\WindowsPowerShell\v1.0\powershell.exe" -Credential $credential -WorkingDirectory "$root\bin" -ArgumentList @('-NoProfile','-NonInteractive','-File',"$root\bin\client.ps1") -PassThru
    # Admin fixtures respond only to fixed flags. No worker data is executed.
    $clock = [Diagnostics.Stopwatch]::StartNew()
    $step = 0
    try {
        while (-not $worker.WaitForExit(100) -and $clock.Elapsed.TotalSeconds -lt 60) {
            if ($step -eq 0 -and (Test-Path "$root\temp\pause")) {
                Set-FixtureAcl "$root\logs\audit.log" '(RA,RC,S)'
                New-Item -ItemType File -Path "$root\bin\paused" | Out-Null
                $step = 1
            }
            if ($step -eq 1 -and (Test-Path "$root\temp\resume")) {
                Set-FixtureAcl "$root\logs\audit.log" '(AD,RA,RC,S)'
                New-Item -ItemType File -Path "$root\bin\resumed" | Out-Null
                $step = 2
            }
        }
    } finally {
        if ($step -eq 1) { Set-FixtureAcl "$root\logs\audit.log" '(AD,RA,RC,S)' }
    }
    if (-not $worker.WaitForExit(1000)) { throw 'Service fixture timed out' }
    if (Test-Path "$root\temp\denials") { Get-Content "$root\temp\denials" }
    if (Test-Path "$root\temp\status") { Get-Content "$root\temp\status" }
    if ($worker.ExitCode -ne 0) { throw 'Isolated service check failed' }
    foreach ($path in @('Input','logs','temp','bin')) {
        if (Get-ChildItem "$root\$path" -File -Filter '*.png' -Recurse) { throw 'Image persisted' }
    }
    if ($step -ne 2) { throw 'Missing live fault injection' }
    if ($directoryId -ne (fsutil file queryfileid "$root\logs")) { throw 'Log directory changed' }
    if (-not [IO.File]::ReadAllText("$root\logs\system.log").StartsWith($prefix)) { throw 'Prefix changed' }
    $request = [IO.File]::ReadAllText("$root\temp\correlation")
    if (-not $request) { throw 'Missing request' }
    foreach ($stream in @('system','tool','audit','error')) {
        $lines = Get-Content "$root\logs\$stream.log"
        if (-not $lines -or -not ($lines -match 'RECOVERY')) { throw 'Missing recovery event' }
        if ($stream -ne 'system' -and -not ($lines -match [regex]::Escape($request))) { throw 'Request correlation failed' }
        if ($stream -eq 'system' -and (@($lines -match 'ROTATION_DUE').Count -lt 5 -or -not ($lines -match 'expired') -or -not ($lines -match 'cancelled'))) { throw 'Missing lifecycle event' }
        foreach ($line in $lines) {
            $event = ConvertFrom-Json $line
            if (-not $event.request_id -or $line -match 'synthetic-marker|iVBORw0KGgo|R1,10k|bom\.txt|outside-link|C:\\') {throw 'Journal contract failed'}
        }
    }
    if ((Get-Item "$root\check").CreationTimeUtc -ne $created -or [IO.File]::ReadAllText("$root\check\fixture") -ne 'marker appended') {
        throw 'Isolated ACL fixture changed'
    }
    if (-not (Select-String -Path "$root\logs\system.log" -Quiet -SimpleMatch 'PLATFORM_UNSUPPORTED')) {
        throw 'Missing platform warning'
    }
    if ((Get-Item "$root\shadow\audit.log").Length -ne 0) { throw 'Unexpected shadow write' }
    Write-Output 'Verified real UIA snapshot, edit search, set_text and read_text over MCP.'
    Write-Output 'MCP upload, CMD artifact, download, scaled JPEG, batch replay, UIA and physical edit verified.'
    Write-Output 'Windows trusted command and writable working directory rejection verified.'
    Write-Output 'Protected identity, date, storage and terminal simulations verified.'
    Write-Output 'Windows rotation, cancellation, expiry, correlation, recovery and rejected startup verified.'
    Write-Output 'Windows protected service, five policies, six OS denials and all four streams verified.'
} finally {
    Remove-LocalUser -SID $account.SID
    $secret.Dispose()
}
