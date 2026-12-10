$ErrorActionPreference = 'Stop'
$target = $env:SSH_DASH_UPDATE_TARGET
$stage = $env:SSH_DASH_UPDATE_STAGE
$payload = Join-Path $stage 'download'
$backup = Join-Path $stage 'previous'
$parentExited = $false
$restart = $false
$locked = $false
$mutex = [Threading.Mutex]::new($false, "Local\SSHDashUpdate-$env:SSH_DASH_UPDATE_OLD_DIGEST")

try {
    $app = Get-Process -Id ([int]$env:SSH_DASH_UPDATE_PID) -ErrorAction SilentlyContinue
    if ($app) { Wait-Process -InputObject $app -Timeout 45 -ErrorAction Stop }
    $parentExited = $true
    try { $locked = $mutex.WaitOne([TimeSpan]::FromSeconds(15)) }
    catch [Threading.AbandonedMutexException] { $locked = $true }
    if (-not $locked) { throw 'Un altro aggiornamento è già in corso.' }

    $currentHash = (Get-FileHash -LiteralPath $target -Algorithm SHA256).Hash
    if ($currentHash -eq $env:SSH_DASH_UPDATE_DIGEST) { return }
    if ($currentHash -ne $env:SSH_DASH_UPDATE_OLD_DIGEST) {
        throw 'Il file installato è cambiato durante il download.'
    }
    $restart = $true
    if ((Get-FileHash -LiteralPath $payload -Algorithm SHA256).Hash -ne $env:SSH_DASH_UPDATE_DIGEST) {
        throw "Il file scaricato è cambiato prima dell’installazione."
    }
    [IO.File]::Replace($payload, $target, $backup)
    try {
        Start-Process -FilePath $target -WorkingDirectory (Split-Path -Parent $target) -ErrorAction Stop
        $restart = $false
    } catch {
        [IO.File]::Replace($backup, $target, $payload)
        throw
    }
} catch {
    try {
        [IO.File]::WriteAllText($env:SSH_DASH_UPDATE_ERROR, "Aggiornamento non applicato. $($_.Exception.Message)")
    } catch {}
    if ($parentExited -and $restart -and (Test-Path -LiteralPath $target -PathType Leaf)) {
        Start-Process -FilePath $target -WorkingDirectory (Split-Path -Parent $target) -ErrorAction SilentlyContinue
    }
} finally {
    if ($locked) { $mutex.ReleaseMutex() }
    $mutex.Dispose()
    if (Test-Path -LiteralPath $payload) { Remove-Item -LiteralPath $payload -ErrorAction SilentlyContinue }
    if (Test-Path -LiteralPath $backup) {
        # If rollback itself failed, keep the old EXE in the staging directory.
        if (-not $restart) { Remove-Item -LiteralPath $backup -ErrorAction SilentlyContinue }
    }
    try { [IO.Directory]::Delete($stage, $false) } catch {}
}
