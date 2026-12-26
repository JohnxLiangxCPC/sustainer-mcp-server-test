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
    $cfg = (Get-Content -Raw examples/windows.toml).Replace('C:\Fixture',$root).Replace('1048576','6').Replace(', "desktop.screen.capture"','')
    [IO.File]::WriteAllText("$root\config.toml", $cfg)
    Set-FixtureAcl "$root\config.toml" '(R)'
    foreach ($variant in @('none', 'disabled', 'x11', 'auto')) {
        $copy = $cfg.Replace('"filesystem.file.read"', '"filesystem.file.read", "desktop.screen.capture"')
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
    Copy-Item checks\pattern.ps1 "$root\bin\pattern.ps1"
    Copy-Item checks\windows-client.ps1 "$root\bin\client.ps1"
    $credential = [PSCredential]::new("$env:COMPUTERNAME\$name",$secret)
    $worker = Start-Process -FilePath "$env:SystemRoot\System32\WindowsPowerShell\v1.0\powershell.exe" -Credential $credential -WorkingDirectory "$root\bin" -ArgumentList @('-NoProfile','-NonInteractive','-File',"$root\bin\client.ps1") -PassThru
    if (-not $worker.WaitForExit(45000)) { throw 'Service fixture timed out' }
    if (Test-Path "$root\temp\denials") { Get-Content "$root\temp\denials" }
    if (Test-Path "$root\temp\status") { Get-Content "$root\temp\status" }
    if ($worker.ExitCode -ne 0) { throw 'Isolated service check failed' }
    foreach ($stream in @('system','tool','audit','error')) {
        $lines = Get-Content "$root\logs\$stream.log"
        if (-not $lines) { throw 'Empty stream' }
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
    Write-Output 'Windows protected service, five policies, six OS denials and all four streams verified.'
} finally {
    Remove-LocalUser -SID $account.SID
    $secret.Dispose()
}
