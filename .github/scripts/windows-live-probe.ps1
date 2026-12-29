#Requires -Version 7

<#
.SYNOPSIS
One stage of the Windows live desktop verification lane.

.DESCRIPTION
A live runner is also somebody's desktop. This lane borrows exactly one thing from it -- the
single named pipe one daemon at a time can hold -- and it borrows nothing else. It never
unregisters, rewrites, or repoints `Axon Windows Daemon`, the machine's own start-at-login
registration. The daemon under test runs from a scheduled task of the probe's own, and the
desktop's task is read, started, and otherwise left exactly where it was found.

That rule is not fastidiousness. The earlier probe registered the machine's task at a freshly
built binary under C:\ProgramData\Axon\live, and on 2026-08-08 Defender's behavioural detection
classified that binary as execution and persistence malware. Remediation quarantined the exe
mid-run; on an earlier detection it removed C:\Windows\System32\Tasks\Axon Windows Daemon and its
TaskCache registry keys as well. A registration that names a never-seen binary is a registration a
security product may delete, so the desktop's own must never name one. Every fresh CI build is a
never-seen binary.

The stages are separate steps so that the restore is reachable when the probe is not. Each is one
`ssh` call across the forced-command relay, and the restore step runs under `if: always()` -- which
a `finally` block inside a single remote call cannot substitute for, because a cancelled job kills
the `ssh` client and the remote shell with it.

  build    sweep leftovers, compile the CLI and daemon, copy both to the permanent probe path, and
           prove the CLI runs -- all before anything on this desktop is touched
  park     record what this desktop looks like, then stop its daemon so the pipe is free
  probe    register and start the probe's own task, prove the daemon answering is the one it
           started, and read a real window off the interactive desktop
  restore  remove everything the probe registered and give the desktop its daemon back, with a
           health round trip as the verdict

The stage bodies are driven against stubbed seams by scripts/test-windows-live-recovery.ps1, which
dot-sources this file. Anything that touches the machine therefore lives in a named function rather
than inline, and the entry point at the bottom runs only when this file is executed as a script.
#>

[CmdletBinding()]
param(
    [ValidateSet('build', 'park', 'probe', 'restore')]
    [string] $Stage,
    [switch] $KeyboardDiagnostic,
    [ValidateRange(1, 10)]
    [int] $KeyboardDiagnosticMaxTrials = 10,
    # Answers the two questions the Windows recording observer was designed against rather than
    # measured on: whether this process's own SendInput reaches its own low-level hook with its
    # dwExtraInfo stamp intact, and how deep the raw queue gets while enrichment reads UI
    # Automation for every event of a burst. Diagnostic only -- it records nothing and asserts
    # nothing about the recording routes.
    [switch] $RecordingDiagnostic,
    [ValidateRange(1, 2000)]
    [int] $RecordingDiagnosticBurst = 200
)

$ErrorActionPreference = 'Stop'
# The session-0 SSH relay can inherit an OEM console code page. Axon's native streams are UTF-8:
# decoding them as OEM corrupts application names before they become recording scopes, and
# re-encoding those corrupted names for the log can conceal the mismatch. Set both directions.
[Console]::OutputEncoding = [Text.UTF8Encoding]::new($false)
$OutputEncoding = [Text.UTF8Encoding]::new($false)

# Native command failures are read from $LASTEXITCODE at each call site rather than thrown, because
# the restore stage deliberately records one command's status instead of trusting it: whatever
# starts a daemon reports on starting it, and the health round trip is the verdict.
$PSNativeCommandUseErrorActionPreference = $false

# The machine's own registration, written by `axon-win daemon install` (TASK_NAME in
# rust/axon-win/src/lifecycle.rs). Named here only so this lane can read it and start it back.
$DesktopTaskName = 'Axon Windows Daemon'
# The probe's own, and deliberately a different name: a probe task Defender removes as persistence
# is a probe task, and `status`, `daemon restart`, and `daemon uninstall` cannot see it at all.
# It carries no trigger, so a logon during or after a run can never start the build under test as
# somebody's start-at-login daemon.
$ProbeTaskName = 'Axon Live Probe Daemon'
$ProbeBrowserTaskName = 'Axon Live Probe Browser'
$ProbeActivationTaskName = 'Axon Live Probe Prior Activation'
$ProbeForegroundTaskName = 'Axon Live Probe Foreground Sweep'
$ProbeKeyboardTaskName = 'Axon Live Probe Keyboard Diagnostic'
$ProbeRecordingTaskName = 'Axon Live Probe Recording Diagnostic'
$ProbeInputTaskName = 'Axon Live Probe Independent Input'
$LiveDirectory = 'C:\ProgramData\Axon\live'
# Outside the runner workspace on purpose: a running process locks its image on Windows, so a
# daemon started from the checkout survives its job and breaks the next checkout (AXN-38).
$ProbeCliExecutable = Join-Path $LiveDirectory 'axon-win.exe'
$ProbeDaemonExecutable = Join-Path $LiveDirectory 'axon-win-daemon.exe'
$StateFile = Join-Path $LiveDirectory 'park-state.json'
$RepositoryRoot = (Resolve-Path (Join-Path $PSScriptRoot '..\..')).Path
$BuildDirectory = Join-Path $RepositoryRoot 'rust\target\debug'
# Where a daemon this lane started can be running from. The sweep is scoped to these rather than to
# the process name so it can never reach the release the desktop user installed. The runner
# workspace is named literally as well as derived, so a daemon leaked by an older checkout is still
# in scope.
$ProbeRoots = @($LiveDirectory, $BuildDirectory, 'C:\actions-runner-axon\_work')

# How a branch asks the probe stage for a diagnostic instead of the standing acceptance.
#
# The SSH forced command on this machine passes exactly one thing -- the stage name, from a fixed
# allowlist of four (.github/scripts/windows-live-relay.cmd) -- so a switch on this script's
# parameter block cannot be reached from a workflow_dispatch. A committed marker can be: it travels
# with the branch, it is reviewable in the diff, and deleting it is what makes the acceptance run
# on a merging head unaffected by any measurement that came before. A file rather than an
# environment variable because the relay runs as the desktop user and inherits nothing from the job.
$DiagnosticMarkerPath = Join-Path $RepositoryRoot '.github\scripts\live-diagnostics.txt'

# Named rather than inline so scripts/test-windows-live-recovery.ps1 can shrink them; every one of
# them bounds a wait on a machine, and a scenario that has to sit through the real bound would be a
# scenario nobody adds.
$ReadinessTimeoutSeconds = 90
$PipeFreeTimeoutSeconds = 30
$ProcessDiscoveryTimeoutSeconds = 60
# How long one start of this desktop's own registration is given to produce a daemon that answers,
# and how many such starts the restore will make before it gives up. Three of them, because the
# machine underneath is somebody's desktop and can be busy for minutes at a time: on 2026-08-09 a
# background Windows servicing operation made this one 10 to 100 times slower for three minutes, and
# a restore with a single fallback start failed on a machine that answered a start in 40
# milliseconds four minutes later.
$RestoreTimeoutSeconds = 60
$RestoreStartAttempts = 3
# How long the park stage waits for a daemon that outlived its own shutdown request to be gone, and
# how many such requests it will make before calling that daemon stuck. `shutdown` carries a
# ten-second wait of its own (status::shutdown in rust/axon-win/src/main.rs) and reports a process
# slower than that as a failure, which is fail-fast behaviour worth keeping in the daemon and worth
# not believing here: on 2026-08-10 that wait expired on a runner that had just finished a cargo
# build, the process exited seconds later, and the lane went red while the desktop was healthy. The
# patience belongs in this lane for the same reason the restore's does.
$ParkStopTimeoutSeconds = 20
$ParkStopAttempts = 3
# How long a start waits for an instance of the task that has not finished. A start issued in that
# window is discarded rather than queued, so waiting is the only thing that makes the next one real.
$TaskInstanceTimeoutSeconds = 30

#region seams -- everything below this line that touches the machine

function Write-Note {
    <# Every human-readable line this lane emits.

    A function rather than `Write-Output` because these lines are a log, not a return value: a stage
    helper that both reports and answers would otherwise hand its caller the report as part of the
    answer. It is also the seam the recovery harness reads what each scenario said through. #>
    param([Parameter(Mandatory)][string] $Message)

    Write-Host $Message
}

function Invoke-KeyboardDiagnostic {
    param([Parameter(Mandatory)][int] $TargetProcessId, [Parameter(Mandatory)][int] $MaxTrials)
    $resultPath = Join-Path $LiveDirectory 'keyboard-diagnostic.json'
    try {
        Remove-ProbeKeyboardResult -ResultPath $resultPath
        Register-ProbeKeyboardTask -TargetProcessId $TargetProcessId -MaxTrials $MaxTrials -ResultPath $resultPath
        Start-ProbeKeyboardTask
        $run = Wait-ForProbeKeyboardTask -ResultPath $resultPath
        if ($run.exitCode -ne 0) { throw "keyboard diagnostic exited $($run.exitCode): $($run.stderr)" }
        $payload = $run.payload
        if ($null -eq $payload -or $payload.schemaVersion -ne 'keyboard-diagnostic-v1') {
            throw 'keyboard diagnostic returned no keyboard-diagnostic-v1 payload'
        }

        $trials = @($payload.trials)
        if ($trials.Count -lt 1 -or $trials.Count -gt $MaxTrials) {
            throw "keyboard diagnostic returned $($trials.Count) trials outside the declared 1..$MaxTrials bound"
        }
        if ($null -eq $payload.target.identity -or $null -eq $payload.finalForeground.identity) {
            throw 'keyboard diagnostic omitted target or final foreground PID identity'
        }
        foreach ($identity in @($payload.target.identity, $payload.finalForeground.identity)) {
            if ([string]::IsNullOrWhiteSpace([string]$identity.executablePath) -or
                $null -eq $identity.parentProcessId -or $null -eq $identity.sessionId -or
                [string]::IsNullOrWhiteSpace([string]$identity.integrityLevel) -or
                $null -eq $identity.window.className -or $null -eq $identity.window.title) {
                throw 'keyboard diagnostic returned incomplete process, window, or task identity'
            }
        }
        foreach ($trial in $trials) {
            if ($null -eq $trial.foregroundBefore.identity -or @($trial.timeline).Count -eq 0) {
                throw "keyboard diagnostic trial $($trial.index) omitted foreground identity or timeline"
            }
            if ($trial.hook.valid -ne $true -or $trial.hook.sentinelObserved -ne $true) {
                throw "keyboard diagnostic trial $($trial.index) has invalid low-level-hook evidence"
            }
            if ($trial.setup.pageFocusRestored -ne $true -or $trial.setup.topLevelFocusRepaired -ne $true -or
                $trial.focus.before.classification -ne 'page') {
                throw "keyboard diagnostic trial $($trial.index) did not restore independent page focus before Ctrl+L"
            }
            if ($null -eq $trial.focus.before.classification -or $null -eq $trial.focus.after.classification -or
                $null -eq $trial.focus.ctrlLTransitionObserved -or $null -eq $trial.page.outcome) {
                throw "keyboard diagnostic trial $($trial.index) omitted its UI Automation focus outcome"
            }
            if ($trial.experiment -eq 'baseline') {
                $ctrlL = @($trial.dispatches | Where-Object intent -eq 'ctrl+l')
                if ($ctrlL.Count -ne 1 -or [int]$ctrlL[0].ordinal -ne 1) {
                    throw "keyboard diagnostic baseline trial $($trial.index) emitted $($ctrlL.Count) Ctrl+L dispatches; exactly one is required"
                }
            }
        }
        if ($payload.cleanup.hookRemoved -ne $true) {
            throw 'keyboard diagnostic did not prove hook cleanup'
        }
        if ($payload.cleanup.observerWindowCreated -ne $false -or $null -ne $payload.cleanup.observerWindowDestroyed) {
            throw 'keyboard diagnostic reported dishonest observer-window cleanup'
        }
        $payload
    }
    finally {
        Unregister-ProbeKeyboardTask
        Remove-ProbeKeyboardResult -ResultPath $resultPath
    }
}

function Register-ProbeKeyboardTask {
    param(
        [Parameter(Mandatory)][int] $TargetProcessId,
        [Parameter(Mandatory)][int] $MaxTrials,
        [Parameter(Mandatory)][string] $ResultPath
    )
    $escapedExecutable = $ProbeCliExecutable.Replace("'", "''")
    $escapedResultPath = $ResultPath.Replace("'", "''")
    $escapedTemporaryPath = ("$ResultPath.tmp").Replace("'", "''")
    $command = @"
`$start = [System.Diagnostics.ProcessStartInfo]::new()
`$start.FileName = '$escapedExecutable'
`$start.Arguments = 'probe keyboard-diagnostic $TargetProcessId --max-trials $MaxTrials --task-name AxonLiveProbeKeyboardDiagnostic'
`$start.UseShellExecute = `$false
`$start.RedirectStandardOutput = `$true
`$start.RedirectStandardError = `$true
`$process = [System.Diagnostics.Process]::Start(`$start)
`$stdoutTask = `$process.StandardOutput.ReadToEndAsync()
`$stderrTask = `$process.StandardError.ReadToEndAsync()
`$process.WaitForExit()
`$stdout = `$stdoutTask.Result
`$stderr = `$stderrTask.Result
`$payload = `$null
if (`$process.ExitCode -eq 0) { `$payload = `$stdout | ConvertFrom-Json }
@{ stdout = `$stdout; stderr = `$stderr; exitCode = `$process.ExitCode; payload = `$payload } | ConvertTo-Json -Compress -Depth 100 | Set-Content -LiteralPath '$escapedTemporaryPath' -Encoding utf8
Move-Item -LiteralPath '$escapedTemporaryPath' -Destination '$escapedResultPath' -Force
"@
    $encodedCommand = [Convert]::ToBase64String([Text.Encoding]::Unicode.GetBytes($command))
    $action = New-ScheduledTaskAction -Execute 'powershell.exe' -Argument "-NoProfile -NonInteractive -EncodedCommand $encodedCommand"
    $principal = New-ScheduledTaskPrincipal -UserId $env:USERNAME -LogonType Interactive
    Register-ScheduledTask -TaskName $ProbeKeyboardTaskName -Action $action -Principal $principal -Force | Out-Null
}

function Start-ProbeKeyboardTask {
    Start-ScheduledTask -TaskName $ProbeKeyboardTaskName
}

function Wait-ForProbeKeyboardTask {
    param([Parameter(Mandatory)][string] $ResultPath)
    $timer = [System.Diagnostics.Stopwatch]::StartNew()
    do {
        if (Test-Path -LiteralPath $ResultPath) {
            return Get-Content -LiteralPath $ResultPath -Raw | ConvertFrom-Json
        }
        $task = Get-ScheduledTask -TaskName $ProbeKeyboardTaskName -ErrorAction SilentlyContinue
        if ($null -eq $task) { throw 'the keyboard diagnostic task disappeared before reporting its result' }
        Wait-Tick
    } while ($timer.Elapsed.TotalSeconds -lt $ProcessDiscoveryTimeoutSeconds)
    throw 'the keyboard diagnostic task did not report completion before the timeout'
}

function Unregister-ProbeKeyboardTask {
    Unregister-ScheduledTask -TaskName $ProbeKeyboardTaskName -Confirm:$false -ErrorAction SilentlyContinue
}

function Remove-ProbeKeyboardResult {
    param([Parameter(Mandatory)][string] $ResultPath)
    Remove-Item -LiteralPath $ResultPath, "$ResultPath.tmp" -Force -ErrorAction SilentlyContinue
}

function Get-RequestedDiagnostic {
    <# Which diagnostic this branch asks the probe stage to run instead of the acceptance.

    A seam because it reads a file, which is a machine touch however small: the recovery harness is
    right to insist, since a stage reaching disk directly is exactly how one would reach the rest of
    a real desktop. Empty on the standing lane, which has no marker committed. #>
    if (-not (Test-Path -LiteralPath $DiagnosticMarkerPath)) { return '' }
    (Get-Content -LiteralPath $DiagnosticMarkerPath -Raw).Trim()
}

function Invoke-RecordingDiagnostic {
    <# The two measurements the Windows observer's design rests on.

    Run through the same scheduled-task relay as the keyboard diagnostic and for the same reason:
    low-level hooks and SendInput only mean anything on the interactive desktop, and an ssh session
    lands in session 0 where every answer would be a false negative. #>
    param([Parameter(Mandatory)][int] $Burst)
    $resultPath = Join-Path $LiveDirectory 'recording-diagnostic.json'
    try {
        Remove-ProbeRecordingResult -ResultPath $resultPath
        Register-ProbeRecordingTask -Burst $Burst -ResultPath $resultPath
        Start-ScheduledTask -TaskName $ProbeRecordingTaskName
        $run = Wait-ForProbeRecordingTask -ResultPath $resultPath
        if ($run.exitCode -ne 0) { throw "recording diagnostic exited $($run.exitCode): $($run.stderr)" }
        $payload = $run.payload
        if ($null -eq $payload -or $payload.schemaVersion -ne 'recording-diagnostic-v2') {
            throw 'recording diagnostic returned no recording-diagnostic-v2 payload'
        }

        # Emitted before it is judged, deliberately. A measurement that reached this machine is
        # expensive to obtain and must survive a disagreement about what it means -- including a
        # bug in the checks below, which is exactly how the first v2 run lost its wheel numbers.
        Write-Note "recording diagnostic: $($payload | ConvertTo-Json -Compress -Depth 100)"

        # This stage asserts validity, never outcome. The point of a measurement is to be able to
        # be surprised by it, so a deep queue or an unobservable self-delivery is a finding and
        # passes; but a run that measured nothing must not be reportable as a reassuring result.
        if ([int]$payload.selfDelivery.unstampedSeenByOwnHook -lt 1) {
            throw 'the low-level hook observed none of the unstamped input posted beside it; the measurement is invalid rather than negative'
        }
        # `$measured`, not `$burst`: PowerShell variable names are case-insensitive, so a loop
        # variable named `$burst` is the `[int] $Burst` parameter of this function and binding an
        # object to it fails the conversion rather than the comparison.
        foreach ($measured in @($payload.queueDepth.bursts)) {
            if ($measured.measurementValid -ne $true) {
                throw "the $($measured.path) burst produced no enriched events, so its queue depth measures nothing; the burst is not reaching the read path"
            }
        }
        $payload
    }
    finally {
        Unregister-ScheduledTask -TaskName $ProbeRecordingTaskName -Confirm:$false -ErrorAction SilentlyContinue
        Remove-ProbeRecordingResult -ResultPath $resultPath
    }
}

function Invoke-OneRecording {
    <# One recording session, from `recording.start` to the authored artifact. #>
    param(
        [Parameter(Mandatory)] $Scope,
        [Parameter(Mandatory)][int] $X,
        [Parameter(Mandatory)][int] $Y,
        [Parameter(Mandatory)][string] $Text,
        [Parameter(Mandatory)][int] $ActivateProcessId
    )
    $started = Invoke-AxonRpc -Method 'recording.start' -Params @{ scope = $Scope.value }
    if ($null -ne $started.error -or $started.result.recording -ne $true) {
        throw "recording.start refused for scope $($Scope.label): $($started | ConvertTo-Json -Compress -Depth 20)"
    }
    Write-Note "recording [$($Scope.label)] started: $($started.result | ConvertTo-Json -Compress -Depth 20)"

    $stopped = $null
    try {
        $inputTimer = [Diagnostics.Stopwatch]::StartNew()
        $posted = Invoke-ProbeIndependentInput -X $X -Y $Y -Text $Text -ActivateProcessId $ActivateProcessId
        $inputTimer.Stop()
        Write-Note "recording [$($Scope.label)] independent input: $($posted | ConvertTo-Json -Compress -Depth 20)"
        Write-Note "recording [$($Scope.label)] independent input task elapsedMs=$($inputTimer.ElapsedMilliseconds)"
        # Checked rather than trusted: `""` inside a here-string is two literal quotes and not an
        # escaped one, so an earlier helper command line truncated this burst at its first space
        # and still reported success. A burst that typed one word would quietly weaken every
        # assertion downstream of it.
        if ([string]$posted.typed -ne $Text) {
            throw "the independent helper typed '$($posted.typed)' rather than '$Text'"
        }
        # The enrichment thread reads UI Automation for every event behind the hook, so events are
        # not necessarily authored by the time the helper's own process has exited.
        Wait-BrowserTransition

        $status = Invoke-AxonRpc -Method 'recording.status'
        Write-Note "recording [$($Scope.label)] status: $($status.result | ConvertTo-Json -Compress -Depth 20)"
        if ($status.result.recording -ne $true) {
            throw 'recording.status did not report an active session while one was running'
        }
    }
    finally {
        $drainTimer = [Diagnostics.Stopwatch]::StartNew()
        $stopped = Invoke-AxonRpc -Method 'recording.stop'
        $drainTimer.Stop()
        Write-Note "recording [$($Scope.label)] stop and enrichment drain elapsedMs=$($drainTimer.ElapsedMilliseconds)"
    }
    if ($null -ne $stopped.error) {
        throw "recording.stop failed for scope $($Scope.label): $($stopped | ConvertTo-Json -Compress -Depth 20)"
    }
    Write-Note "recording [$($Scope.label)] stopped: actionCount=$($stopped.result.actionCount)"
    Write-Note "recording [$($Scope.label)] script:`n$([string]$stopped.result.script)"
    [pscustomobject]@{
        Label = $Scope.label
        actionCount = [int]$stopped.result.actionCount
        stopped = $stopped
    }
}

function Invoke-RecordingAcceptance {
    <# Records real third-party input through the shipping routes, then replays what it authored.

    This is the acceptance for `observeGlobalInput` on Windows, and every step of it is chosen so
    that passing means the capability works rather than that the harness agreed with itself. The
    input comes from another process; the assertions are on the authored artifact rather than on
    the observer's own report of itself; and the artifact is replayed against the same live page to
    prove the targets it recorded still resolve. #>
    param(
        [Parameter(Mandatory)] $Browser,
        [Parameter(Mandatory)][string] $BrowserApp
    )

    # Navigate to the one probe page carrying both a field and a link. The Ctrl+L/text/Return
    # gesture is the one the foreground acceptance above has already proved on this desktop.
    foreach ($call in @(
            @{ key = 'ctrl+l' }, @{ text = $Browser.RecordUrl }, @{ key = 'Return' })) {
        $arguments = $call + @{ deliveryPolicy = 'foregroundPermitted' }
        $response = Invoke-AxonMcp -Request (@{
            jsonrpc = '2.0'; id = 1; method = 'tools/call'
            params = @{ name = 'keyboard'; arguments = $arguments }
        } | ConvertTo-Json -Compress -Depth 10)
        if ($response.result.isError -ne $false -or
            $response.result.structuredContent.dispatchSuccess -ne $true) {
            throw "recording acceptance could not navigate to the recording page: $($response | ConvertTo-Json -Compress -Depth 20)"
        }
        Wait-BrowserTransition
    }

    # `frames = $true` is load-bearing: `format_snapshot_with_redaction` strips every node's frame
    # from a `look` response unless it is asked for, and this stage needs a screen point to post an
    # independent click at.
    $lookRequest = @{ jsonrpc = '2.0'; id = 1; method = 'tools/call'; params = @{
        name = 'look'; arguments = @{
            app = $BrowserApp; depth = 12; screenshot = $false; frames = $true
        }
    } } | ConvertTo-Json -Compress -Depth 10
    $look = Invoke-AxonMcp -Request $lookRequest
    $captured = $look.result.structuredContent
    $root = @($captured.app.windows | ForEach-Object root | Select-Object -First 1)
    if ($root.Count -ne 1 -or
        ($captured | ConvertTo-Json -Compress -Depth 100) -notmatch 'Axon Recording Probe') {
        throw 'the recording page did not load in the targeted Edge window'
    }

    # The name the daemon gives this application, read back from the capture rather than assumed.
    # A recording is scoped by that name and writes it into the artifact's `app` field, so if this
    # string and the observer's disagreed the session would record nothing at all -- which is
    # exactly the shape of the macOS failure in axn/207, and worth catching here rather than as an
    # empty artifact.
    $recordedAppName = [string]$captured.app.name
    Write-Note ("recording capture identity: " + (Format-ProbeCodePoints $recordedAppName))
    if (-not $recordedAppName.StartsWith((Get-RecordingProbeTitle), [StringComparison]::Ordinal)) {
        throw ("the captured Edge title did not preserve the Unicode fixture title: expected prefix " +
            (Format-ProbeCodePoints (Get-RecordingProbeTitle)) + '; actual ' +
            (Format-ProbeCodePoints $recordedAppName))
    }

    # `identifier` is the DOM id, which Chromium does publish as the UI Automation AutomationId.
    # Note that `name` on a `look` node is the daemon's semantic name (a slug), not the accessible
    # text -- the accessible text is `title`/`label` -- which is why the target below addresses the
    # field by `name` while this search matches on `identifier`.
    $fields = @(Find-ProbeNodes -Root $root[0] -Predicate {
        param($node) $node.identifier -eq 'note' -and $null -ne $node.frame
    })
    if ($fields.Count -ne 1) {
        # The tree, not just the count. A live capture is expensive to obtain and this is the one
        # place that can say what the page actually exposed.
        $edits = @(Find-ProbeNodes -Root $root[0] -Predicate { param($node) $node.role -eq 'Edit' } |
            ForEach-Object { @{ role = $_.role; name = $_.name; title = $_.title; identifier = $_.identifier; frame = $_.frame } })
        throw ("the recording page exposed $($fields.Count) Edit controls with automation id 'note' and a frame; " +
            "Edit controls present: $($edits | ConvertTo-Json -Compress -Depth 5)")
    }
    $frame = $fields[0].frame
    $pointX = [int]([math]::Round($frame.x + $frame.width / 2))
    $pointY = [int]([math]::Round($frame.y + $frame.height / 2))
    $typed = 'axon recorded this'

    # Recorded twice, under both scopes, and the pairing is the diagnosis rather than belt and
    # braces. Everything from the hook to the authored artifact is common to both; the only thing
    # `application` adds is `RecordedAppIdentity::matches_runtime` comparing the name the observer
    # reads for an event against the name the caller scoped by. So an unscoped run that records and
    # a scoped run that does not is an identity disagreement and nothing else -- which is the
    # axn/207 failure shape -- while both coming back empty is the observer or the evidence path.
    # Reading that distinction off one run is worth the second recording on a bench this slow.
    $fieldName = [string]$fields[0].name
    if ([string]::IsNullOrWhiteSpace($fieldName)) {
        throw 'the recording page field exposed no semantic name to address it by'
    }
    $recordings = @()
    foreach ($scope in @(
            @{ label = 'allApplications'; value = @{ scope = 'allApplications' } },
            @{ label = "application '$recordedAppName'"
               value = @{ scope = 'application'; app = @{ name = $recordedAppName } } })) {
        # Empty the field first. Each recording types into it, and a second burst landing in a
        # field that still holds the first one's text is recorded faithfully as the interleaving
        # the caret actually produced -- which is correct behaviour and an unreadable artifact.
        [void](Invoke-AxonRpc -Method 'type' -Params @{
            target = @{ app = $BrowserApp; name = $fieldName }; value = ''
        })
        $recordings += Invoke-OneRecording -Scope $scope -X $pointX -Y $pointY -Text $typed `
            -ActivateProcessId ([int]$Browser.ProcessId)
    }

    foreach ($recording in $recordings) {
        $label = $recording.Label
        $script = [string]$recording.stopped.result.script
        if ($script -notmatch 'locator:') {
            throw "recording [$label] authored no semantic target with a locator"
        }
        foreach ($stateful in @('frame:', 'nearbyText:')) {
            if ($script -match $stateful) {
                throw "recording [$label] persisted state-pinning field '$stateful'"
            }
        }

        # Delivery policy belongs to the replaying caller, not to the recorded artifact.
        $replayable = ($script -split "`n" | ForEach-Object {
            $_
            if ($_ -match '^\s+tool:') { '  deliveryPolicy: foregroundPermitted' }
        }) -join "`n"
        $scriptPath = Join-Path $LiveDirectory 'recording-acceptance.axn'
        Set-Content -LiteralPath $scriptPath -Encoding utf8 -Value $replayable
        try {
            $dryBatch = $null
            foreach ($dryRun in @($true, $false)) {
                $replay = Invoke-AxonMcp -Request (@{
                    jsonrpc = '2.0'; id = 1; method = 'tools/call'
                    params = @{
                        name = 'run'
                        # Default options: a dispatched click with no postcondition must not
                        # halt the replay, so every recorded action reaches the trace.
                        arguments = @{ path = $scriptPath; dryRun = $dryRun }
                    }
                } | ConvertTo-Json -Compress -Depth 10)
                $batch = $replay.result.structuredContent.batch
                Write-Note "recording [$label] replay dryRun=$dryRun : $($batch | ConvertTo-Json -Compress -Depth 30)"
                if ($replay.result.isError -ne $false -or $null -eq $batch) {
                    throw "recording [$label] replay dryRun=$dryRun errored: $($replay | ConvertTo-Json -Compress -Depth 30)"
                }
                if ($dryRun) {
                    Assert-RecordingDryRun -Batch $batch -ActionCount $recording.actionCount `
                        -AppName $recordedAppName -Text $typed -Label $label
                    $dryBatch = $batch
                }
                else {
                    Assert-RecordingReplay -Batch $batch -DryBatch $dryBatch -Label $label
                }
                Wait-BrowserTransition
            }
        }
        finally {
            Remove-Item -LiteralPath $scriptPath -Force -ErrorAction SilentlyContinue
        }
    }

    # The other half of the artifact story: `save` exports a slice of live action history as a
    # runnable script. History is routed per request by the `_session` parameter that shared core
    # strips before persisting (`axon-core/src/history.rs`, `ActionHistoryStore::context`), so
    # requests arriving on separate pipe connections still land in one session and no held
    # connection is needed. It goes over the pipe rather than the MCP facade because that facade
    # validates tool arguments strictly and `_session` is not one of them.
    $sessionId = "axn225-acceptance-$([guid]::NewGuid().ToString('N').Substring(0, 8))"
    $savedValue = 'axon saved this'
    $typed = Invoke-AxonRpc -Method 'type' -Params @{
        _session = $sessionId
        target = @{ app = $BrowserApp; name = $fieldName }
        value = $savedValue
    }
    # `dispatchSuccess` rather than `success`, and the difference is deliberate. What this leg needs
    # is an action in the session's history, which a dispatched action is. Whether Chromium's
    # ValuePattern had propagated to the value this daemon read back a moment later is a question
    # about that provider, not about `save`, and coupling the two would make this leg fail for a
    # reason it is not measuring. The verification is reported either way.
    Write-Note "history-session type verification: $($typed.result.verification | ConvertTo-Json -Compress -Depth 10)"
    if ($null -ne $typed.error -or $typed.result.dispatchSuccess -ne $true) {
        throw "the history-session type action did not dispatch: $($typed | ConvertTo-Json -Compress -Depth 20)"
    }

    $saved = Invoke-AxonRpc -Method 'save' -Params @{ sessionId = $sessionId }
    if ($null -ne $saved.error) {
        throw "save failed for session '$sessionId': $($saved | ConvertTo-Json -Compress -Depth 20)"
    }
    $savedScript = [string]$saved.result.script
    Write-Note "save actionCount=$($saved.result.actionCount) recordCount=$($saved.result.recordCount)"
    Write-Note "saved script:`n$savedScript"
    # An empty slice is the failure this leg exists to catch. A `save` that exported nothing would
    # satisfy every assertion phrased as "nothing wrong appeared", which is why the count is
    # asserted before the contents are.
    if ([int]$saved.result.actionCount -lt 1) {
        throw 'save exported an empty slice for a session that had just performed an action'
    }
    if ($savedScript -notmatch [regex]::Escape($savedValue)) {
        throw 'the saved slice does not contain the action that was performed in its session'
    }
    if ($savedScript -notmatch 'locator:') {
        throw 'the saved slice carries no durable locator'
    }
    foreach ($stateful in @('frame:', 'nearbyText:')) {
        if ($savedScript -match $stateful) {
            throw "the saved locator persisted state-pinning field '$stateful'"
        }
    }

    $savedPath = Join-Path $LiveDirectory 'recording-acceptance-saved.axn'
    Set-Content -LiteralPath $savedPath -Encoding utf8 -Value $savedScript
    try {
        $replaySaved = Invoke-AxonMcp -Request (@{
            jsonrpc = '2.0'; id = 1; method = 'tools/call'
            params = @{ name = 'run'; arguments = @{ path = $savedPath; dryRun = $false } }
        } | ConvertTo-Json -Compress -Depth 10)
        Write-Note "saved-slice replay: $($replaySaved.result.structuredContent | ConvertTo-Json -Compress -Depth 30)"
        if ($replaySaved.result.isError -ne $false) {
            throw "replaying the saved slice failed: $($replaySaved | ConvertTo-Json -Compress -Depth 30)"
        }
    }
    finally {
        Remove-Item -LiteralPath $savedPath -Force -ErrorAction SilentlyContinue
    }
    Write-Note 'recording acceptance verified: independent input recorded, authored with semantic targets, replayed, saved, and replayed again'
}

function Register-ProbeRecordingTask {
    param(
        [Parameter(Mandatory)][int] $Burst,
        [Parameter(Mandatory)][string] $ResultPath
    )
    $escapedExecutable = $ProbeCliExecutable.Replace("'", "''")
    $escapedResultPath = $ResultPath.Replace("'", "''")
    $escapedTemporaryPath = ("$ResultPath.tmp").Replace("'", "''")
    $command = @"
`$start = [System.Diagnostics.ProcessStartInfo]::new()
`$start.FileName = '$escapedExecutable'
`$start.Arguments = 'probe recording-diagnostic --burst $Burst'
`$start.UseShellExecute = `$false
`$start.RedirectStandardOutput = `$true
`$start.RedirectStandardError = `$true
`$process = [System.Diagnostics.Process]::Start(`$start)
`$stdoutTask = `$process.StandardOutput.ReadToEndAsync()
`$stderrTask = `$process.StandardError.ReadToEndAsync()
`$process.WaitForExit()
`$stdout = `$stdoutTask.Result
`$stderr = `$stderrTask.Result
`$payload = `$null
if (`$process.ExitCode -eq 0) { `$payload = `$stdout | ConvertFrom-Json }
@{ stdout = `$stdout; stderr = `$stderr; exitCode = `$process.ExitCode; payload = `$payload } | ConvertTo-Json -Compress -Depth 100 | Set-Content -LiteralPath '$escapedTemporaryPath' -Encoding utf8
Move-Item -LiteralPath '$escapedTemporaryPath' -Destination '$escapedResultPath' -Force
"@
    $encodedCommand = [Convert]::ToBase64String([Text.Encoding]::Unicode.GetBytes($command))
    $action = New-ScheduledTaskAction -Execute 'powershell.exe' -Argument "-NoProfile -NonInteractive -EncodedCommand $encodedCommand"
    $principal = New-ScheduledTaskPrincipal -UserId $env:USERNAME -LogonType Interactive
    Register-ScheduledTask -TaskName $ProbeRecordingTaskName -Action $action -Principal $principal -Force | Out-Null
}

function Wait-ForProbeRecordingTask {
    param([Parameter(Mandatory)][string] $ResultPath)
    $timer = [System.Diagnostics.Stopwatch]::StartNew()
    do {
        if (Test-Path -LiteralPath $ResultPath) {
            return Get-Content -LiteralPath $ResultPath -Raw | ConvertFrom-Json
        }
        $task = Get-ScheduledTask -TaskName $ProbeRecordingTaskName -ErrorAction SilentlyContinue
        if ($null -eq $task) { throw 'the recording diagnostic task disappeared before reporting its result' }
        Wait-Tick
    } while ($timer.Elapsed.TotalSeconds -lt $ProcessDiscoveryTimeoutSeconds)
    throw 'the recording diagnostic task did not report completion before the timeout'
}

function Remove-ProbeRecordingResult {
    param([Parameter(Mandatory)][string] $ResultPath)
    Remove-Item -LiteralPath $ResultPath, "$ResultPath.tmp" -Force -ErrorAction SilentlyContinue
}

function Invoke-ProbeIndependentInput {
    <# Posts a click and a typed burst from a process that is not the daemon.

    Independence is the whole point rather than a detail of the harness. The observer excludes
    input this process posted, marked per event with a process-derived stamp, so input the daemon
    itself produced could not appear in its own recording no matter how correct the recorder is.
    A second `axon-win.exe` carries a different stamp and is therefore genuine third-party input --
    the Windows shape of the independent helper the macOS bench acceptance needed for the same
    reason. It goes through the scheduled-task relay because it must land on the interactive
    desktop, like every other input this lane posts. #>
    param(
        [Parameter(Mandatory)][int] $X,
        [Parameter(Mandatory)][int] $Y,
        [Parameter(Mandatory)][string] $Text,
        [Parameter(Mandatory)][int] $ActivateProcessId
    )
    $resultPath = Join-Path $LiveDirectory 'independent-input.json'
    try {
        Remove-Item -LiteralPath $resultPath, "$resultPath.tmp" -Force -ErrorAction SilentlyContinue
        $escapedExecutable = $ProbeCliExecutable.Replace("'", "''")
        $escapedResultPath = $resultPath.Replace("'", "''")
        $escapedTemporaryPath = ("$resultPath.tmp").Replace("'", "''")
        $escapedText = $Text.Replace("'", "''")
        $command = @"
# Bring the target forward before posting. The task host's own console window opens on top of
# whatever was there, and a click aimed at a point computed from a capture taken beforehand then
# lands on this console instead -- which is exactly what happened, and the recording faithfully
# reported a click on `powershell.exe`.
`$start = [System.Diagnostics.ProcessStartInfo]::new()
`$start.FileName = '$escapedExecutable'
`$start.Arguments = 'probe post-input $X $Y "$escapedText" --activate $ActivateProcessId'
`$start.UseShellExecute = `$false
`$start.RedirectStandardOutput = `$true
`$start.RedirectStandardError = `$true
`$process = [System.Diagnostics.Process]::Start(`$start)
`$stdoutTask = `$process.StandardOutput.ReadToEndAsync()
`$stderrTask = `$process.StandardError.ReadToEndAsync()
`$process.WaitForExit()
`$stdout = `$stdoutTask.Result
`$stderr = `$stderrTask.Result
`$payload = `$null
if (`$process.ExitCode -eq 0) { `$payload = `$stdout | ConvertFrom-Json }
@{ stdout = `$stdout; stderr = `$stderr; exitCode = `$process.ExitCode; payload = `$payload } | ConvertTo-Json -Compress -Depth 100 | Set-Content -LiteralPath '$escapedTemporaryPath' -Encoding utf8
Move-Item -LiteralPath '$escapedTemporaryPath' -Destination '$escapedResultPath' -Force
"@
        $encodedCommand = [Convert]::ToBase64String([Text.Encoding]::Unicode.GetBytes($command))
        # `-WindowStyle Hidden` because this task's host window would otherwise sit on top of the
        # window the click is aimed at, and a hidden window cannot be clicked by accident.
        $action = New-ScheduledTaskAction -Execute 'powershell.exe' -Argument "-NoProfile -NonInteractive -WindowStyle Hidden -EncodedCommand $encodedCommand"
        $principal = New-ScheduledTaskPrincipal -UserId $env:USERNAME -LogonType Interactive
        Register-ScheduledTask -TaskName $ProbeInputTaskName -Action $action -Principal $principal -Force | Out-Null
        Start-ScheduledTask -TaskName $ProbeInputTaskName
        $timer = [System.Diagnostics.Stopwatch]::StartNew()
        do {
            if (Test-Path -LiteralPath $resultPath) {
                $run = Get-Content -LiteralPath $resultPath -Raw | ConvertFrom-Json
                if ($run.exitCode -ne 0) {
                    throw "independent input exited $($run.exitCode): $($run.stderr)"
                }
                if ($null -eq $run.payload -or $run.payload.schemaVersion -ne 'post-input-v1') {
                    throw 'independent input returned no post-input-v1 payload'
                }
                return $run.payload
            }
            $task = Get-ScheduledTask -TaskName $ProbeInputTaskName -ErrorAction SilentlyContinue
            if ($null -eq $task) { throw 'the independent input task disappeared before reporting' }
            Wait-Tick
        } while ($timer.Elapsed.TotalSeconds -lt $ProcessDiscoveryTimeoutSeconds)
        throw 'the independent input task did not report completion before the timeout'
    }
    finally {
        Unregister-ScheduledTask -TaskName $ProbeInputTaskName -Confirm:$false -ErrorAction SilentlyContinue
        Remove-Item -LiteralPath $resultPath, "$resultPath.tmp" -Force -ErrorAction SilentlyContinue
    }
}

function Register-ProbeForegroundTask {
    param([Parameter(Mandatory)][int] $TargetProcessId, [Parameter(Mandatory)][string] $ResultPath)
    $escapedExecutable = $ProbeCliExecutable.Replace("'", "''")
    $escapedResultPath = $ResultPath.Replace("'", "''")
    $escapedTemporaryPath = ("$ResultPath.tmp").Replace("'", "''")
    $command = @"
`$start = [System.Diagnostics.ProcessStartInfo]::new()
`$start.FileName = '$escapedExecutable'
# The Interactive task intentionally uses Windows PowerShell 5.1. Its .NET Framework
# ProcessStartInfo has Arguments but not the newer ArgumentList collection.
`$start.Arguments = 'probe foreground $TargetProcessId'
`$start.UseShellExecute = `$false
`$start.RedirectStandardOutput = `$true
`$start.RedirectStandardError = `$true
`$process = [System.Diagnostics.Process]::Start(`$start)
`$stdoutTask = `$process.StandardOutput.ReadToEndAsync()
`$stderrTask = `$process.StandardError.ReadToEndAsync()
`$process.WaitForExit()
`$stdout = `$stdoutTask.Result
`$stderr = `$stderrTask.Result
`$result = `$null
if (`$process.ExitCode -eq 0) { `$result = `$stdout | ConvertFrom-Json }
@{ stdout = `$stdout; stderr = `$stderr; exitCode = `$process.ExitCode; result = `$result } | ConvertTo-Json -Compress -Depth 100 | Set-Content -LiteralPath '$escapedTemporaryPath' -Encoding utf8
Move-Item -LiteralPath '$escapedTemporaryPath' -Destination '$escapedResultPath' -Force
"@
    $encodedCommand = [Convert]::ToBase64String([Text.Encoding]::Unicode.GetBytes($command))
    $action = New-ScheduledTaskAction -Execute 'powershell.exe' -Argument "-NoProfile -NonInteractive -EncodedCommand $encodedCommand"
    $principal = New-ScheduledTaskPrincipal -UserId $env:USERNAME -LogonType Interactive
    Register-ScheduledTask -TaskName $ProbeForegroundTaskName -Action $action -Principal $principal -Force | Out-Null
}

function Start-ProbeForegroundTask {
    Start-ScheduledTask -TaskName $ProbeForegroundTaskName
}

function Wait-ForProbeForegroundTask {
    param([Parameter(Mandatory)][string] $ResultPath)
    $timer = [System.Diagnostics.Stopwatch]::StartNew()
    do {
        if (Test-Path -LiteralPath $ResultPath) {
            return Get-Content -LiteralPath $ResultPath -Raw | ConvertFrom-Json
        }
        $task = Get-ScheduledTask -TaskName $ProbeForegroundTaskName -ErrorAction SilentlyContinue
        if ($null -eq $task) { throw 'the foreground probe task disappeared before reporting its result' }
        Wait-Tick
    } while ($timer.Elapsed.TotalSeconds -lt $ProcessDiscoveryTimeoutSeconds)
    throw 'the foreground probe task did not report completion before the timeout'
}

function Unregister-ProbeForegroundTask {
    Unregister-ScheduledTask -TaskName $ProbeForegroundTaskName -Confirm:$false -ErrorAction SilentlyContinue
}

function Register-ProbeBrowserTask {
    param(
        [Parameter(Mandatory)][string] $EdgeExecutable,
        [Parameter(Mandatory)][string] $ProfilePath,
        [Parameter(Mandatory)][string] $InitialUrl
    )

    $action = New-ScheduledTaskAction -Execute $EdgeExecutable -Argument (
        "--new-window --no-first-run --disable-sync --user-data-dir=`"$ProfilePath`" `"$InitialUrl`""
    )
    # Match the daemon's execution context: the SSH relay runs in session 0, while this task must
    # receive the logged-in user's desktop token to create a window the daemon can inspect.
    $principal = New-ScheduledTaskPrincipal -UserId $env:USERNAME -LogonType Interactive
    Register-ScheduledTask -TaskName $ProbeBrowserTaskName -Action $action -Principal $principal -Force | Out-Null
}

function Unregister-ProbeBrowserTask {
    Unregister-ScheduledTask -TaskName $ProbeBrowserTaskName -Confirm:$false -ErrorAction SilentlyContinue
}

function Start-ProbeBrowserTask {
    Start-ScheduledTask -TaskName $ProbeBrowserTaskName
}

function Register-ProbeActivationTask {
    param(
        [Parameter(Mandatory)][int] $ProcessId,
        [Parameter(Mandatory)][string] $ResultPath
    )

    $escapedResultPath = $ResultPath.Replace("'", "''")
    $escapedTemporaryPath = ("$ResultPath.tmp").Replace("'", "''")
    $command = @"
Add-Type @'
using System.Runtime.InteropServices;
public static class AxonForegroundOwner {
    [DllImport("user32.dll")] public static extern System.IntPtr GetForegroundWindow();
    [DllImport("user32.dll")] public static extern uint GetWindowThreadProcessId(System.IntPtr window, out uint processId);
}
'@
`$shell = New-Object -ComObject WScript.Shell
`$activated = `$shell.AppActivate($ProcessId)
Start-Sleep -Milliseconds 250
[uint32]`$foregroundProcessId = 0
[void][AxonForegroundOwner]::GetWindowThreadProcessId([AxonForegroundOwner]::GetForegroundWindow(), [ref]`$foregroundProcessId)
@{ requestedProcessId = $ProcessId; foregroundProcessId = `$foregroundProcessId; activated = `$activated } | ConvertTo-Json -Compress | Set-Content -LiteralPath '$escapedTemporaryPath' -Encoding utf8
Move-Item -LiteralPath '$escapedTemporaryPath' -Destination '$escapedResultPath' -Force
if (-not `$activated) { exit 1 }
"@
    $encodedCommand = [Convert]::ToBase64String([Text.Encoding]::Unicode.GetBytes($command))
    $action = New-ScheduledTaskAction -Execute 'powershell.exe' -Argument "-NoProfile -NonInteractive -EncodedCommand $encodedCommand"
    $principal = New-ScheduledTaskPrincipal -UserId $env:USERNAME -LogonType Interactive
    Register-ScheduledTask -TaskName $ProbeActivationTaskName -Action $action -Principal $principal -Force | Out-Null
}

function Start-ProbeActivationTask {
    Start-ScheduledTask -TaskName $ProbeActivationTaskName
}

function Wait-ForProbeActivationTask {
    param([Parameter(Mandatory)][string] $ResultPath)

    $timer = [System.Diagnostics.Stopwatch]::StartNew()
    do {
        if (Test-Path -LiteralPath $ResultPath) {
            $result = Get-Content -LiteralPath $ResultPath -Raw | ConvertFrom-Json
            if ($result.activated -eq $true -and [uint32]$result.foregroundProcessId -ne 0) { return $result }
            throw "could not foreground prior application pid $($result.requestedProcessId) for the hand-back sweep"
        }
        $task = Get-ScheduledTask -TaskName $ProbeActivationTaskName -ErrorAction SilentlyContinue
        if ($null -eq $task) { throw 'the prior-activation task disappeared before reporting its result' }
        Wait-Tick
    } while ($timer.Elapsed.TotalSeconds -lt $ProcessDiscoveryTimeoutSeconds)
    throw 'the prior-activation task did not report completion before the timeout'
}

function Unregister-ProbeActivationTask {
    Unregister-ScheduledTask -TaskName $ProbeActivationTaskName -Confirm:$false -ErrorAction SilentlyContinue
}

function Remove-ProbeActivationResult {
    param([Parameter(Mandatory)][string] $ResultPath)

    Remove-Item -LiteralPath $ResultPath, "$ResultPath.tmp" -Force -ErrorAction SilentlyContinue
}

function Invoke-HandBackSweep {
    param(
        [Parameter(Mandatory)][int] $PriorProcessId,
        [Parameter(Mandatory)][int] $TargetProcessId
    )
    $activationResultPath = Join-Path $LiveDirectory 'prior-activation.json'
    $probeResultPath = Join-Path $LiveDirectory 'foreground-sweep.json'
    try {
        Remove-Item -LiteralPath $activationResultPath, "$activationResultPath.tmp", $probeResultPath, "$probeResultPath.tmp" -Force -ErrorAction SilentlyContinue
        Register-ProbeActivationTask -ProcessId $PriorProcessId -ResultPath $activationResultPath
        Start-ProbeActivationTask
        $activation = Wait-ForProbeActivationTask -ResultPath $activationResultPath
        Register-ProbeForegroundTask -TargetProcessId $TargetProcessId -ResultPath $probeResultPath
        Start-ProbeForegroundTask
        $run = Wait-ForProbeForegroundTask -ResultPath $probeResultPath
        if ($run.exitCode -ne 0) { throw "hand-back sweep exited $($run.exitCode): $($run.stderr)" }
        $run.result | Add-Member -NotePropertyName requestedPriorProcess -NotePropertyValue ([uint32]$activation.requestedProcessId) -PassThru |
            Add-Member -NotePropertyName activatedPriorProcess -NotePropertyValue ([uint32]$activation.foregroundProcessId) -PassThru
    }
    finally {
        Unregister-ProbeForegroundTask
        Unregister-ProbeActivationTask
        Remove-Item -LiteralPath $activationResultPath, "$activationResultPath.tmp", $probeResultPath, "$probeResultPath.tmp" -Force -ErrorAction SilentlyContinue
    }
}

function Start-ProbeBrowser {
    <# Launches an isolated Edge instance on the interactive desktop and returns the process that owns its top-level window.

    The process returned by Start-Process is only a launcher on some Edge builds. Targeting that pid
    reproduced AXN-155's false activation failures, so readiness is the appearance of a new,
    window-owning process associated with this probe's unique profile. #>
    $edgeCandidates = @(
        (Join-Path ${env:ProgramFiles(x86)} 'Microsoft\Edge\Application\msedge.exe'),
        (Join-Path $env:ProgramFiles 'Microsoft\Edge\Application\msedge.exe')
    )
    $edge = $edgeCandidates | Where-Object { Test-Path -LiteralPath $_ } | Select-Object -First 1
    if (-not $edge) { throw 'Microsoft Edge is not installed in either standard location' }

    $profile = Join-Path $LiveDirectory ("edge-profile-{0}" -f [guid]::NewGuid().ToString('N'))
    $pages = Join-Path $profile 'pages'
    New-Item -ItemType Directory -Path $pages -Force | Out-Null
    Set-Content -LiteralPath (Join-Path $pages 'start.html') -Encoding utf8 -Value @'
<!doctype html><title>Axon Foreground Probe</title>
<main style="min-height: 300vh"><h1>Axon Foreground Probe</h1><a href="complete.html">Continue</a></main>
'@
    Set-Content -LiteralPath (Join-Path $pages 'ready.html') -Encoding utf8 -Value @'
<!doctype html><title>Axon Edge Ready</title><h1>Axon Edge Ready</h1>
'@
    Set-Content -LiteralPath (Join-Path $pages 'complete.html') -Encoding utf8 -Value @'
<!doctype html><title>Axon Foreground Click Complete</title>
<main style="min-height: 300vh"><h1>Axon Foreground Click Complete</h1></main>
'@
    # The recording acceptance needs something to click and something to type into, which no other
    # probe page has: `start.html` has a link but no field, and a recording whose only action is a
    # click never exercises the focused-value read that authors a `type` step.
    $recordingTitle = Get-RecordingProbeTitle
    Set-Content -LiteralPath (Join-Path $pages 'record.html') -Encoding utf8 -Value @"
<!doctype html><meta charset="utf-8"><title>$recordingTitle</title>
<main><h1>Axon Recording Probe</h1>
<input id="note" type="text" aria-label="Recording note" />
<p><a href="complete.html">Continue</a></p></main>
"@
    $url = ([uri](Join-Path $pages 'start.html')).AbsoluteUri
    $readyUrl = ([uri](Join-Path $pages 'ready.html')).AbsoluteUri
    $recordUrl = ([uri](Join-Path $pages 'record.html')).AbsoluteUri
    $browser = [pscustomobject]@{
        ProcessId = 0; ProfilePath = $profile; PageUrl = $url; RecordUrl = $recordUrl
    }
    try {
        # This script is invoked through the runner's SSH relay in session 0. Starting Edge from
        # that shell creates a real process which is nevertheless unable to own a window on the
        # desktop where the daemon is inspecting. The probe browser must cross the same Interactive
        # Task Scheduler boundary as the daemon, or a successful daemon health reply and an empty
        # window list describe two different sessions.
        Register-ProbeBrowserTask -EdgeExecutable $edge -ProfilePath $profile -InitialUrl $readyUrl
        Start-ProbeBrowserTask
        $timer = [System.Diagnostics.Stopwatch]::StartNew()
        do {
            # The unique profile path identifies every process in this browser instance. Chromium
            # children add --type=... to their command lines and can expose renderer documents or
            # disappear while queried, so only the primary browser process is eligible. A successful
            # Axon capture then proves that it owns the top-level window.
            $candidates = @(Get-CimInstance Win32_Process -Filter "Name = 'msedge.exe'" |
                Where-Object {
                    $_.CommandLine -and
                    $_.CommandLine.Contains($profile) -and
                    -not $_.CommandLine.Contains('--type=')
                })
            foreach ($candidate in $candidates) {
                $lookRequest = @{ jsonrpc = '2.0'; id = 1; method = 'tools/call'; params = @{
                    name = 'look'; arguments = @{ app = [string]$candidate.ProcessId; screenshot = $false }
                } } | ConvertTo-Json -Compress -Depth 10
                $look = Invoke-AxonMcp -Request $lookRequest
                $roots = @($look.result.structuredContent.app.windows | ForEach-Object root)
                $captured = $look.result.structuredContent | ConvertTo-Json -Compress -Depth 100
                if ($look.result.isError -eq $false -and $roots.Count -gt 0 -and
                    $captured -match 'Axon Edge Ready') {
                    $browser.ProcessId = [int]$candidate.ProcessId
                    return $browser
                }
            }
            Wait-Tick
        } while ($timer.Elapsed.TotalSeconds -lt $ProcessDiscoveryTimeoutSeconds)
        throw 'the probe-owned Edge instance produced no window owning its readiness document'
    }
    catch {
        # The caller cannot receive cleanup state from a function that throws, so startup owns every
        # resource created before successful window discovery.
        Stop-ProbeBrowser -Browser $browser
        throw
    }
}

function Stop-ProbeBrowser {
    param([Parameter(Mandatory)] $Browser)

    try {
        Get-CimInstance Win32_Process -Filter "Name = 'msedge.exe'" |
            Where-Object { $_.CommandLine -and $_.CommandLine.Contains($Browser.ProfilePath) } |
            ForEach-Object {
                if (Test-ProcessIsRunning -ProcessId $_.ProcessId) {
                    Stop-ProcessById -ProcessId $_.ProcessId
                }
            }
    }
    finally {
        # Task removal and profile cleanup must not depend on every Edge child accepting a kill.
        # In particular, startup calls this path before it can return browser state to its caller.
        Unregister-ProbeBrowserTask
        Remove-Item -LiteralPath $Browser.ProfilePath -Recurse -Force -ErrorAction SilentlyContinue
    }
}

function Test-EdgeIsRunning {
    [bool] (Get-Process msedge -ErrorAction SilentlyContinue)
}

function Wait-Tick {
    Start-Sleep -Milliseconds 250
}

function Wait-BrowserTransition {
    # Browser chrome can acknowledge input before its out-of-process page applies the transition.
    Start-Sleep -Seconds 1
}

function Test-ProcessIsRunning {
    param([Parameter(Mandatory)][int] $ProcessId)

    $null -ne (Get-Process -Id $ProcessId -ErrorAction SilentlyContinue)
}

function Get-AxonProcess {
    <# Every legacy combined or split daemon process on this machine. #>
    @(Get-CimInstance Win32_Process -Filter "Name = 'axon-win.exe' OR Name = 'axon-win-daemon.exe'")
}

function Stop-ProcessById {
    param([Parameter(Mandatory)][int] $ProcessId)

    Stop-Process -Id $ProcessId -Force -ErrorAction Stop
}

function Get-DesktopRegistrationPath {
    <# The executable Task Scheduler will run for this desktop, or $null when nothing is registered. #>
    $task = Get-ScheduledTask -TaskName $DesktopTaskName -ErrorAction SilentlyContinue
    if ($null -eq $task) { return $null }
    $execute = @($task.Actions)[0].Execute
    if ([string]::IsNullOrWhiteSpace($execute)) { return $null }
    $execute.Trim().Trim('"')
}

function Get-DesktopTaskState {
    <# Task Scheduler's own word for what this desktop's registration is doing, or $null when nothing
    is registered.

    `Running` is not a transient here. The registered action is `serve`, so the task runs for as long
    as its daemon lives, and a desktop with a healthy daemon reads `Running` forever. What makes the
    state worth reading at all is the opposite case: an instance that has exited but not finished
    still reads `Running`, and a start issued against it is discarded. #>
    $task = Get-ScheduledTask -TaskName $DesktopTaskName -ErrorAction SilentlyContinue
    if ($null -eq $task) { return $null }
    [string] $task.State
}

function Start-DesktopDaemonTask {
    <# Asks Task Scheduler to run this desktop's registration. Not a promise that it did: the task
    carries an explicit IgnoreNew multiple-instances policy from the COM registration, so Task
    Scheduler discards a start whose predecessor is still running while reporting success. Whether
    a daemon is answering is the only
    thing that answers that, which is what the callers below do. #>
    Start-ScheduledTask -TaskName $DesktopTaskName
}

function Get-ProbeInteractiveSession {
    # Query the Terminal Services session table, not the SSH logon or a particular desktop shell.
    if (-not ('AxonLiveProbe.Sessions' -as [type])) {
        Add-Type -ErrorAction Stop -TypeDefinition @'
using System;
using System.ComponentModel;
using System.Runtime.InteropServices;

namespace AxonLiveProbe {
    public static class Sessions {
        [StructLayout(LayoutKind.Sequential)]
        private struct Session {
            public int Id;
            public IntPtr StationName;
            public int State;
        }

        [DllImport("wtsapi32.dll", EntryPoint = "WTSEnumerateSessionsW", SetLastError = true)]
        private static extern bool Enumerate(IntPtr server, int reserved, int version, out IntPtr buffer, out int count);

        [DllImport("wtsapi32.dll", EntryPoint = "WTSQuerySessionInformationW", SetLastError = true)]
        private static extern bool Query(IntPtr server, int session, int field, out IntPtr buffer, out int bytes);

        [DllImport("wtsapi32.dll")]
        private static extern void WTSFreeMemory(IntPtr buffer);

        private static string ReadString(int session, int field) {
            IntPtr buffer;
            int bytes;
            if (!Query(IntPtr.Zero, session, field, out buffer, out bytes))
                throw new Win32Exception();
            try { return Marshal.PtrToStringUni(buffer) ?? ""; }
            finally { WTSFreeMemory(buffer); }
        }

        [DllImport("kernel32.dll")]
        private static extern uint WTSGetActiveConsoleSessionId();

        public enum SessionState {
            Active, Connected, ConnectQuery, Shadow, Disconnected, Idle, Listen, Reset, Down, Init
        }

        public sealed class DesktopSession {
            public int Id { get; }
            public SessionState State { get; }

            public DesktopSession(int id, SessionState state) {
                Id = id;
                State = state;
            }
        }

        public static DesktopSession FindDesktop(string account) {
            IntPtr buffer;
            int count;
            if (!Enumerate(IntPtr.Zero, 0, 1, out buffer, out count))
                throw new Win32Exception();
            try {
                uint consoleId = WTSGetActiveConsoleSessionId();
                bool sawConsole = false;
                Win32Exception queryError = null;
                DesktopSession inactive = null;
                int size = Marshal.SizeOf(typeof(Session));
                for (int i = 0; i < count; i++) {
                    var session = (Session)Marshal.PtrToStructure(IntPtr.Add(buffer, i * size), typeof(Session));
                    if (session.Id == 0) continue;
                    if ((uint)session.Id == consoleId) sawConsole = true;
                    var state = (SessionState)session.State;
                    if (state == SessionState.Listen) continue; // A listener has no desktop user.
                    try {
                        string user = ReadString(session.Id, 5); // WTSUserName
                        if (user.Length == 0) continue;
                        string domain = ReadString(session.Id, 7); // WTSDomainName
                        if (String.Equals(domain + "\\" + user, account, StringComparison.OrdinalIgnoreCase)) {
                            var match = new DesktopSession(session.Id, state);
                            if (state == SessionState.Active) return match;
                            if (inactive == null || (uint)session.Id == consoleId) inactive = match;
                        }
                    } catch (Win32Exception e) {
                        queryError = e;
                    }
                }
                if (queryError != null) throw queryError;
                if (inactive != null) return inactive;
                // Enumeration is permission-scoped. Do not infer absence from a hidden console.
                if (!sawConsole)
                    throw new InvalidOperationException("The physical console was not visible in the Windows session table.");
                return null;
            } finally { WTSFreeMemory(buffer); }
        }
    }
}
'@
    }
    [AxonLiveProbe.Sessions]::FindDesktop([System.Security.Principal.WindowsIdentity]::GetCurrent().Name)
}

function Get-ProbeTask {
    Get-ScheduledTask -TaskPath '\' -TaskName $ProbeTaskName -ErrorAction Stop
}

function Get-ProbeTaskLastRun {
    Get-ScheduledTaskInfo -TaskPath '\' -TaskName $ProbeTaskName -ErrorAction Stop
}

function Register-ProbeTask {
    $action = New-ScheduledTaskAction -Execute $ProbeDaemonExecutable
    # `Interactive` is what puts the daemon on the logged-in desktop. This script runs in session 0
    # -- the relay is an SSH shell -- where UI Automation can bind the pipe and answer requests
    # while being structurally unable to see a single window, which is the failure mode that makes a
    # remote-shell launch look like it worked. No trigger is registered: the task exists only to be
    # started on demand by the stage below.
    $principal = New-ScheduledTaskPrincipal -UserId $env:USERNAME -LogonType Interactive
    Register-ScheduledTask -TaskName $ProbeTaskName -Action $action -Principal $principal -Force | Out-Null
}

function Unregister-ProbeTask {
    Unregister-ScheduledTask -TaskName $ProbeTaskName -Confirm:$false -ErrorAction SilentlyContinue
}

function Start-ProbeTask {
    Start-ScheduledTask -TaskName $ProbeTaskName
}

function Invoke-Axon {
    <# Runs an Axon command and returns its exit code and output instead of throwing.

    Output is deliberately not redirected. `*> $null` on a native command that fails to *start*
    makes PowerShell report "StandardOutputEncoding is only supported when standard output is
    redirected" in place of the real reason -- which on 2026-08-08 hid "the file contains a virus or
    potentially unwanted software" behind a message about encoding. #>
    param(
        [Parameter(Mandatory)][string] $Executable,
        [Parameter(Mandatory)][string[]] $Arguments
    )

    if (-not (Test-Path -LiteralPath $Executable)) {
        return [pscustomobject]@{ ExitCode = -1; Output = "$Executable does not exist" }
    }
    $edge = $null
    try {
        $output = & $Executable @Arguments
        [pscustomobject]@{ ExitCode = $LASTEXITCODE; Output = ($output -join "`n") }
    }
    catch {
        [pscustomobject]@{ ExitCode = -1; Output = $_.Exception.Message }
    }
}

function Invoke-AxonRpc {
    <# One socket-level JSON-RPC request through the daemon under test.

    The MCP facade cannot carry this: `axon-win mcp` forwards validated `tools/call` requests only,
    and the recording lifecycle (`recording.start`, `recording.status`, `recording.stop`) is a
    socket method with no tool of its own. The daemon holds one router behind the pipe and serves
    every connection from it, so a request per connection still addresses one recording session. #>
    param(
        [Parameter(Mandatory)][string] $Method,
        $Params = @{},
        [int] $TimeoutSeconds = 30
    )

    $pipe = [System.IO.Pipes.NamedPipeClientStream]::new(
        '.', 'axon-v1', [System.IO.Pipes.PipeDirection]::InOut)
    try {
        $pipe.Connect($TimeoutSeconds * 1000)
        $encoding = [Text.UTF8Encoding]::new($false)
        $writer = [System.IO.StreamWriter]::new($pipe, $encoding)
        $writer.AutoFlush = $true
        $body = @{ jsonrpc = '2.0'; id = 1; method = $Method; params = $Params } |
            ConvertTo-Json -Compress -Depth 20
        # The daemon splits on newlines and trims, so the CRLF PowerShell writes is harmless.
        $writer.WriteLine($body)
        $reader = [System.IO.StreamReader]::new($pipe, $encoding)
        $line = $reader.ReadLine()
        if ([string]::IsNullOrWhiteSpace($line)) {
            throw "the daemon closed the pipe without answering $Method"
        }
        $line | ConvertFrom-Json -Depth 100
    }
    finally { $pipe.Dispose() }
}

function Invoke-AxonMcp {
    <# One MCP request through the daemon under test, as a parsed response. #>
    param([Parameter(Mandatory)][string] $Request)

    $Request | & $ProbeCliExecutable mcp | ConvertFrom-Json -Depth 100
}

function Get-ExpectedVersion {
    (Get-Content (Join-Path $RepositoryRoot 'VERSION')).Trim()
}

function Invoke-CargoBuild {
    Push-Location (Join-Path $RepositoryRoot 'rust')
    try {
        if (-not $env:CARGO_HOME) { $env:CARGO_HOME = Join-Path $env:USERPROFILE '.cargo' }
        if (-not $env:RUSTUP_HOME) { $env:RUSTUP_HOME = Join-Path $env:USERPROFILE '.rustup' }
        $env:Path = "$env:CARGO_HOME\bin;$env:Path"
        # Here rather than in a workflow step: this is the desktop user's rustup, not the runner's.
        rustup toolchain install --no-self-update
        if ($LASTEXITCODE -ne 0) { throw "installing the pinned Rust toolchain failed with exit code $LASTEXITCODE" }
        rustc --version
        cargo build --locked -p axon-win
        if ($LASTEXITCODE -ne 0) { throw "cargo build failed with exit code $LASTEXITCODE" }
    }
    finally {
        if ($null -ne $edge) {
            & taskkill.exe /PID $edge.Id /T /F *> $null
        }
        Pop-Location
    }
}

function Copy-ProbeExecutable {
    New-Item -ItemType Directory -Path $LiveDirectory -Force | Out-Null
    Copy-Item (Join-Path $BuildDirectory 'axon-win.exe') $ProbeCliExecutable -Force
    Copy-Item (Join-Path $BuildDirectory 'axon-win-daemon.exe') $ProbeDaemonExecutable -Force
}

function Read-ParkState {
    if (-not (Test-Path -LiteralPath $StateFile)) { return $null }
    Get-Content -LiteralPath $StateFile -Raw | ConvertFrom-Json
}

function Write-ParkState {
    param([Parameter(Mandatory)][hashtable] $State)

    New-Item -ItemType Directory -Path $LiveDirectory -Force | Out-Null
    $State | ConvertTo-Json -Depth 5 | Set-Content -LiteralPath $StateFile -Encoding utf8
}

function Clear-ParkState {
    Remove-Item -LiteralPath $StateFile -Force -ErrorAction SilentlyContinue
}

#endregion

function Get-RecordingProbeTitle {
    'Axon Recording Probe' + [char]0x200B + ' Unicode'
}

function Format-ProbeCodePoints {
    param([AllowEmptyString()][string] $Value)
    $points = foreach ($rune in $Value.EnumerateRunes()) { 'U+{0:X4}' -f $rune.Value }
    $bytes = [Text.Encoding]::UTF8.GetBytes($Value) | ForEach-Object { '{0:X2}' -f $_ }
    "codepoints=[$($points -join ' ')] utf8=[$($bytes -join ' ')]"
}

function Assert-RecordingDryRun {
    # AxnRunner exposes parsed dispatch parameters in dry-run trace.result, not a rendered YAML
    # string. Attached locators have already been registered and stripped from those parameters.
    param(
        [Parameter(Mandatory)] $Batch,
        [Parameter(Mandatory)][int] $ActionCount,
        [Parameter(Mandatory)][string] $AppName,
        [Parameter(Mandatory)][string] $Text,
        [Parameter(Mandatory)][string] $Label
    )
    $steps = @($Batch.trace)
    if ($Batch.dryRun -ne $true -or $ActionCount -lt 2 -or $steps.Count -ne $ActionCount) {
        throw "recording [$Label] dry-run must contain every authored action and both input kinds (authored=$ActionCount, trace=$($steps.Count))"
    }
    $clicks = 0
    $values = @()
    for ($index = 0; $index -lt $steps.Count; $index++) {
        $step = $steps[$index]
        if ($null -eq $step.index -or $step.index -ne $index -or $step.success -ne $true) {
            throw "recording [$Label] dry-run action $index is missing, out of order, or unsuccessful"
        }
        if ($step.tool -cnotin @('click', 'type')) {
            throw "recording [$Label] authored unexpected tool '$($step.tool)' instead of semantic click/type actions"
        }
        $target = $step.result.target
        if ($target.app -isnot [string] -or
            -not [string]::Equals($target.app, $AppName, [StringComparison]::Ordinal)) {
            throw ("recording [$Label] action $index app identity mismatch: expected " +
                (Format-ProbeCodePoints $AppName) + '; actual ' +
                (Format-ProbeCodePoints ([string]$target.app)))
        }
        if ($target.name -isnot [string] -or [string]::IsNullOrWhiteSpace($target.name)) {
            throw "recording [$Label] action $index has no semantic target name"
        }
        if ($step.tool -ceq 'click') { $clicks++ }
        else { $values += $step.result.value }
    }
    if ($clicks -lt 1 -or $values.Count -lt 1 -or $values[-1] -isnot [string] -or
        -not [string]::Equals($values[-1], $Text, [StringComparison]::Ordinal)) {
        throw ("recording [$Label] must contain an independent click and the complete typed text: expected " +
            (Format-ProbeCodePoints $Text) + '; typed values=' + ($values | ConvertTo-Json -Compress))
    }
}

function Assert-RecordingReplay {
    param(
        [Parameter(Mandatory)] $Batch,
        [Parameter(Mandatory)] $DryBatch,
        [Parameter(Mandatory)][string] $Label
    )
    $steps = @($Batch.trace)
    $expected = @($DryBatch.trace)
    if ($Batch.dryRun -ne $false -or $steps.Count -ne $expected.Count) {
        throw "recording [$Label] real replay did not execute every dry-run action"
    }
    for ($index = 0; $index -lt $steps.Count; $index++) {
        $step = $steps[$index]
        if ($null -eq $step.index -or $step.index -ne $expected[$index].index -or
            $step.tool -cne $expected[$index].tool -or
            $step.actionId -cne $expected[$index].actionId) {
            throw "recording [$Label] replay action $index differs from the parsed artifact"
        }
        # Dry-run deliberately has no targetResolution. Real dispatch must provide it; absence
        # cannot count as unique resolution, even when dispatchSuccess is true.
        if ($step.targetResolution.status -cne 'unique') {
            throw "recording [$Label] action $index did not resolve uniquely: $($step | ConvertTo-Json -Compress -Depth 30)"
        }
        # click has no postcondition, so goal success is not the delivery guarantee.
        if ($step.result.dispatchSuccess -ne $true) {
            throw "recording [$Label] action $index was not delivered: $($step | ConvertTo-Json -Compress -Depth 30)"
        }
        # A delivered step whose declared expectations held, or that declares none, succeeds.
        if ($step.success -ne $true) {
            throw "recording [$Label] action $index failed on replay: $($step | ConvertTo-Json -Compress -Depth 30)"
        }
    }
}

function Find-ProbeNodes {
    <# Every node in a captured tree matching a predicate, depth first.

    Outside the seam region deliberately: it reaches nothing, and the census that region feeds is
    only worth having while "seam" keeps meaning "touches the machine". #>
    param(
        [Parameter(Mandatory)] $Root,
        [Parameter(Mandatory)][scriptblock] $Predicate
    )
    $found = @()
    $pending = [Collections.Generic.Stack[object]]::new()
    $pending.Push($Root)
    while ($pending.Count -gt 0) {
        $node = $pending.Pop()
        # `.InvokeReturnAsIs` rather than `& $Predicate`, because the recovery harness rejects any
        # function outside the seam region that invokes a command by variable -- that is how
        # `& $ProbeCliExecutable` would sneak an executable past it, and an AST cannot tell that
        # apart from a scriptblock. A method call says the same thing without looking like one.
        if ($Predicate.InvokeReturnAsIs($node)) { $found += $node }
        foreach ($child in @($node.children)) {
            if ($null -ne $child) { $pending.Push($child) }
        }
    }
    $found
}

function Get-ProbeDaemonProcess {
    <# Live axon-win processes running from a directory this lane owns.

    Scoped by path rather than by process name so the sweep below can never reach the release the
    desktop user installed, which runs under the same name from a directory this lane never writes. #>
    $roots = $ProbeRoots | ForEach-Object { if ($_.EndsWith('\')) { $_ } else { "$_\" } }
    @(Get-AxonProcess |
        Where-Object {
            $path = $_.ExecutablePath
            $null -ne $path -and ($roots | Where-Object {
                $path.StartsWith($_, [System.StringComparison]::OrdinalIgnoreCase)
            })
        } |
        Where-Object { Test-ProcessIsRunning -ProcessId $_.ProcessId })
}

function Get-ProcessByExecutable {
    param([Parameter(Mandatory)][string] $Executable)

    @(Get-AxonProcess |
        Where-Object { $_.ExecutablePath -and $_.ExecutablePath.Equals($Executable, [System.StringComparison]::OrdinalIgnoreCase) })
}

function Get-CliForRegistration {
    param([string] $RegistrationPath)

    if ([string]::IsNullOrWhiteSpace($RegistrationPath)) { return $null }
    if ([System.IO.Path]::GetFileName($RegistrationPath).Equals('axon-win-daemon.exe', [System.StringComparison]::OrdinalIgnoreCase)) {
        return Join-Path ([System.IO.Path]::GetDirectoryName($RegistrationPath)) 'axon-win.exe'
    }
    # Pre-split releases served and handled CLI commands from the same executable.
    $RegistrationPath
}

function Get-AxonStatus {
    <# The first candidate that answers with a health document, or $null.

    More than one candidate because the restore stage must work when the build under test has
    vanished mid-run: the CLI beside the desktop's registered daemon is the fallback, and it is the
    release guaranteed to be able to read its own daemon's reply. #>
    param([Parameter(Mandatory)][string[]] $Candidates)

    foreach ($candidate in $Candidates) {
        if ([string]::IsNullOrWhiteSpace($candidate)) { continue }
        $result = Invoke-Axon -Executable $candidate -Arguments @('status', '--json')
        if ($result.ExitCode -ne 0) { continue }
        try { return $result.Output | ConvertFrom-Json -Depth 100 }
        catch { continue }
    }
    $null
}

function Stop-ProbeDaemonProcess {
    <# Leaves no axon-win running from a directory this lane owns.

    `shutdown` cannot be the whole answer: it stops a daemon by asking it to, so it can neither see
    nor stop a probe daemon that never bound the pipe -- and one that bound and then wedged would
    still hold it against the restored desktop daemon. #>
    foreach ($attempt in 1..5) {
        foreach ($process in Get-ProbeDaemonProcess) {
            Write-Note "stopping live-probe daemon pid=$($process.ProcessId) path=$($process.ExecutablePath)"
            try { Stop-ProcessById -ProcessId $process.ProcessId }
            catch { Write-Note "warning: could not stop pid=$($process.ProcessId) on attempt ${attempt}: $_" }
        }
        if ((Get-ProbeDaemonProcess).Count -eq 0) { return }
        Wait-Tick
    }

    $remaining = Get-ProbeDaemonProcess
    if ($remaining.Count -ne 0) {
        throw "live-probe daemons remain: $(($remaining | ForEach-Object { "pid=$($_.ProcessId) $($_.ExecutablePath)" }) -join ', ')"
    }
}

function Assert-DesktopRegistrationIsNotAProbePath {
    <# Refuses to sweep when the desktop's registration points into a directory this lane owns.

    That state means an earlier run repointed it -- the defect this lane is built to make
    impossible -- and sweeping by path would then stop the desktop's own daemon and call it a
    leftover. Naming it is the repair instruction; guessing would hide it. #>
    param([string] $RegistrationPath)

    if ([string]::IsNullOrWhiteSpace($RegistrationPath)) { return }
    foreach ($root in $ProbeRoots) {
        $prefix = if ($root.EndsWith('\')) { $root } else { "$root\" }
        if ($RegistrationPath.StartsWith($prefix, [System.StringComparison]::OrdinalIgnoreCase)) {
            throw "$DesktopTaskName is registered at $RegistrationPath, inside this lane's own $root; an earlier run repointed this desktop's start-at-login registration and it must be reinstalled from its permanent path before this lane can run again"
        }
    }
}

function Assert-DaemonUnderTest {
    <# The pipe is a rendezvous, not a proof of authorship.

    Every subcommand except `serve` is a client, so a probe that starts its own daemon and then
    talks to the pipe is answered by whichever daemon holds it -- routinely the release the desktop
    user already runs, which on this machine is built from this repository and reports a version
    string a comparison cannot tell apart. The health reply carries the serving process's own id, so
    requiring it to equal the process this stage started is the exact check: it fails when the bind
    was lost, when the daemon died after binding, and when a stale daemon answered in its place.

    The bash sibling scripts/assert-daemon-under-test does this for the Linux and macOS lanes. It
    cannot be reused here: the relay's environment is PowerShell in session 0, with no jq. #>
    param([Parameter(Mandatory)][int] $ExpectedProcessId)

    $timer = [System.Diagnostics.Stopwatch]::StartNew()
    $status = $null
    while ($timer.Elapsed.TotalSeconds -lt $ReadinessTimeoutSeconds) {
        if (-not (Test-ProcessIsRunning -ProcessId $ExpectedProcessId)) {
            throw "the daemon under test (pid $ExpectedProcessId) exited instead of serving the pipe"
        }
        $status = Get-AxonStatus -Candidates @($ProbeCliExecutable)
        if ($null -ne $status -and $status.daemon.running -and $status.daemon.ready) { break }
        $status = $null
        Wait-Tick
    }
    if ($null -eq $status) {
        throw "the daemon under test (pid $ExpectedProcessId) never became ready within $ReadinessTimeoutSeconds seconds"
    }
    if ($status.daemon.processId -ne $ExpectedProcessId) {
        throw "$($status.daemon.endpoint) is served by pid $($status.daemon.processId), not the daemon under test (pid $ExpectedProcessId); every assertion after this would describe that daemon instead of this build"
    }
    Write-Note "the daemon under test (pid $ExpectedProcessId) is serving $($status.daemon.endpoint) after $([Math]::Round($timer.Elapsed.TotalSeconds, 2)) seconds"
    $status
}

function Invoke-BuildStage {
    # Leftovers first. A daemon left by a job the runner killed holds its image file open, which
    # breaks the next checkout, and it would answer the pipe for every assertion below.
    Assert-DesktopRegistrationIsNotAProbePath -RegistrationPath (Get-DesktopRegistrationPath)
    Unregister-ProbeActivationTask
    Unregister-ProbeForegroundTask
    Unregister-ProbeKeyboardTask
    Unregister-ProbeBrowserTask
    Unregister-ProbeTask
    Stop-ProbeDaemonProcess

    Invoke-CargoBuild
    Copy-ProbeExecutable

    # The first execution of a never-seen binary, run here on purpose: Defender's block-at-first-
    # sight holds it for up to a minute and can escalate to quarantine, and this is the last moment
    # at which that costs nothing -- this desktop still has its own daemon and nothing has been
    # borrowed. It also keeps the readiness measurement in the probe stage honest, since the scan is
    # paid here rather than being counted as daemon startup.
    $expectedVersion = Get-ExpectedVersion
    $timer = [System.Diagnostics.Stopwatch]::StartNew()
    $version = Invoke-Axon -Executable $ProbeCliExecutable -Arguments @('version')
    $timer.Stop()
    if ($version.ExitCode -ne 0) {
        throw "the freshly built $ProbeCliExecutable and $ProbeDaemonExecutable could not be run: $($version.Output)"
    }
    if ($version.Output.Trim() -ne $expectedVersion) {
        throw "version reports $($version.Output.Trim()), expected $expectedVersion"
    }
    Write-Note "built $ProbeCliExecutable and $ProbeDaemonExecutable and ran it for the first time via the CLI in $([Math]::Round($timer.Elapsed.TotalSeconds, 2)) seconds (version $expectedVersion)"
}

function Test-DesktopDaemonHasStopped {
    <# Whether the daemon the park stage asked to stop is gone.

    The process is the signal this poll exists for. A daemon that outran its shutdown request's own
    wait has already stopped answering the request that would say so, and the process table is the
    only thing left that knows when it finally exits.

    The health round trip is the fallback for a daemon whose document names no process id, which a
    desktop running an old enough release can report; the restore tolerates the same gap for the same
    reason. It is weaker evidence -- nothing answering is not the same as nothing running -- and it
    is used only when there is no pid to watch. #>
    param(
        [Parameter(Mandatory)][string[]] $Candidates,
        [int] $ProcessId = 0
    )

    if ($ProcessId -gt 0) { return -not (Test-ProcessIsRunning -ProcessId $ProcessId) }
    $status = Get-AxonStatus -Candidates $Candidates
    ($null -ne $status -and -not $status.daemon.running)
}

function Stop-DesktopDaemon {
    <# Asks this desktop's daemon to stop, and keeps asking for as long as it keeps running.

    An exit code is not the verdict here, in either direction, so the process is asked after every
    request. A request that reports failure need not mean the daemon is still there: `shutdown` waits
    ten seconds for the process it asked to stop and reports anything slower as a failure, and a
    desktop that has just finished a cargo build can take longer than that to tear down a UI
    Automation apartment without anything being wrong with it. Such a request opens a wait rather
    than ending the stage.

    And a request that reports success need not mean the daemon is gone. The pipe goes when a daemon
    acknowledges the request, and the process goes when it has finished tearing down, so once one
    request has been acknowledged every request after it finds no pipe and says exactly that --
    `no daemon was running` is a fact about the pipe, and treating it as one about the process is the
    race the command's own wait exists to prevent.

    What fails is a daemon that is still running after every request in the budget, which is a stuck
    daemon and is reported exactly as loudly as before -- and it is reported by this stage rather
    than acted on, because a daemon this lane kills is a daemon it cannot put back. #>
    param(
        [Parameter(Mandatory)][string[]] $Candidates,
        [int] $ProcessId = 0
    )

    $timer = [System.Diagnostics.Stopwatch]::StartNew()
    $lastOutput = ''
    foreach ($attempt in 1..$ParkStopAttempts) {
        $shutdown = Invoke-Axon -Executable $ProbeCliExecutable -Arguments @('shutdown')
        $lastOutput = $shutdown.Output
        # Asked before the exit code is read, and asked the same way every time round: a request that
        # succeeded because the daemon exited during its own wait ends here immediately, which is the
        # ordinary park and costs one process check.
        if (Test-DesktopDaemonHasStopped -Candidates $Candidates -ProcessId $ProcessId) {
            if ($shutdown.ExitCode -eq 0) {
                Write-Note "this desktop's daemon is stopped: $lastOutput"
            }
            else {
                # Reachable with no process id to wait on, where the pipe is all there is to read and
                # it has already gone quiet. Said differently from the line above so that a log never
                # implies a request succeeded when it did not.
                Write-Note "this desktop's daemon is stopped, though the request that asked for it reported otherwise: $lastOutput"
            }
            return
        }
        if ($shutdown.ExitCode -eq 0) {
            Write-Note "attempt $attempt of ${ParkStopAttempts}: the shutdown request found no daemon left to stop ($lastOutput), but the one it was asked about is still running; the pipe goes when a daemon acknowledges the request and the process goes when it has finished tearing down"
        }
        else {
            Write-Note "attempt $attempt of ${ParkStopAttempts}: the shutdown request's own wait expired with this desktop's daemon still running: $lastOutput"
        }

        $waited = [System.Diagnostics.Stopwatch]::StartNew()
        while ($waited.Elapsed.TotalSeconds -lt $ParkStopTimeoutSeconds) {
            if (Test-DesktopDaemonHasStopped -Candidates $Candidates -ProcessId $ProcessId) {
                Write-Note "this desktop's daemon stopped $([Math]::Round($timer.Elapsed.TotalSeconds, 2)) seconds after it was asked to, later than the request itself waited"
                return
            }
            Wait-Tick
        }
    }

    throw "could not stop this desktop's daemon: $ParkStopAttempts shutdown requests over $([Math]::Round($timer.Elapsed.TotalSeconds, 2)) seconds each ended with it still running (last request: $lastOutput)"
}

function Invoke-ParkStage {
    # What this desktop looks like before anything is borrowed. The registration is recorded to be
    # asserted unchanged later, never to be rewritten: this stage does not unregister, disable, or
    # repoint it.
    $registrationPath = Get-DesktopRegistrationPath
    Assert-DesktopRegistrationIsNotAProbePath -RegistrationPath $registrationPath
    $status = Get-AxonStatus -Candidates @($ProbeCliExecutable, (Get-CliForRegistration -RegistrationPath $registrationPath))
    $isServing = $null -ne $status -and $status.daemon.running

    # A debt this machine is owed outlives the job that took it on, and the state file is the only
    # part of this lane that survives a killed runner -- `if: always()` runs nothing when the runner
    # service itself dies. Without this, the next job finds a desktop with no daemon, records that
    # there was never one to put back, and clears the record: a temporary outage becomes a permanent
    # one, reported by a green job. An unpaid debt is therefore carried forward, never overwritten.
    $previous = Read-ParkState
    $owesADaemon = $isServing
    if (-not $isServing -and $null -ne $previous -and $previous.daemonWasRunning) {
        Write-Note 'an earlier run parked this desktop and never restored it; carrying that debt forward'
        $owesADaemon = $true
    }

    # Written before the daemon is stopped, so a park that dies halfway still tells the restore what
    # it owes. A park that dies before this point has taken nothing.
    Write-ParkState -State @{
        recordedAt = (Get-Date).ToString('o')
        desktopTaskName = $DesktopTaskName
        registrationPath = $registrationPath
        daemonWasRunning = $owesADaemon
        daemonProcessId = if ($isServing) { $status.daemon.processId } else { $null }
    }
    Write-Note "found this desktop as: registration=$(if ($registrationPath) { $registrationPath } else { 'none' }), daemon running=$isServing$(if ($isServing) { " (pid $($status.daemon.processId))" })"

    if (-not $isServing) {
        Write-Note 'no daemon is answering on the Axon pipe'
        return
    }

    # The build under test does the stopping, and deliberately not the installed release: a runner's
    # installed CLI is whichever release it last installed, so a verb that release predates fails
    # there. The pid comes from the health document rather than from the process table, so that what
    # is waited on is the process this stage just found serving the pipe.
    Stop-DesktopDaemon -Candidates @($ProbeCliExecutable, (Get-CliForRegistration -RegistrationPath $registrationPath)) -ProcessId ([int] $status.daemon.processId)

    # Stopping is asynchronous, and anything still answering here would answer the probe too. This
    # names it rather than killing a process the job has no way to put back.
    $timer = [System.Diagnostics.Stopwatch]::StartNew()
    while ($timer.Elapsed.TotalSeconds -lt $PipeFreeTimeoutSeconds) {
        $status = Get-AxonStatus -Candidates @($ProbeCliExecutable, (Get-CliForRegistration -RegistrationPath $registrationPath))
        if ($null -ne $status -and -not $status.daemon.running) {
            Write-Note 'no daemon is answering on the Axon pipe'
            return
        }
        Wait-Tick
    }
    if ($null -eq $status) {
        throw "nothing on this machine could report whether the Axon pipe is free after this desktop's daemon was stopped"
    }
    throw "$($status.daemon.endpoint) is still served by pid $($status.daemon.processId) after this desktop's daemon was stopped; nothing below could be evidence about this build while it holds the pipe"
}

function Write-ProbeTaskDiscoveryEvidence {
    try {
        $task = Get-ProbeTask
        Write-Note "$ProbeTaskName state=$($task.State) principal=$($task.Principal.UserId) logonType=$($task.Principal.LogonType) action=$($task.Actions.Execute) arguments=$($task.Actions.Arguments)"
    }
    catch {
        Write-Note "$ProbeTaskName state/action unavailable: $($_.Exception.Message)"
    }
    try {
        $info = Get-ProbeTaskLastRun
        Write-Note "$ProbeTaskName lastRunTime=$($info.LastRunTime.ToString('o')) lastTaskResult=$($info.LastTaskResult)"
    }
    catch {
        Write-Note "$ProbeTaskName last-run metadata unavailable: $($_.Exception.Message)"
    }
}

function Invoke-ProbeStage {
    $state = Read-ParkState
    if ($null -eq $state) {
        throw 'this desktop was never parked; refusing to start a daemon on a machine whose own may still hold the pipe'
    }
    $expectedVersion = Get-ExpectedVersion
    $stageError = $null
    $sweepError = $null
    $browser = $null

    try {
        $sessionKnown = $false
        try {
            $session = Get-ProbeInteractiveSession
            $sessionKnown = $true
        }
        catch {
            Write-Note "interactive session query inconclusive for $env:USERNAME on $env:COMPUTERNAME; attempting the probe: $($_.Exception.Message)"
        }
        if ($sessionKnown) {
            if ($null -eq $session) {
                throw "no interactive desktop session for $env:USERNAME on $env:COMPUTERNAME; ask the bench operator to sign in as $env:USERNAME on the Windows desktop and leave the session active"
            }
            if ($session.State -ne 'Active') {
                throw "interactive desktop session $($session.Id) for $env:USERNAME on $env:COMPUTERNAME is $($session.State); ask the bench operator to reconnect it to the Windows console and leave it active"
            }
            Write-Note "active interactive desktop session $($session.Id) for $env:USERNAME on $env:COMPUTERNAME"
        }

        # The probe's own registration, at its own name. `daemon install` is deliberately not used:
        # it writes the machine's name, which is what repointed this desktop's start-at-login
        # registration at a quarantined build and left it with nothing to start.
        Register-ProbeTask
        Write-Note "registered $ProbeTaskName -> $ProbeDaemonExecutable"
        Start-ProbeTask

        # Task Scheduler reports nothing about the process it launched, so the daemon under test is
        # found by its image path -- which no installed copy shares. Exactly one is required: a
        # second would be a leftover from an earlier run, and choosing between them would be a guess.
        $timer = [System.Diagnostics.Stopwatch]::StartNew()
        $processes = @()
        while ($timer.Elapsed.TotalSeconds -lt $ProcessDiscoveryTimeoutSeconds) {
            $processes = Get-ProcessByExecutable -Executable $ProbeDaemonExecutable
            if ($processes.Count -ge 1) { break }
            Wait-Tick
        }
        if ($processes.Count -eq 0) {
            Write-ProbeTaskDiscoveryEvidence
            throw "expected image $ProbeDaemonExecutable was not observed before the discovery timeout for $ProbeTaskName"
        }
        if ($processes.Count -ne 1) {
            throw "$ProbeDaemonExecutable is running as pids $(($processes.ProcessId) -join ', '); an earlier run left one behind, and which of them answers the pipe is a guess"
        }
        $daemonProcessId = [int] $processes[0].ProcessId

        # Everything below is a client of the pipe, so this is what makes the document evidence
        # about the daemon this stage started rather than about whichever one is listening.
        $status = Assert-DaemonUnderTest -ExpectedProcessId $daemonProcessId

        # The published contract, checked against a real interactive desktop rather than a fixture.
        if ($status.schemaVersion -ne 'health-v1') { throw "unexpected schemaVersion $($status.schemaVersion)" }
        if ($status.version -ne $expectedVersion) { throw "status reports version $($status.version), expected $expectedVersion" }
        if ($status.platform -ne 'windows') { throw "status reports platform $($status.platform)" }
        if (-not $status.session.interactive -or -not $status.session.graphical) {
            throw "the daemon is not on the interactive desktop: $($status.session | ConvertTo-Json -Compress)"
        }
        # The registration this document reports is the desktop's own, because the probe's task
        # carries a different name. Requiring it to be exactly what the park stage recorded is what
        # proves this lane did not repoint the machine while borrowing its pipe.
        if ($status.registration.path -ne $state.registrationPath) {
            throw "$DesktopTaskName now points at $($status.registration.path), but this desktop was parked with $($state.registrationPath); this lane must never repoint the machine's registration"
        }
        # The complete vocabulary, so 'unusable here' stays distinguishable from 'older than yours'.
        if ($status.capabilities.Count -ne 15) {
            throw "expected the complete capability vocabulary, got $($status.capabilities.Count)"
        }
        foreach ($capability in $status.capabilities) {
            if (-not $capability.usable -and [string]::IsNullOrEmpty($capability.reason)) {
                throw "$($capability.capability) is unusable without a reason"
            }
        }
        Write-Note "status ok: version=$($status.version) ready=$($status.daemon.ready) capabilities=$($status.capabilities.Count) registration=$($status.registration.path)"

        # The same isolated Interactive-task Edge instance serves both paging and foreground
        # acceptance. Starting a second browser directly from the SSH/session-0 shell would make the
        # two checks observe different desktops.
        $browser = Start-ProbeBrowser
        $browserApp = [string]$browser.ProcessId
        Write-Note "probe-owned Edge window pid=$browserApp profile=$($browser.ProfilePath)"

        $listRequest = '{"jsonrpc":"2.0","id":1,"method":"tools/call","params":{"name":"look","arguments":{}}}'
        $listResponse = Invoke-AxonMcp -Request $listRequest
        if ($listResponse.result.isError -ne $false) { throw 'the app-list look request failed' }

        # The browser discovery above proved which process owns this isolated profile's window.
        # Keep every later semantic and foreground request pinned to that process: a name-only Edge
        # lookup may resolve an unrelated persistent window from the interactive runner desktop.
        $request = @{
            jsonrpc = '2.0'
            id = 1
            method = 'tools/call'
            params = @{ name = 'look'; arguments = @{ app = $browserApp } }
        } | ConvertTo-Json -Compress -Depth 10
        $response = Invoke-AxonMcp -Request $request
        $window = $response.result.structuredContent.app.windows |
            ForEach-Object root | Select-Object -First 1
        $screenshot = $response.result.structuredContent.screenshot
        $image = @($response.result.content | Where-Object {
            $_.type -eq 'image' -and $_.mimeType -eq 'image/png' -and $_.data.Length -gt 0
        })
        $screenshotOk = $null -ne $screenshot -and
            $screenshot.mediaType -eq 'image/png' -and
            $screenshot.contentTransport -eq 'mcp_image' -and
            $image.Count -eq 1 -and
            [Math]::Max([int]$screenshot.width, [int]$screenshot.height) -le 1280
        # Chromium can expose the top-level browser surface as a Document accessibility
        # root. The unique-profile primary PID establishes ownership; a nonempty root and screenshot
        # establish that Axon captured that process, independent of provider-specific role naming.
        $verified = if ($response.result.isError -eq $false -and $null -ne $window -and $screenshotOk) {
            @{ response = $response; window = $window; app = $browserApp }
        } else {
            $null
        }
        if ($null -eq $verified) {
            throw "look returned no accessibility root with a downscaled PNG from probe-owned Edge pid $browserApp"
        }
        Write-Note "isError:false snapshot=$($verified.response.result.structuredContent.id) root=$($verified.window.role) app=$($verified.app)"

        $parentName = $verified.window.name
        if ([string]::IsNullOrWhiteSpace($parentName)) {
            throw 'the Edge window root did not expose a reusable semantic name'
        }

        $offset = 0
        $seen = 0
        $pageNumber = 0
        do {
            $pageNumber += 1
            $pageRequest = @{
                jsonrpc = '2.0'
                id = 100 + $pageNumber
                method = 'tools/call'
                params = @{
                    name = 'look'
                    arguments = @{
                        target = @{ app = $verified.app; name = $parentName }
                        offset = $offset
                        limit = 1
                        direct = $true
                    }
                }
            } | ConvertTo-Json -Compress -Depth 10
            $page = Invoke-AxonMcp -Request $pageRequest
            if ($page.result.isError -ne $false) { throw "Edge child page $pageNumber failed" }
            $children = $page.result.structuredContent.children
            $payloadBytes = [Text.Encoding]::UTF8.GetByteCount(($page | ConvertTo-Json -Compress -Depth 100))
            Write-Note "Edge paging page=$pageNumber offset=$($children.offset) limit=$($children.limit) total=$($children.total) nextOffset=$($children.nextOffset) payloadBytes=$payloadBytes"
            if ([int]$children.offset -ne [int]$offset -or [int]$children.limit -gt 1) {
                throw "Edge child page $pageNumber did not honor offset/limit: requested offset=$offset limit=1; returned offset=$($children.offset) limit=$($children.limit)"
            }
            $next = $children.nextOffset
            if ($null -ne $next -and $next -le $offset) { throw 'Edge paging did not advance' }
            $seen += [Math]::Min([int]$children.limit, [Math]::Max(0, [int]$children.total - $offset))
            $offset = $next
        } while ($null -ne $offset)
        if ($seen -ne [int]$children.total) {
            throw "Edge paging covered $seen children but reported total $($children.total)"
        }

        # A fresh Edge profile can inherit the runner user's signed-in state and place a sync
        # confirmation document in front of browser chrome despite --no-first-run/--disable-sync.
        # Its asynchronous arrival steals focus from a gesture already in flight. Sample a bounded
        # settling window and always refresh the exact PID's root before deciding whether to dismiss.
        for ($settleSample = 1; $settleSample -le 6 -and
            [string]$verified.window.value -ne 'edge://sync-confirmation-dialog/'; $settleSample++) {
            Wait-BrowserTransition
            $settledResponse = Invoke-AxonMcp -Request $request
            $settledWindow = $settledResponse.result.structuredContent.app.windows |
                ForEach-Object root | Select-Object -First 1
            if ($settledResponse.result.isError -ne $false -or $null -eq $settledWindow) {
                throw "Edge settle sample $settleSample could not recapture the probe-owned window"
            }
            $verified = @{ response = $settledResponse; window = $settledWindow; app = $browserApp }
            Write-Note "Edge settle sample=$settleSample value=$([string]$settledWindow.value)"
        }
        # The modal intentionally consumes Ctrl+L and F6. Clear it semantically so acceptance
        # measures page navigation rather than runner account state.
        if ([string]$verified.window.value -eq 'edge://sync-confirmation-dialog/') {
            $dismissalButton = @($verified.window.children |
                Where-Object identifier -eq 'got-it-button' |
                Select-Object -First 1)
            if ($dismissalButton.Count -ne 1 -or
                [string]::IsNullOrWhiteSpace([string]$dismissalButton[0].name)) {
                throw 'the Edge sync confirmation did not expose its Got it accessibility button'
            }
            $dismissRequest = @{ jsonrpc = '2.0'; id = 72; method = 'tools/call'; params = @{
                name = 'invoke'; arguments = @{
                    target = @{ app = $browserApp; name = [string]$dismissalButton[0].name }
                    name = 'Invoke'
                }
            } } | ConvertTo-Json -Compress -Depth 10
            $dismiss = Invoke-AxonMcp -Request $dismissRequest
            $dismissEvidence = $dismiss.result.structuredContent
            Write-Note "Edge sync confirmation dismissal: $($dismissEvidence | ConvertTo-Json -Compress -Depth 20)"
            if ($dismiss.result.isError -ne $false -or $dismissEvidence.delivery -ne 'semantic' -or
                $dismissEvidence.dispatchSuccess -ne $true) {
                throw 'the probe-owned Edge sync confirmation could not be dismissed through its semantic accessibility action'
            }
            Wait-BrowserTransition
            $dismissed = Invoke-AxonMcp -Request (@{
                jsonrpc = '2.0'; id = 73; method = 'tools/call'; params = @{
                    name = 'look'; arguments = @{ app = $browserApp; screenshot = $false }
                }
            } | ConvertTo-Json -Compress -Depth 10)
            if (($dismissed.result.structuredContent | ConvertTo-Json -Compress -Depth 100) -match
                'edge://sync-confirmation-dialog/') {
                throw 'the Edge sync confirmation remained after its Got it button was invoked'
            }
        }

        $requestedDiagnostic = Get-RequestedDiagnostic
        if ($requestedDiagnostic) { Write-Note "branch requests the '$requestedDiagnostic' diagnostic" }

        if ($KeyboardDiagnostic -or $requestedDiagnostic -eq 'keyboard') {
            $diagnostic = Invoke-KeyboardDiagnostic -TargetProcessId ([int]$browser.ProcessId) -MaxTrials $KeyboardDiagnosticMaxTrials
            Write-Note "keyboard diagnostic timeline: $($diagnostic | ConvertTo-Json -Compress -Depth 100)"
            return
        }

        if ($RecordingDiagnostic -or $requestedDiagnostic -eq 'recording') {
            # Deliberately after the Edge setup above: the burst is measured against a real
            # foreground browser, because what the enrichment thread is racing is a UI Automation
            # provider answering for a live out-of-process window, not an idle desktop.
            $recording = Invoke-RecordingDiagnostic -Burst $RecordingDiagnosticBurst
            Write-Note ("recording diagnostic finding: ownDeliveryIsObservable=" +
                "$($recording.selfDelivery.ownDeliveryIsObservable) " +
                "stampSurvivesToTheHook=$($recording.selfDelivery.stampSurvivesToTheHook)")
            foreach ($measured in @($recording.queueDepth.bursts)) {
                Write-Note ("recording diagnostic $($measured.path) burst: accepted=$($measured.eventsAccepted) " +
                    "enriched=$($measured.enrichedEvents) highWater=$($measured.rawQueueHighWater)/" +
                    "$($recording.queueDepth.rawQueueCapacity) pending=$($measured.stillPendingAfterFiveSeconds) " +
                    "overflowReachable=$($measured.overflowReachable) elapsedMs=$($measured.elapsedMs)")
            }
            return
        }

        # The A-H hand-back experiment remains available through `probe foreground-handback-sweep`,
        # but it is not repeated in the standing acceptance run. Its completed 2x2 measurement chose
        # HeldAttachment; requiring arbitrary persistent desktop applications to foreground on every
        # build would test runner state rather than the adopted transaction.
        $aimedCall = @{ name = 'keyboard'; arguments = @{
            app = $browserApp; key = 'ctrl+l'; deliveryPolicy = 'foregroundPermitted'
        } }
        $request = @{ jsonrpc = '2.0'; id = 1; method = 'tools/call'; params = $aimedCall } |
            ConvertTo-Json -Compress -Depth 10
        $response = Invoke-AxonMcp -Request $request
        $evidence = $response.result.structuredContent
        Write-Note "foreground acceptance aimed keyboard: $($evidence | ConvertTo-Json -Compress -Depth 20)"
        if ($response.result.isError -ne $false -or $evidence.delivery -ne 'foreground' -or
            $evidence.dispatchSuccess -ne $true -or $evidence.foreground.activationProved -ne $true -or
            $null -eq $evidence.foreground.restored) {
            throw 'aimed keyboard did not activate the target and return foreground dispatch/restoration evidence'
        }
        # Windows keeps Edge forward after the aimed action because SendInput has no consumption
        # fence. Re-prove the exact PID through the independent task seam, then exercise the
        # frontmost form for the indivisible Ctrl+L/text/Return gesture.
        $activationResultPath = Join-Path $LiveDirectory 'keyboard-activation.json'
        # A timed-out predecessor can leave an atomic result behind after its task is gone. Remove
        # both names before registration so this run can never accept another run's PID as proof.
        Remove-ProbeActivationResult -ResultPath $activationResultPath
        Register-ProbeActivationTask -ProcessId ([int]$browser.ProcessId) -ResultPath $activationResultPath
        try {
            Start-ProbeActivationTask
            [void](Wait-ForProbeActivationTask -ResultPath $activationResultPath)
        }
        finally {
            Unregister-ProbeActivationTask
            Remove-ProbeActivationResult -ResultPath $activationResultPath
        }
        $foregroundCalls = @(
            @{ name = 'keyboard'; arguments = @{ key = 'ctrl+l'; deliveryPolicy = 'foregroundPermitted' } },
            @{ name = 'keyboard'; arguments = @{ text = $browser.PageUrl; deliveryPolicy = 'foregroundPermitted' } },
            @{ name = 'keyboard'; arguments = @{ key = 'Return'; deliveryPolicy = 'foregroundPermitted' } }
        )
        foreach ($call in $foregroundCalls) {
            $request = @{ jsonrpc = '2.0'; id = 1; method = 'tools/call'; params = $call } |
                ConvertTo-Json -Compress -Depth 10
            $response = Invoke-AxonMcp -Request $request
            $evidence = $response.result.structuredContent
            Write-Note "foreground acceptance frontmost keyboard: $($evidence | ConvertTo-Json -Compress -Depth 20)"
            if ($response.result.isError -ne $false -or $evidence.delivery -ne 'foreground' -or
                $evidence.dispatchSuccess -ne $true -or $null -eq $evidence.foreground) {
                throw "$($call.name) did not return frontmost foreground dispatch evidence"
            }
            # Edge's browser chrome is out of process from the page and can acknowledge the input
            # batch before it has applied the focus/text transition. One second keeps the gesture
            # ordered on slow interactive runners without changing the daemon transaction itself.
            Wait-BrowserTransition
        }

        $loadedRequest = @{ jsonrpc = '2.0'; id = 1; method = 'tools/call'; params = @{
            name = 'look'; arguments = @{ app = $browserApp; depth = 10 }
        } } | ConvertTo-Json -Compress -Depth 10
        $loaded = Invoke-AxonMcp -Request $loadedRequest
        $loadedWindow = @($loaded.result.structuredContent.app.windows |
            ForEach-Object root | Select-Object -First 1)
        if ($loadedWindow.Count -ne 1 -or
            ($loaded.result.structuredContent | ConvertTo-Json -Compress -Depth 100) -notmatch
                'Axon Foreground Probe') {
            throw 'Ctrl+L, text, and Return did not load the probe page in the targeted Edge window'
        }
        $nodes = [Collections.Generic.Stack[object]]::new()
        $nodes.Push($loadedWindow[0])
        $continueLinks = @()
        while ($nodes.Count -gt 0) {
            $node = $nodes.Pop()
            if (($node.title -eq 'Continue' -or $node.label -eq 'Continue') -and
                @($node.actions) -contains 'Invoke') {
                $continueLinks += $node
            }
            foreach ($child in @($node.children)) {
                if ($null -ne $child) { $nodes.Push($child) }
            }
        }
        if ($continueLinks.Count -ne 1 -or
            [string]::IsNullOrWhiteSpace([string]$continueLinks[0].name)) {
            throw "the loaded Edge probe page exposed $($continueLinks.Count) actionable Continue hyperlinks"
        }

        $clickRequest = @{ jsonrpc = '2.0'; id = 1; method = 'tools/call'; params = @{
            name = 'click'; arguments = @{
                target = @{ app = $browserApp; name = [string]$continueLinks[0].name }
                deliveryPolicy = 'foregroundPermitted'
            }
        } } | ConvertTo-Json -Compress -Depth 10
        $click = Invoke-AxonMcp -Request $clickRequest
        $clickEvidence = $click.result.structuredContent
        Write-Note "foreground acceptance click: $($clickEvidence | ConvertTo-Json -Compress -Depth 20)"
        if ($click.result.isError -ne $false -or $clickEvidence.delivery -ne 'foreground' -or
            $clickEvidence.dispatchSuccess -ne $true -or $null -eq $clickEvidence.foreground.restored) {
            throw 'the page-content click did not return foreground dispatch and restoration evidence'
        }
        $clicked = Invoke-AxonMcp -Request $loadedRequest
        $clickedWindow = @($clicked.result.structuredContent.app.windows |
            ForEach-Object root | Select-Object -First 1)
        if ($clickedWindow.Count -ne 1 -or
            ($clicked.result.structuredContent | ConvertTo-Json -Compress -Depth 100) -notmatch
                'Axon Foreground Click Complete') {
            throw 'the page-content click did not navigate the targeted Edge window'
        }
        $parentName = [string]$clickedWindow[0].name
        if ([string]::IsNullOrWhiteSpace($parentName)) {
            throw 'the clicked Edge page did not expose a reusable semantic root name'
        }
        Write-Note 'foreground keyboard and page-content click acceptance verified from page state'

        # The interactive desktop survives between jobs, including Edge's scroll position. First
        # drive the document to the top without requiring movement, then use a large opposite delta
        # to deterministically reach the bottom while still exercising the same bounded ScrollPattern
        # increments as ordinary wheel-sized requests. Position readback is the action's postcondition:
        # that request must move, while repeating it at the edge must remain a dispatch-only result
        # rather than claiming goal success.
        $resetScrollArguments = @{
            target = @{ app = $verified.app; name = $parentName }
            deltaY = 100000
        }
        $resetScrollRequest = @{
            jsonrpc = '2.0'
            id = 89
            method = 'tools/call'
            params = @{ name = 'scroll'; arguments = $resetScrollArguments }
        } | ConvertTo-Json -Compress -Depth 10
        $reset = Invoke-AxonMcp -Request $resetScrollRequest
        $resetAction = $reset.result.structuredContent
        if ($reset.result.isError -ne $false -or
            $resetAction.dispatch.mechanism -ne 'UIA ScrollPattern.Scroll' -or
            $resetAction.dispatch.success -ne $true -or
            $resetAction.verification.after.verticalPercent -ne 0.0) {
            throw "Edge scroll-position reset did not reach the top through ScrollPattern: $($reset | ConvertTo-Json -Compress -Depth 20)"
        }
        Write-Note "Edge scroll-position reset response=$($resetAction | ConvertTo-Json -Compress -Depth 20)"

        $scrollArguments = @{
            target = @{ app = $verified.app; name = $parentName }
            deltaY = -100000
        }
        $scrollRequest = @{
            jsonrpc = '2.0'
            id = 90
            method = 'tools/call'
            params = @{ name = 'scroll'; arguments = $scrollArguments }
        } | ConvertTo-Json -Compress -Depth 10
        $moved = Invoke-AxonMcp -Request $scrollRequest
        $movedAction = $moved.result.structuredContent
        if ($moved.result.isError -ne $false -or
            $movedAction.dispatch.mechanism -ne 'UIA ScrollPattern.Scroll' -or
            $movedAction.success -ne $true -or
            $movedAction.verification.verified -ne $true -or
            $movedAction.verification.before.verticalPercent -eq $movedAction.verification.after.verticalPercent) {
            throw "Edge delta scroll did not produce verified ScrollPattern movement: $($moved | ConvertTo-Json -Compress -Depth 20)"
        }
        Write-Note "Edge delta scroll response=$($movedAction | ConvertTo-Json -Compress -Depth 20)"

        $unchanged = Invoke-AxonMcp -Request $scrollRequest
        $unchangedAction = $unchanged.result.structuredContent
        if ($unchanged.result.isError -ne $false -or
            $unchangedAction.dispatch.mechanism -ne 'UIA ScrollPattern.Scroll' -or
            $unchangedAction.dispatch.success -ne $true -or
            $unchangedAction.success -ne $false -or
            $unchangedAction.verification.verified -ne $false -or
            $unchangedAction.verification.before.verticalPercent -ne $unchangedAction.verification.after.verticalPercent) {
            throw "Edge unchanged-position scroll claimed goal success or lost dispatch evidence: $($unchanged | ConvertTo-Json -Compress -Depth 20)"
        }
        Write-Note "Edge unchanged-position response=$($unchangedAction | ConvertTo-Json -Compress -Depth 20)"

        Invoke-RecordingAcceptance -Browser $browser -BrowserApp $browserApp

    }
    catch {
        # Held rather than propagated, because a throw from the `finally` below would supersede it.
        # The sweep failing is a fact about this lane's leftovers; whatever brought the stage here is
        # the fact about the build, and losing it to a cleanup error is how a failure on a machine
        # nobody can attach to becomes expensive to reconstruct.
        $stageError = $_
    }
    finally {
        # The probe's own registration and daemon go now rather than in the restore stage, so that a
        # job which never reaches the restore still leaves nothing of this lane's registered. The
        # restore repeats both, because a stage that dies here reaches neither.
        if ($null -ne $browser) {
            try { Stop-ProbeBrowser -Browser $browser }
            catch {
                $sweepError = $_.Exception.Message
                Write-Note "warning: this lane could not remove its probe-owned browser: $sweepError"
            }
        }
        try { Remove-ProbeInstallation }
        catch {
            $sweepError = $_.Exception.Message
            Write-Note "warning: this lane could not remove all of its own daemons: $sweepError"
        }
    }

    if ($null -ne $stageError) { throw $stageError }
    if ($null -ne $sweepError) {
        throw "the probe succeeded, but this lane left one of its own daemons running and could not stop it: $sweepError; it will hold its image against the next checkout"
    }
}

function Remove-ProbeInstallation {
    <# Everything this lane registered or started, removed idempotently. #>
    $shutdown = Invoke-Axon -Executable $ProbeCliExecutable -Arguments @('shutdown')
    if ($shutdown.ExitCode -ne 0) {
        # Tolerated here alone: a probe daemon that already exited and one that never started look
        # the same to `shutdown`, and the sweep below is what actually guarantees the outcome.
        Write-Note "the probe daemon did not answer shutdown: $($shutdown.Output)"
    }
    Unregister-ProbeBrowserTask
    Unregister-ProbeActivationTask
    Unregister-ProbeForegroundTask
    Unregister-ProbeKeyboardTask
    Unregister-ProbeTask
    Stop-ProbeDaemonProcess
}

function Get-ServingDaemon {
    <# The health document of whatever daemon is answering the pipe, or $null when none is.

    More than one candidate for the reason Get-AxonStatus takes a list: the restore must work when
    the build under test has vanished mid-run, and the CLI beside this desktop's registered daemon
    is the release guaranteed to be able to read its own daemon's reply. #>
    param([Parameter(Mandatory)][string[]] $Candidates)

    $status = Get-AxonStatus -Candidates $Candidates
    if ($null -ne $status -and $status.daemon.running) { return $status }
    $null
}

function Wait-ForDesktopDaemon {
    <# The same round trip, polled until a daemon answers or the bound expires. #>
    param(
        [Parameter(Mandatory)][string[]] $Candidates,
        [Parameter(Mandatory)][double] $TimeoutSeconds
    )

    $timer = [System.Diagnostics.Stopwatch]::StartNew()
    do {
        $status = Get-ServingDaemon -Candidates $Candidates
        if ($null -ne $status) { return $status }
        Wait-Tick
    } while ($timer.Elapsed.TotalSeconds -lt $TimeoutSeconds)
    $null
}

function Start-DesktopDaemonWithRetries {
    <# Starts this desktop's own registration until a daemon answers, or gives up loudly.

    Task Scheduler starts the registration at its own path and needs no Axon binary at all, which is
    what keeps this reachable when the build under test has been quarantined mid-run.

    One start is not enough, and the reason is a fact about the machine rather than about the lane.
    On 2026-08-09 a background Windows servicing operation made this desktop 10 to 100 times slower
    for three minutes; the daemon a restart had started spent longer than its own 30-second UIA
    readiness bound getting a UI Automation client and exited, which is that bound doing its job. The
    lane's single fallback start then landed on a task whose previous instance had not finished, Task
    Scheduler discarded it, and the restore failed on a desktop that answered a start in 40
    milliseconds four minutes later. The patience belongs here and not in the daemon's bound.

    Which is also why the task's state is read before every start rather than after. A start issued
    against an instance that has not finished is not a failed attempt, it is no attempt at all, and
    nothing says so: `schtasks /run` reports success while discarding it. The wait for that instance
    polls the health round trip throughout, because `Running` is equally what a healthy daemon looks
    like -- the registered action is `serve` -- so the answer that usually ends the wait is this
    desktop's daemon already being back. #>
    param([Parameter(Mandatory)][string[]] $Candidates)

    Write-Note "nothing is answering the pipe; recovering $DesktopTaskName through Task Scheduler instead"
    foreach ($attempt in 1..$RestoreStartAttempts) {
        $taskState = $null
        $timer = [System.Diagnostics.Stopwatch]::StartNew()
        while ($true) {
            $status = Get-ServingDaemon -Candidates $Candidates
            if ($null -ne $status) { return $status }
            $taskState = Get-DesktopTaskState
            if ($taskState -ne 'Running' -and $taskState -ne 'Queued') { break }
            if ($timer.Elapsed.TotalSeconds -ge $TaskInstanceTimeoutSeconds) { break }
            Wait-Tick
        }
        if ($taskState -eq 'Running' -or $taskState -eq 'Queued') {
            Write-Note "attempt $attempt of ${RestoreStartAttempts}: $DesktopTaskName is $taskState and nothing is answering; a start now would be discarded, so this attempt waited for that instance instead"
            continue
        }

        try { Start-DesktopDaemonTask }
        catch {
            # Recorded rather than thrown, like every other start in this stage: what is owed here is
            # a verdict on whether a daemon is answering, and a start that could not be issued is one
            # attempt's worth of that verdict rather than the verdict.
            Write-Note "attempt $attempt of ${RestoreStartAttempts}: could not start ${DesktopTaskName}: $($_.Exception.Message)"
            continue
        }
        $status = Wait-ForDesktopDaemon -Candidates $Candidates -TimeoutSeconds $RestoreTimeoutSeconds
        if ($null -ne $status) { return $status }
        Write-Note "attempt $attempt of ${RestoreStartAttempts}: nothing answered within $RestoreTimeoutSeconds seconds of starting $DesktopTaskName"
    }
    $null
}

function Invoke-RestoreStage {
    $state = Read-ParkState
    if ($null -eq $state) {
        Write-Note 'this desktop was never parked; leaving it alone'
        return
    }

    # Anything of this lane's still here belongs to the probe, because the desktop's own daemon was
    # stopped at park. It has to go before the desktop's task is started, or the restored daemon
    # starts into a pipe that is already taken.
    #
    # A sweep that cannot finish is recorded rather than fatal. An orphan that will not die is a real
    # obstacle -- it may hold the pipe against the daemon being restored, and it locks its image
    # against the next checkout -- but abandoning the restore here is how a desktop ends the job with
    # no daemon at all, reported by a message that never mentions it. The restart is attempted
    # anyway, and the leftover is reported at the end alongside whatever the restart achieved.
    $sweepError = $null
    try { Remove-ProbeInstallation }
    catch {
        $sweepError = $_.Exception.Message
        Write-Note "warning: this lane could not remove all of its own daemons: $sweepError"
    }

    if (-not $state.daemonWasRunning) {
        Write-Note 'this desktop had no Axon daemon when the job arrived; leaving it stopped'
        Clear-ParkState
        return
    }

    # A daemon with no registration behind it was started by hand, and Task Scheduler has nothing to
    # start. The record is cleared even so: repeating this failure on every future run would tell
    # nobody anything the first report did not, and would wedge the lane on a machine it cannot fix.
    if ([string]::IsNullOrWhiteSpace($state.registrationPath)) {
        Clear-ParkState
        throw "this desktop had a daemon when the job arrived but no $DesktopTaskName registration to start it from; it was started by hand and this lane cannot put it back"
    }

    # `daemon restart` restarts the registration that is on disk without rewriting it
    # (rust/axon-win/src/main.rs), so it cannot repoint this desktop even though it is being run
    # from the build under test. Its status is recorded rather than acted on: it ends with a
    # readiness wait that parses the reply with *this* build's decoder, so a desktop running an
    # older release could fail it while coming back perfectly.
    $restart = Invoke-Axon -Executable $ProbeCliExecutable -Arguments @('daemon', 'restart')
    Write-Note "daemon restart exited $($restart.ExitCode): $($restart.Output)"

    # Nothing that starts a daemon is trusted on its exit code, because all of them report on
    # starting one rather than on one serving. The verdict is a health round trip, read through the
    # build under test when it can still run and through the executable this desktop's own
    # registration names when it cannot.
    #
    # A restart that exited zero has already waited for readiness itself, so this window confirms
    # rather than waits. A restart that exited non-zero gets no window of its own: the ladder below
    # opens with the same round trip, and a wait here would only ask the same question twice before
    # the recovery that can actually change the answer.
    $candidates = @($ProbeCliExecutable, (Get-CliForRegistration -RegistrationPath $state.registrationPath))
    $status = $null
    if ($restart.ExitCode -eq 0) {
        $status = Wait-ForDesktopDaemon -Candidates $candidates -TimeoutSeconds $RestoreTimeoutSeconds
    }
    if ($null -eq $status) {
        # The build under test can be gone -- quarantined mid-run is exactly how this lane's worst
        # day started -- and this desktop's daemon must come back regardless.
        $status = Start-DesktopDaemonWithRetries -Candidates $candidates
    }
    if ($null -eq $status) {
        throw "this desktop's Axon daemon did not come back after $RestoreStartAttempts attempts to start $DesktopTaskName; this runner needs attention before the next live run$(if ($sweepError) { " (this lane also left a daemon of its own behind: $sweepError)" })"
    }

    # The registration has to be what it was, or this lane damaged the machine even though a daemon
    # is answering.
    if (-not $status.registration.registered -or $status.registration.path -ne $state.registrationPath) {
        throw "$DesktopTaskName now points at $($status.registration.path), but this desktop was parked with $($state.registrationPath)"
    }

    # A daemon answering is not this desktop's daemon answering. A probe orphan can be mid-startup
    # during the sweep, answer nothing, and bind immediately afterwards -- at which point the
    # restored task loses the pipe and dies while the orphan answers this check. Requiring the
    # serving pid to be a process running from the registered path is what rules that out. A missing
    # pid is tolerated rather than required: a desktop running an older release can report a daemon
    # that is up with no process id at all.
    if ($null -ne $status.daemon.processId) {
        $registered = @(Get-ProcessByExecutable -Executable $state.registrationPath |
            Where-Object { $_.ProcessId -eq $status.daemon.processId })
        if ($registered.Count -eq 0) {
            throw "$($status.daemon.endpoint) is answered by pid $($status.daemon.processId), which is not running $($state.registrationPath); this desktop's own daemon is still not back"
        }
    }

    # Cleared before the leftover is reported: the debt this stage owed has been paid, and a
    # leftover of this lane's own is the next run's problem rather than a reason to make the next
    # park think this desktop is still owed a daemon.
    Clear-ParkState
    Write-Note "this desktop's Axon daemon is answering again (pid $($status.daemon.processId), version $($status.version), registration $($status.registration.path))"
    if ($sweepError) {
        throw "this desktop's daemon is back, but this lane left one of its own running and could not stop it: $sweepError; it will hold its image against the next checkout"
    }
}

function Invoke-Stage {
    param([Parameter(Mandatory)][ValidateSet('build', 'park', 'probe', 'restore')][string] $Name)

    switch ($Name) {
        'build' { Invoke-BuildStage }
        'park' { Invoke-ParkStage }
        'probe' { Invoke-ProbeStage }
        'restore' { Invoke-RestoreStage }
    }
}

# Runs only when this file is executed. scripts/test-windows-live-recovery.ps1 dot-sources it to
# drive the stages against stubbed seams, and must not run one on import.
if ($MyInvocation.InvocationName -ne '.') {
    if ([string]::IsNullOrWhiteSpace($Stage)) {
        Write-Note '::error::windows-live-probe.ps1 requires -Stage <build|park|probe|restore>'
        exit 2
    }
    try {
        Invoke-Stage -Name $Stage
    }
    catch {
        Write-Note "::error::$($_.Exception.Message)"
        exit 1
    }
}
