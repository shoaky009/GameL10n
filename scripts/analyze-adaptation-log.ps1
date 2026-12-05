param(
    [Parameter(Mandatory)][string]$ProjectDirectory,
    [string]$RunId,
    [Nullable[datetimeoffset]]$Since,
    [datetimeoffset]$Until = [datetimeoffset]::Now,
    [ValidateRange(0, 2147483647)][Nullable[int]]$FromTurn,
    [ValidateRange(0, 2147483647)][Nullable[int]]$ToTurn,
    [string]$CallId,
    [switch]$SessionSummary,
    [ValidateRange(64, 32768)][int]$MaxPreviewChars = 2000,
    [switch]$Detail
)
$ErrorActionPreference = 'Stop'
if ($Since -and $Since -gt $Until) { throw 'Since must not be later than Until.' }
if ($null -ne $FromTurn -and $null -ne $ToTurn -and $FromTurn -gt $ToTurn) { throw 'FromTurn must not be later than ToTurn.' }
$logDirectory = Join-Path ([IO.Path]::GetFullPath($ProjectDirectory)) 'logs'
$invalidLines = 0
$rows = @(foreach ($file in (Get-ChildItem -LiteralPath $logDirectory -Filter 'adaptation-*.jsonl' -File | Sort-Object Name)) {
    # Bound each read to its initial length, even when another process is appending.
    $stream = [IO.File]::Open($file.FullName, 'Open', 'Read', [IO.FileShare]::ReadWrite)
    $snapshot = [IO.MemoryStream]::new()
    try {
        $remaining = $stream.Length
        $buffer = [byte[]]::new(65536)
        while ($remaining -gt 0) {
            $count = $stream.Read($buffer, 0, [int][Math]::Min($buffer.Length, $remaining))
            if ($count -eq 0) { break }
            $snapshot.Write($buffer, 0, $count)
            $remaining -= $count
        }
        $snapshot.Position = 0
        $reader = [IO.StreamReader]::new($snapshot)
        try {
            while ($null -ne ($line = $reader.ReadLine())) {
                if ([string]::IsNullOrWhiteSpace($line)) { continue }
                try { $row = $line | ConvertFrom-Json; $at = ([datetimeoffset]$row.at) }
                catch { $invalidLines++; continue }
                if ($at -le $Until) { $row }
            }
        }
        finally { $reader.Dispose() }
    }
    finally { $stream.Dispose(); $snapshot.Dispose() }
})
$rows = @($rows | Sort-Object { ([datetimeoffset]$_.at) })

function Sum-Field($items, [string]$field) {
    $values = @($items | ForEach-Object { if ($null -ne $_.$field) { $_.$field } })
    if ($values.Count -gt 0) { [double](($values | Measure-Object -Sum).Sum) }
    elseif (@($items).Count -eq 0) { 0 }
}
function Max-Field($items, [string]$field) {
    $values = @($items | ForEach-Object { if ($null -ne $_.$field) { $_.$field } })
    if ($values.Count -gt 0) { [double](($values | Measure-Object -Maximum).Maximum) }
}
function Stream-Summary($items) {
    $measured = @($items | Where-Object { $null -ne $_.entry.streamAttempt })
    $metrics = @($measured | ForEach-Object { $_.entry.streamAttempt })
    $durations = @($metrics | Where-Object { $null -ne $_.streamDurationMs })
    [ordered]@{
        measuredAttempts = $measured.Count; unmeasuredAttempts = @($items).Count - $measured.Count
        firstResponseMeasuredAttempts = @($metrics | Where-Object { $null -ne $_.firstResponseMs }).Count
        idleMeasuredAttempts = @($metrics | Where-Object { $null -ne $_.maximumIdleMs }).Count
        durationMeasuredAttempts = $durations.Count
        maximumFirstResponseSeconds = Seconds (Max-Field $metrics 'firstResponseMs')
        maximumIdleSeconds = Seconds (Max-Field $metrics 'maximumIdleMs')
        streamSeconds = if ($durations.Count) { Seconds (Sum-Field $durations 'streamDurationMs') } else { $null }
        firstResponseTimeouts = @($metrics | Where-Object { $_.timeoutStage -eq 'first-response' }).Count
        idleTimeouts = @($metrics | Where-Object { $_.timeoutStage -eq 'stream-idle' }).Count
        note = 'Each streamAttempt describes only the last HTTP attempt in its model operation; apiMs and waitingMs include all HTTP attempts and queue/backoff waits. Latency and idle gaps use maxima, duration sums only measured streams. Heartbeats count as network activity, not model progress. Missing measurements remain unknown.'
    }
}
function Get-Usage($entry) {
    if ($null -ne $entry.usage.inputTokens -and $null -ne $entry.usage.outputTokens) { $entry.usage }
    elseif ($null -ne $entry.inputTokens -and $null -ne $entry.outputTokens) { $entry }
}
function Seconds($milliseconds) {
    if ($null -ne $milliseconds) { [Math]::Round($milliseconds / 1000, 2) }
}
function Limit-Text($value, [int]$length = 240) {
    $text = [string]$value
    $text.Substring(0, [Math]::Min($length, $text.Length))
}
function Extract-CallFromMessage($message, [string]$targetId, [int]$previewLimit) {
    if ($null -eq $message) { return $null }
    $containers = @()
    if ($null -ne $message.toolCalls) { $containers += @($message.toolCalls) }
    if ($null -ne $message.tool_calls) { $containers += @($message.tool_calls) }
    foreach ($call in $containers) {
        $cid = if ($call.id) { [string]$call.id } elseif ($call.call_id) { [string]$call.call_id } elseif ($call.toolCallId) { [string]$call.toolCallId } elseif ($call.tool_call_id) { [string]$call.tool_call_id } else { '' }
        if ($cid -cne $targetId) { continue }
        $name = if ($call.name) { [string]$call.name } elseif ($call.function.name) { [string]$call.function.name } else { $null }
        $rawArgs = if ($null -ne $call.arguments) { $call.arguments } elseif ($null -ne $call.function.arguments) { $call.function.arguments } else { $null }
        $argText = if ($rawArgs -is [string]) { $rawArgs } elseif ($null -ne $rawArgs) { $rawArgs | ConvertTo-Json -Depth 8 -Compress } else { $null }
        return [ordered]@{
            source = 'toolCalls'
            callId = $cid
            name = $name
            argumentsPreview = if ($null -ne $argText) { Limit-Text $argText $previewLimit } else { $null }
            argumentsLength = if ($null -ne $argText) { $argText.Length } else { 0 }
        }
    }
    if ($null -ne $message.providerData) {
        $items = if ($message.providerData -is [Array]) { @($message.providerData) }
            elseif ($null -ne $message.providerData.output) { @($message.providerData.output) }
            else { @($message.providerData) }
        foreach ($item in $items) {
            if ($item.type -ne 'function_call') { continue }
            $cid = if ($item.call_id) { [string]$item.call_id } elseif ($item.id) { [string]$item.id } else { '' }
            if ($cid -cne $targetId) { continue }
            $rawArgs = $item.arguments
            $argText = if ($rawArgs -is [string]) { $rawArgs } elseif ($null -ne $rawArgs) { $rawArgs | ConvertTo-Json -Depth 8 -Compress } else { $null }
            return [ordered]@{
                source = 'providerData.function_call'
                callId = $cid
                name = [string]$item.name
                argumentsPreview = if ($null -ne $argText) { Limit-Text $argText $previewLimit } else { $null }
                argumentsLength = if ($null -ne $argText) { $argText.Length } else { 0 }
            }
        }
    }
    $null
}
function Extract-ResultFromMessage($message, [string]$targetId, [int]$previewLimit) {
    if ($null -eq $message) { return $null }
    $cid = if ($message.toolCallId) { [string]$message.toolCallId }
        elseif ($message.tool_call_id) { [string]$message.tool_call_id }
        elseif ($message.call_id) { [string]$message.call_id }
        else { '' }
    if ($cid -cne $targetId) { return $null }
    $raw = if ($null -ne $message.content) { $message.content } elseif ($null -ne $message.output) { $message.output } else { $null }
    $contentText = if ($raw -is [string]) { $raw } elseif ($null -ne $raw) { $raw | ConvertTo-Json -Depth 8 -Compress } else { '' }
    [ordered]@{
        role = $message.role
        callId = $cid
        contentLength = $contentText.Length
        contentPreview = Limit-Text $contentText $previewLimit
        truncated = ($contentText.Length -gt $previewLimit)
    }
}
function Inspect-ArchivedSessionCall([string]$path, [long]$byteLimit, [string]$targetId, [int]$previewLimit) {
    $evidence = [ordered]@{ call = $null; result = $null }
    if ($byteLimit -eq 0) { return $evidence }
    $stream = [IO.File]::Open($path, 'Open', 'Read', [IO.FileShare]::ReadWrite)
    $line = [IO.MemoryStream]::new()
    try {
        if ($byteLimit -lt 0 -or $stream.Length -lt $byteLimit) {
            throw 'Committed session history length is invalid or the archive is incomplete.'
        }
        $remaining = $byteLimit
        $buffer = [byte[]]::new(65536)
        $utf8 = [Text.UTF8Encoding]::new($false, $true)
        # The history writer commits whole LF-terminated records. Assemble one line at a time
        # before decoding UTF-8 so byte boundaries may fall inside a multibyte character.
        while ($remaining -gt 0) {
            $count = $stream.Read($buffer, 0, [int][Math]::Min($buffer.Length, $remaining))
            if ($count -eq 0) { throw 'Committed session history is incomplete.' }
            $remaining -= $count
            $start = 0
            while ($start -lt $count) {
                $end = [Array]::IndexOf($buffer, [byte]10, $start, $count - $start)
                if ($end -lt 0) {
                    $line.Write($buffer, $start, $count - $start)
                    break
                }
                $line.Write($buffer, $start, $end - $start)
                $start = $end + 1
                try {
                    $msg = $utf8.GetString($line.GetBuffer(), 0, [int]$line.Length) | ConvertFrom-Json
                } catch {
                    continue
                } finally {
                    $line.SetLength(0)
                }
                if ($null -eq $evidence.call) { $evidence.call = Extract-CallFromMessage $msg $targetId $previewLimit }
                if ($null -eq $evidence.result) { $evidence.result = Extract-ResultFromMessage $msg $targetId $previewLimit }
                if ($null -ne $evidence.call -and $null -ne $evidence.result) { return $evidence }
            }
        }
        if ($line.Length -gt 0) { throw 'Committed session history ends inside a record.' }
        $evidence
    }
    finally { $line.Dispose(); $stream.Dispose() }
}
function Read-SessionSummary([string]$projectRoot, [int]$previewLimit) {
    $sessionPath = Join-Path $projectRoot 'adaptation/current/session.json'
    if (-not (Test-Path -LiteralPath $sessionPath)) { return $null }
    $session = Get-Content -LiteralPath $sessionPath -Raw -Encoding UTF8 | ConvertFrom-Json
    $diagJson = if ($null -ne $session.verificationDiagnostics) { $session.verificationDiagnostics | ConvertTo-Json -Depth 8 -Compress } else { $null }
    $notesText = if ($null -ne $session.notes) {
        if ($session.notes -is [string]) { $session.notes } else { $session.notes | ConvertTo-Json -Depth 6 -Compress }
    } else { $null }
    [ordered]@{
        sessionPath = $sessionPath
        historyStorage = if ($null -ne $session.historyStorage) {
            [ordered]@{
                bytes = $session.historyStorage.bytes
                count = $session.historyStorage.count
                base = $session.historyStorage.base
                offset = $session.historyStorage.offset
            }
        } else { $null }
        legacyMessageCount = if ($null -ne $session.messages) { @($session.messages).Count } else { 0 }
        releaseFileCount = if ($null -ne $session.releaseFiles) { @($session.releaseFiles).Count } else { 0 }
        notesPreview = if ($null -ne $notesText) { Limit-Text $notesText $previewLimit } else { $null }
        verificationDiagnosticsPreview = if ($null -ne $diagJson) { Limit-Text $diagJson $previewLimit } else { $null }
    }
}
function Inspect-SessionCall([string]$projectRoot, [string]$targetId, [int]$previewLimit) {
    $sessionPath = Join-Path $projectRoot 'adaptation/current/session.json'
    if (-not (Test-Path -LiteralPath $sessionPath)) {
        return [ordered]@{ sessionFound = $false; historySource = $null; committedBytes = $null; call = $null; result = $null }
    }
    $session = Get-Content -LiteralPath $sessionPath -Raw -Encoding UTF8 | ConvertFrom-Json
    $foundCall = $null
    $foundResult = $null
    $historySource = 'legacy-messages'
    $committedBytes = $null
    if ($null -ne $session.historyStorage) {
        $historySource = 'session-history.jsonl'
        $committedBytes = [long]$session.historyStorage.bytes
        $historyPath = Join-Path (Split-Path $sessionPath -Parent) 'session-history.jsonl'
        $evidence = Inspect-ArchivedSessionCall $historyPath $committedBytes $targetId $previewLimit
        $foundCall = $evidence.call
        $foundResult = $evidence.result
    }
    elseif ($null -ne $session.messages) {
        foreach ($msg in @($session.messages)) {
            if ($null -eq $foundCall) { $foundCall = Extract-CallFromMessage $msg $targetId $previewLimit }
            if ($null -eq $foundResult) { $foundResult = Extract-ResultFromMessage $msg $targetId $previewLimit }
            if ($null -ne $foundCall -and $null -ne $foundResult) { break }
        }
    }
    [ordered]@{
        sessionFound = $true
        historySource = $historySource
        committedBytes = $committedBytes
        call = $foundCall
        result = $foundResult
    }
}
function Event-Reference($row) {
    [ordered]@{ at = $row.at; runId = $row.runId; turn = $row.turn; callId = $row.entry.call.id }
}
function Sample-Summary($items) {
    $scopes = @($items | Where-Object { $_.entry.operation -in @('local-preparation', 'tool', 'tool-end') })
    $measured = @($scopes | Where-Object { $null -ne $_.entry.sampleChecks })
    $metrics = @($measured | ForEach-Object { $_.entry.sampleChecks })
    $localMetrics = @($measured | Where-Object { $_.entry.operation -eq 'local-preparation' } | ForEach-Object { $_.entry.sampleChecks })
    $toolMetrics = @($measured | Where-Object { $_.entry.operation -in @('tool', 'tool-end') } | ForEach-Object { $_.entry.sampleChecks })
    $checks = if ($metrics.Count) { Sum-Field $metrics 'checks' } else { $null }
    $hits = if ($metrics.Count) { Sum-Field $metrics 'cacheHits' } else { $null }
    [ordered]@{
        measuredScopes = $measured.Count; unmeasuredScopes = $scopes.Count - $measured.Count
        seconds = if ($metrics.Count) { Seconds (Sum-Field $metrics 'elapsedMs') } else { $null }
        checks = $checks
        sampleCount = if ($metrics.Count) { Sum-Field $metrics 'sampleCount' } else { $null }
        sampleBytes = if ($metrics.Count) { Sum-Field $metrics 'sampleBytes' } else { $null }
        cacheHits = $hits
        cacheHitRate = if ($checks -gt 0) { [Math]::Round($hits / $checks, 4) } else { $null }
        localPreparationSeconds = if ($localMetrics.Count) { Seconds (Sum-Field $localMetrics 'elapsedMs') } else { $null }
        toolSeconds = if ($toolMetrics.Count) { Seconds (Sum-Field $toolMetrics 'elapsedMs') } else { $null }
        note = 'Measured sample-check time includes candidate scans, input hashes, cache checks and parser trials; it is already part of local preparation or tool time. Counts and bytes sum checked sample sets, including repeated/cache-hit checks, not unique files. Missing scopes remain unknown.'
    }
}

# Host steps use the same verifier but have no model tool-call ID.
$hostStarts = @{}
foreach ($row in $rows) {
    $entry = $row.entry
    if ($entry.operation -notin @('host-step-start', 'host-step-end')) { continue }
    $key = [string]$row.runId + ':' + [string]$entry.fingerprint
    if ($entry.operation -eq 'host-step-start') {
        $hostStarts[$key] = $row
        continue
    }
    $start = $hostStarts[$key]
    $selectors = if ($null -ne $entry.selectors) { $entry.selectors } else { $start.entry.selectors }
    $entry | Add-Member -NotePropertyName tool -NotePropertyValue $entry.step -Force
    $entry | Add-Member -NotePropertyName caller -NotePropertyValue 'host' -Force
    $entry | Add-Member -NotePropertyName call -NotePropertyValue ([pscustomobject]@{ name = $entry.step; selectors = $selectors }) -Force
    if ($entry.passed -is [bool]) {
        $entry | Add-Member -NotePropertyName status -NotePropertyValue $(if ($entry.passed) { 'completed' } else { 'failed' }) -Force
    }
    if ($null -eq $entry.result) {
        $entry | Add-Member -NotePropertyName result -NotePropertyValue ([pscustomobject]@{}) -Force
        foreach ($field in @('stage', 'passed', 'issues', 'error')) {
            if ($null -ne $entry.$field) { $entry.result | Add-Member -NotePropertyName $field -NotePropertyValue $entry.$field -Force }
        }
    }
    $hostStarts.Remove($key)
}

# Rust logs tool starts and ends separately; only ends count as completed calls.
# Keep selectors from starts when the matching end does not repeat them.
$toolStarts = [Collections.Generic.Dictionary[string, object]]::new([StringComparer]::Ordinal)
foreach ($row in $rows) {
    $entry = $row.entry
    if ($entry.operation -notin @('tool-start', 'tool-end')) { continue }
    $key = [string]$row.runId + ':' + [string]$entry.call.id
    if ($entry.operation -eq 'tool-start') {
        if ($entry.call.id) { $toolStarts[$key] = $row }
        continue
    }
    $start = if ($entry.call.id) { $toolStarts[$key] }
    if ($start) {
        foreach ($field in @('name', 'selectors', 'argumentFingerprint')) {
            if ($null -eq $entry.call.$field -and $null -ne $start.entry.call.$field) {
                $entry.call | Add-Member -NotePropertyName $field -NotePropertyValue $start.entry.call.$field -Force
            }
        }
        [void]$toolStarts.Remove($key)
    }
    if (-not $entry.tool) { $entry | Add-Member -NotePropertyName tool -NotePropertyValue $entry.call.name -Force }
    if (-not $entry.status -and $entry.success -is [bool]) {
        $entry | Add-Member -NotePropertyName status -NotePropertyValue $(if ($entry.success) { 'completed' } else { 'failed' }) -Force
    }
}

# Recovery events describe the previous failed attempt, not another model call.
# Associate before applying Since so a window cannot count a retry as a new attempt.
$attempts = [Collections.Generic.List[object]]::new()
$lastAttempt = @{}
$unmatchedUsageEvents = @()
foreach ($row in $rows) {
    $key = [string]$row.runId
    if ($row.entry.operation -eq 'model') {
        $attempt = [pscustomobject]@{ row = $row; usage = $null; usageSource = $null }
        $usage = Get-Usage $row.entry
        if ($usage) { $attempt.usage = $usage; $attempt.usageSource = 'model' }
        $attempts.Add($attempt)
        $lastAttempt[$key] = $attempt
    }
    elseif ($row.entry.operation -in @('output-limit-recovery', 'model-retry') -and ($usage = Get-Usage $row.entry)) {
        $previous = $lastAttempt[$key]
        if ($previous -and $previous.row.turn -eq $row.turn -and $previous.row.entry.status -in @('failed', 'cancelled')) {
            if (-not $previous.usage) { $previous.usage = $usage; $previous.usageSource = $row.entry.operation }
        }
        else { $unmatchedUsageEvents += $row }
    }
}
function In-Window($row) {
    (-not $RunId -or $row.runId -eq $RunId) -and (-not $Since -or ([datetimeoffset]$row.at) -ge $Since) -and
        ($null -eq $FromTurn -or $row.turn -ge $FromTurn) -and ($null -eq $ToTurn -or $row.turn -le $ToTurn)
}
$rows = @($rows | Where-Object { In-Window $_ })
if ($CallId) {
    $matchedRows = @($rows | Where-Object { $_.entry.call.id -ceq $CallId } | ForEach-Object {
        [ordered]@{
            at = $_.at
            runId = $_.runId
            turn = $_.turn
            operation = $_.entry.operation
            tool = if ($_.entry.tool) { $_.entry.tool } else { $_.entry.call.name }
            status = $_.entry.status
            seconds = Seconds $_.entry.elapsedMs
            outputBytes = $_.entry.outputBytes
            selectors = $_.entry.call.selectors
            error = if ($_.entry.error) { Limit-Text $_.entry.error $MaxPreviewChars } elseif ($_.entry.result.error) { Limit-Text $_.entry.result.error $MaxPreviewChars } else { $null }
            result = $_.entry.result
        }
    })
    $sessionEvidence = Inspect-SessionCall ([IO.Path]::GetFullPath($ProjectDirectory)) $CallId $MaxPreviewChars
    $callOutput = [ordered]@{
        project = [IO.Path]::GetFullPath($ProjectDirectory)
        callId = $CallId
        logEvents = $matchedRows
        session = $sessionEvidence
        note = 'Targeted call lookup reads only committed bytes within historyStorage.bytes (or legacy session.messages), matches toolCallId/tool_call_id/call_id and providerData function_call items, and omits reasoning or encrypted providerData.'
    }
    if ($SessionSummary) {
        $callOutput.sessionSummary = Read-SessionSummary ([IO.Path]::GetFullPath($ProjectDirectory)) $MaxPreviewChars
    }
    $callOutput | ConvertTo-Json -Depth 12 -Compress:(-not $Detail)
    return
}
if ($rows.Count -eq 0) { throw 'No adaptation timing events found in the selected window.' }
$attempts = @($attempts | Where-Object { In-Window $_.row })
$modelRows = @($attempts | ForEach-Object { $_.row })
$toolRows = @($rows | Where-Object { $_.entry.operation -in @('tool', 'tool-end', 'host-step-end') })

function Usage-Summary($items) {
    $known = @($items | Where-Object { $_.usage })
    $entries = @($known | ForEach-Object { $_.usage })
    $cacheEntries = @($entries | Where-Object { $null -ne $_.cachedTokens -and $_.estimated -ne $true })
    $cacheInput = Sum-Field $cacheEntries 'inputTokens'
    $cached = if ($cacheEntries.Count -gt 0) { Sum-Field $cacheEntries 'cachedTokens' } else { $null }
    [ordered]@{
        attempts = @($items).Count
        failed = @($items | Where-Object { $_.row.entry.status -in @('failed', 'cancelled') }).Count
        inputTokens = if ($known.Count -gt 0 -or @($items).Count -eq 0) { Sum-Field $entries 'inputTokens' } else { $null }
        outputTokens = if ($known.Count -gt 0 -or @($items).Count -eq 0) { Sum-Field $entries 'outputTokens' } else { $null }
        cachedTokens = $cached
        uncachedTokens = if ($null -ne $cached) { $cacheInput - $cached } else { $null }
        cacheMeasuredInputTokens = $cacheInput
        cacheHitRate = if ($cacheInput -gt 0) { [Math]::Round($cached / $cacheInput, 4) } else { $null }
        cacheUsageRequests = $cacheEntries.Count
        missingCacheUsage = @($items).Count - $cacheEntries.Count
        recoveredFailureUsage = @($known | Where-Object { $_.usageSource -ne 'model' }).Count
        missingUsage = @($items).Count - $known.Count
        zeroUsageFields = @($known | Where-Object { $_.usage.inputTokens -eq 0 -or $_.usage.outputTokens -eq 0 }).Count
    }
}
function Tool-Reference($row) {
    $item = Event-Reference $row
    $item.tool = $row.entry.tool
    $item.caller = if ($row.entry.caller -eq 'host') { 'host' } else { 'model' }
    $item.seconds = Seconds $row.entry.elapsedMs
    $item.status = $row.entry.status
    if ($null -ne $row.entry.sampleChecks) { $item.sampleChecks = $row.entry.sampleChecks }
    if ($null -ne $row.entry.outputBytes) { $item.outputBytes = $row.entry.outputBytes }
    if ($row.entry.call.selectors.path) { $item.path = $row.entry.call.selectors.path }
    if ($row.entry.result.stage) { $item.stage = $row.entry.result.stage }
    if ($row.entry.error -match '\[([a-z][a-z0-9-]+)\]') { $item.validationStage = $Matches[1] }
    if ($row.entry.result.phase) { $item.phase = $row.entry.result.phase }
    if ($null -ne $row.entry.result.timedOut) { $item.timedOut = $row.entry.result.timedOut }
    if ($null -ne $row.entry.result.passed) { $item.passed = $row.entry.result.passed }
    foreach ($field in @('exitCode', 'reportError', 'scriptSha256', 'revision', 'report')) {
        if ($null -ne $row.entry.result.$field) { $item[$field] = $row.entry.result.$field }
    }
    if ($row.entry.tool -eq 'test_adapter') {
        foreach ($field in @('reused', 'coveragePending', 'units', 'extractedSourceCount', 'extractedSources', 'compileMs', 'discoveryMs', 'verificationMs', 'fingerprintMs', 'fingerprintStats', 'verificationStagesMs', 'performanceOpportunities')) {
            if ($null -ne $row.entry.result.$field) { $item[$field] = $row.entry.result.$field }
        }
    }
    if ($row.entry.error) { $item.error = Limit-Text $row.entry.error }
    elseif ($row.entry.result.error) { $item.error = Limit-Text $row.entry.result.error }
    $item
}
function History-Transition($row) {
    $before = $modelRows | Where-Object { $_.runId -eq $row.runId -and ([datetimeoffset]$_.at) -lt ([datetimeoffset]$row.at) } | Select-Object -Last 1
    $after = $modelRows | Where-Object { $_.runId -eq $row.runId -and ([datetimeoffset]$_.at) -gt ([datetimeoffset]$row.at) } | Select-Object -First 1
    $item = Event-Reference $row
    if ($row.entry.reason) { $item.reason = $row.entry.reason }
    $item.beforeVisibleBytes = $before.entry.visibleHistoryBytes; $item.afterVisibleBytes = $after.entry.visibleHistoryBytes
    $item.beforeRetainedBytes = $before.entry.retainedHistoryBytes; $item.afterRetainedBytes = $after.entry.retainedHistoryBytes
    $beforeUsage = if ($before) { Get-Usage $before.entry }
    $afterUsage = if ($after) { Get-Usage $after.entry }
    $item.beforeInputTokens = $beforeUsage.inputTokens; $item.afterInputTokens = $afterUsage.inputTokens
    $item.beforeCachedTokens = $beforeUsage.cachedTokens; $item.afterCachedTokens = $afterUsage.cachedTokens
    $item
}
$tools = @($toolRows | Group-Object { $_.entry.tool } | ForEach-Object {
    $entries = @($_.Group | ForEach-Object { $_.entry })
    [pscustomobject]@{ tool = $_.Name; calls = $_.Count
        seconds = Seconds (Sum-Field $entries 'elapsedMs')
        failures = @($entries | Where-Object { $_.status -eq 'failed' }).Count
        outputBytes = Sum-Field $entries 'outputBytes'
        resultCharacters = Sum-Field $entries 'resultCharacters' }
} | Sort-Object seconds -Descending)
$runs = @($rows | Where-Object { $_.runId } | Group-Object runId | ForEach-Object {
    $group = $_.Group
    $start = $group | Where-Object { $_.entry.operation -eq 'run-start' } | Select-Object -First 1
    $modelStart = $group | Where-Object { $_.entry.operation -eq 'model-start' } | Select-Object -First 1
    $preparation = $group | Where-Object { $_.entry.operation -eq 'local-preparation' } | Select-Object -Last 1
    $end = $group | Where-Object { $_.entry.operation -eq 'run-end' } | Select-Object -Last 1
    $runAttempts = @($attempts | Where-Object { $_.row.runId -eq $group[0].runId })
    $item = [ordered]@{ runId = $_.Name; firstEvent = $group[0].at; lastEvent = $group[-1].at
        status = if ($end) { $end.entry.status } else { 'no-run-end-observed' }
        usage = Usage-Summary $runAttempts }
    if ($start) {
        $item.model = if ($modelStart) { $modelStart.entry.model } else { $start.entry.model }
        $item.maximumTokens = $start.entry.maximumTokens
        if ($null -ne $start.entry.maximumTurns) {
            $item.maximumTurns = $start.entry.maximumTurns
        }
        $item.fixedInstructionBytes = $start.entry.fixedInstructionBytes
        $item.registeredToolCount = $start.entry.registeredToolCount
        foreach ($field in @('softwareVersion', 'buildGitHash', 'maximumOutputTokens', 'analysisRequestTimeoutMs', 'analysisStreaming', 'analysisFirstResponseTimeoutMs', 'analysisStreamIdleTimeoutMs')) {
            $item[$field] = $start.entry.$field
        }
    }
    $item.sampleChecks = Sample-Summary $group
    $item.streams = Stream-Summary @($runAttempts | ForEach-Object { $_.row })
    if ($null -ne $preparation.entry.preparationSkips -or $null -ne $preparation.entry.automaticArchiveTrials -or $null -ne $preparation.entry.automaticTemplate) {
        $item.localPreparation = [ordered]@{
            discoveryCandidates = $preparation.entry.discoveryCandidates
            skips = $preparation.entry.preparationSkips
            archiveTrials = $preparation.entry.automaticArchiveTrials
            template = $preparation.entry.automaticTemplate | Select-Object templateId,status,stage,diagnostics,resourceVerificationPassed,verificationStage,duplicateScripts,uninstallArchive,movieProbe
        }
    }
    if ($end) {
        $hostUsage = Get-Usage $end.entry
        $item.hostRunTokens = if ($null -ne $end.entry.tokens) { $end.entry.tokens }
            elseif ($hostUsage) { $hostUsage.inputTokens + $hostUsage.outputTokens } else { $null }
        if ($hostUsage) {
            $item.hostRunUsage = [ordered]@{ inputTokens = $hostUsage.inputTokens; outputTokens = $hostUsage.outputTokens
                cachedTokens = $hostUsage.cachedTokens; estimated = $hostUsage.estimated }
        }
    }
    [pscustomobject]$item
} | Sort-Object firstEvent)
$writes = @($toolRows | Where-Object { $_.entry.tool -in @('write_file', 'replace_text') -and $_.entry.status -eq 'completed' })
$sourceWrites = @($writes | Where-Object { $_.entry.call.selectors.path -match '^src[\\/]' -and $_.entry.result.changed -ne $false })
function Verification-Scope($row) {
    $selectors = $row.entry.call.selectors
    $stage = $row.entry.result.stage
    if ($selectors.discoveryOnly -eq $true -or $stage -eq 'discovery') { 'discovery' }
    elseif ($stage -eq 'member-retest') { 'member-retest' }
    elseif ($selectors.fullBuildOnly -eq $true -or $stage -eq 'full-build-retest') { 'full-build-retest' }
    elseif ($stage -eq 'trial' -or $selectors.trialFilesCount -gt 0 -or ($null -ne $selectors.trialFiles -and @($selectors.trialFiles).Count -gt 0)) { 'trial' }
    elseif ($stage -in @('full', 'verification', 'finish-ready') -or $null -ne $selectors) { 'full' }
    else { 'unknown' }
}
$verificationTests = @($toolRows | Where-Object { $_.entry.tool -eq 'test_adapter' })
$fullTests = @($verificationTests | Where-Object { (Verification-Scope $_) -eq 'full' })
$lastTest = $fullTests | Select-Object -Last 1
$prefixRows = @($modelRows | Where-Object { $null -ne $_.entry.contextComponents.requestPrefix })
$result = [ordered]@{
    project = [IO.Path]::GetFullPath($ProjectDirectory)
    window = [ordered]@{ since = $Since; until = $Until.ToString('o'); fromTurn = $FromTurn; toTurn = $ToTurn; firstEvent = $rows[0].at; lastEvent = $rows[-1].at }
    usage = Usage-Summary $attempts
    requestPrefixes = [ordered]@{
        preserved = @($prefixRows | Where-Object { $_.entry.contextComponents.requestPrefix.preserved -eq $true }).Count
        changed = @($prefixRows | Where-Object { $_.entry.contextComponents.requestPrefix.preserved -eq $false }).Count
        boundaries = @($prefixRows | Where-Object { $null -eq $_.entry.contextComponents.requestPrefix.preserved }).Count
        missing = $modelRows.Count - $prefixRows.Count
    }
    timing = [ordered]@{
        modelSeconds = Seconds (Sum-Field @($modelRows | ForEach-Object { $_.entry }) 'elapsedMs')
        apiSeconds = Seconds (Sum-Field @($modelRows | ForEach-Object { $_.entry }) 'apiMs')
        waitingSeconds = Seconds (Sum-Field @($modelRows | ForEach-Object { $_.entry }) 'waitingMs')
        toolSeconds = Seconds (Sum-Field @($toolRows | ForEach-Object { $_.entry }) 'elapsedMs')
        toolCalls = $toolRows.Count
        modelToolCalls = @($toolRows | Where-Object { $_.entry.caller -ne 'host' }).Count
        hostSteps = @($toolRows | Where-Object { $_.entry.caller -eq 'host' }).Count
        rejectedToolBatches = @($rows | Where-Object { $_.entry.operation -eq 'tool-batch-rejected' }).Count
    }
    sampleChecks = Sample-Summary $rows
    streams = Stream-Summary $modelRows
    coverage = [ordered]@{
        skippedInvalidLines = $invalidLines
        legacyRows = @($rows | Where-Object { -not $_.schemaVersion -or $_.schemaVersion -lt 2 }).Count
        unmatchedUsageEvents = @($unmatchedUsageEvents | Where-Object { In-Window $_ }).Count
        toolStartsWithoutEnd = @($toolStarts.Values | Where-Object { In-Window $_ }).Count
        hostStartsWithoutEnd = @($hostStarts.Values | Where-Object { In-Window $_ }).Count
        missingToolSelectors = @($toolRows | Where-Object { $null -eq $_.entry.call.selectors }).Count
        missingModelHistory = @($modelRows | Where-Object { $null -eq $_.entry.visibleHistoryBytes }).Count
        missingContextComponents = @($modelRows | Where-Object { $null -eq $_.entry.contextComponents }).Count
        missingBuildIdentity = @($runs | Where-Object { -not $_.softwareVersion -or -not $_.buildGitHash -or $_.buildGitHash -eq 'unknown' }).Count
        note = 'Tokens are recorded counters, including associated failed-attempt recovery usage once; absent/zero usage is not estimated. Host run totals may be cumulative across resumed runs and include estimates. Tool starts are not counted again as calls. Missing selectors/stage leave verification scope unknown. Missing run-end does not establish activity. Invalid lines include an incomplete tail; metadata does not prove semantic progress.'
    }
    runCount = $runs.Count
    runs = @($runs | Select-Object -Last 6 | ForEach-Object {
        [ordered]@{ runId = $_.runId; status = $_.status; model = $_.model; usage = $_.usage
            softwareVersion = $_.softwareVersion; buildGitHash = $_.buildGitHash
            maximumOutputTokens = $_.maximumOutputTokens; analysisRequestTimeoutMs = $_.analysisRequestTimeoutMs
            analysisStreaming = $_.analysisStreaming; analysisFirstResponseTimeoutMs = $_.analysisFirstResponseTimeoutMs
            analysisStreamIdleTimeoutMs = $_.analysisStreamIdleTimeoutMs; streams = $_.streams
            localPreparation = $_.localPreparation
            sampleChecks = $_.sampleChecks }
    })
    milestones = [ordered]@{
        sourceEdits = $sourceWrites.Count
        writesWithoutPath = @($writes | Where-Object { -not $_.entry.call.selectors.path }).Count
        verificationCalls = $verificationTests.Count
        fullVerificationCalls = $fullTests.Count
        discoveryVerificationCalls = @($verificationTests | Where-Object { (Verification-Scope $_) -eq 'discovery' }).Count
        trialVerificationCalls = @($verificationTests | Where-Object { (Verification-Scope $_) -eq 'trial' }).Count
        memberRetestCalls = @($verificationTests | Where-Object { (Verification-Scope $_) -eq 'member-retest' }).Count
        fullBuildRetestCalls = @($verificationTests | Where-Object { (Verification-Scope $_) -eq 'full-build-retest' }).Count
        unknownVerificationCalls = @($verificationTests | Where-Object { (Verification-Scope $_) -eq 'unknown' }).Count
        checkpoints = @($toolRows | Where-Object { $_.entry.tool -eq 'checkpoint' -and $_.entry.status -eq 'completed' }).Count
        checkpointRequests = @($rows | Where-Object { $_.entry.operation -eq 'checkpoint-request' }).Count
        automaticCompactions = @($rows | Where-Object { $_.entry.operation -eq 'history-compacted' }).Count
        implementationReviews = @($rows | Where-Object { $_.entry.operation -eq 'implementation-review' }).Count
        lastSourceEdit = if ($sourceWrites.Count) { Tool-Reference $sourceWrites[-1] } else { $null }
        lastFullVerification = if ($lastTest) { Tool-Reference $lastTest } else { $null }
        modelCallsSinceLastVerification = if ($lastTest) { @($modelRows | Where-Object { ([datetimeoffset]$_.at) -gt ([datetimeoffset]$lastTest.at) }).Count } else { $null }
    }
    topToolsByTime = @($tools | Select-Object -First 5)
    slowestToolCalls = @($toolRows | Sort-Object { $_.entry.elapsedMs } -Descending | Select-Object -First 3 | ForEach-Object { Tool-Reference $_ })
    largestToolOutputs = @($toolRows | Where-Object { $_.entry.outputBytes -gt 0 } | Sort-Object { $_.entry.outputBytes } -Descending | Select-Object -First 3 | ForEach-Object { Tool-Reference $_ })
    recentFailures = @($rows | Where-Object { $_.entry.status -in @('failed', 'cancelled') -and $_.entry.operation -in @('model', 'tool', 'tool-end', 'host-step-end') } | Select-Object -Last 3 | ForEach-Object {
        if ($_.entry.operation -in @('tool', 'tool-end', 'host-step-end')) { Tool-Reference $_ }
        else {
            $item = Event-Reference $_
            $item.operation = 'model'; $item.status = $_.entry.status; $item.failureCode = $_.entry.failureCode
            $item.error = $_.entry.error
            $item.detail = $_.entry.diagnostic.detail
            $item.requestId = $_.entry.diagnostic.requestId
            $item.seconds = Seconds $_.entry.elapsedMs
            $item.streamAttempt = $_.entry.streamAttempt
            $item
        }
    })
}
if ($Detail) {
    $result.runs = $runs
    $result.tools = $tools
    $result.sampleCheckEvents = @($rows | Where-Object { $null -ne $_.entry.sampleChecks } | ForEach-Object {
        $item = Event-Reference $_
        $item.operation = $_.entry.operation; $item.tool = $_.entry.tool
        $item.parentSeconds = Seconds $_.entry.elapsedMs; $item.metrics = $_.entry.sampleChecks
        $item
    })
    $result.repeatedArguments = @($toolRows | Where-Object { $_.entry.call.argumentFingerprint } |
        Group-Object { $_.entry.tool + ':' + $_.entry.call.argumentFingerprint } | Where-Object Count -gt 1 |
        Sort-Object Count -Descending | Select-Object -First 20 | ForEach-Object {
            [pscustomobject]@{ tool = $_.Group[0].entry.tool; calls = $_.Count
                selectors = $_.Group[0].entry.call.selectors
                callIds = @($_.Group | Select-Object -First 4 | ForEach-Object { $_.entry.call.id }) }
        })
    $result.identicalResults = @($toolRows | Where-Object { $_.entry.resultFingerprint } |
        Group-Object { $_.entry.tool + ':' + $_.entry.resultFingerprint } | Where-Object Count -gt 1 |
        Sort-Object Count -Descending | Select-Object -First 12 | ForEach-Object {
            [pscustomobject]@{ tool = $_.Group[0].entry.tool; calls = $_.Count
                resultFingerprint = $_.Group[0].entry.resultFingerprint
                callIds = @($_.Group | Select-Object -First 4 | ForEach-Object { $_.entry.call.id }) }
        })
    $result.rejectedBatches = @($rows | Where-Object { $_.entry.operation -eq 'tool-batch-rejected' } | ForEach-Object {
        $item = Event-Reference $_
        $item.tools = $_.entry.tools; $item.error = $_.entry.error
        $item
    })
    $result.checkpointHistory = @($toolRows | Where-Object { $_.entry.tool -eq 'checkpoint' -and $_.entry.status -eq 'completed' } |
        Select-Object -Last 3 | ForEach-Object { History-Transition $_ })
    $result.historyCompactions = @($rows | Where-Object { $_.entry.operation -eq 'history-compacted' } |
        Select-Object -Last 6 | ForEach-Object { History-Transition $_ })
    $result.modelTurns = @($attempts | ForEach-Object {
        $item = Event-Reference $_.row
        $item.status = $_.row.entry.status; $item.usageSource = $_.usageSource
        $item.inputTokens = $_.usage.inputTokens; $item.outputTokens = $_.usage.outputTokens
        $item.cachedTokens = $_.usage.cachedTokens
        $item.uncachedTokens = if ($null -ne $_.usage.cachedTokens -and $_.usage.estimated -ne $true) { $_.usage.inputTokens - $_.usage.cachedTokens } else { $null }
        $item.seconds = Seconds $_.row.entry.elapsedMs
        $item.apiSeconds = Seconds $_.row.entry.apiMs; $item.waitingSeconds = Seconds $_.row.entry.waitingMs
        $item.streamAttempt = $_.row.entry.streamAttempt
        $item.visibleHistoryBytes = $_.row.entry.visibleHistoryBytes
        $item.instructionBytes = $_.row.entry.instructionBytes; $item.toolDefinitionBytes = $_.row.entry.toolDefinitionBytes
        $item.instructionFingerprint = $_.row.entry.instructionFingerprint
        $item.toolDefinitionFingerprint = $_.row.entry.toolDefinitionFingerprint
        $item.contextComponents = $_.row.entry.contextComponents
        $item.verificationConfigured = $_.row.entry.verificationConfigured
        $item
    })
}
if ($SessionSummary) {
    $result.sessionSummary = Read-SessionSummary ([IO.Path]::GetFullPath($ProjectDirectory)) $MaxPreviewChars
}
$result | ConvertTo-Json -Depth 12 -Compress:(-not $Detail)
