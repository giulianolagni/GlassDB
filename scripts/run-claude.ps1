<#
.SYNOPSIS
  Headless Claude Code runner with JSON validation, full logging, automatic
  quota/rate-limit waiting (60s heartbeat + --continue resume), and real-error
  anti-loop retries.
#>
[CmdletBinding()]
param(
    [Parameter(Mandatory = $true)]
    [string]$PromptFile,

    [string]$Phase = "0",

    [ValidateSet("low", "medium", "high")]
    [string]$Effort = "medium",

    [int]$MaxRealErrorRetries = 3,

    [switch]$NoSessionPersistence
)

$ErrorActionPreference = "Continue"
$OutputEncoding = [System.Text.UTF8Encoding]::new($false)
[Console]::OutputEncoding = [System.Text.UTF8Encoding]::new($false)

$RepoRoot = Split-Path -Parent $PSScriptRoot
Push-Location $RepoRoot

try {
    if (-not (Test-Path $PromptFile)) {
        Write-Error "PromptFile not found: $PromptFile"
        exit 2
    }

    $LogsDir = Join-Path $RepoRoot ".logs"
    if (-not (Test-Path $LogsDir)) {
        New-Item -ItemType Directory -Path $LogsDir -Force | Out-Null
    }

    $Timestamp = Get-Date -Format "yyyyMMdd-HHmmss"
    $LogFile = Join-Path $LogsDir "fase-$Phase-$Timestamp.log"
    $OriginalPrompt = Get-Content -Raw -Encoding UTF8 $PromptFile

    $LimitPattern = '(?i)(hit your limit|usage limit|rate limit|limit reached|resets\s+\d|resets\s+at|\b429\b|overloaded_error|quota exceeded)'
    $SessionExpiredPattern = '(?i)(no conversation found|session.*(expired|not found)|could not resume)'
    $FlagErrorPattern = '(?i)(unknown option|unrecognized option|invalid.*permission-mode)'

    $UseDangerouslySkip = $false

    function Write-LogLine {
        param([string]$Text)
        $Text | Out-File -FilePath $LogFile -Append -Encoding UTF8
    }

    function Get-GitStateFingerprint {
        $head = (git rev-parse HEAD 2>$null)
        if ($LASTEXITCODE -ne 0) { $head = "NO_HEAD" }
        $status = ((git status --porcelain 2>$null) -join "`n")
        return "$head`n---`n$status"
    }

    function Invoke-ClaudeOnce {
        param(
            [string]$PromptText,
            [switch]$ContinueSession,
            [int]$MaxTurns = 0
        )

        $cliArgs = @("-p", "--output-format", "json")
        if ($UseDangerouslySkip) {
            $cliArgs += "--dangerously-skip-permissions"
        } else {
            $cliArgs += @("--permission-mode", "bypassPermissions")
        }
        $cliArgs += @("--effort", $Effort)
        if ($ContinueSession) {
            $cliArgs += "--continue"
        }
        if ($NoSessionPersistence) {
            $cliArgs += "--no-session-persistence"
        }
        if ($MaxTurns -gt 0) {
            $cliArgs += @("--max-turns", "$MaxTurns")
        }

        $header = "`n===== [$(Get-Date -Format 'yyyy-MM-dd HH:mm:ss')] claude $($cliArgs -join ' ') ====="
        Write-LogLine $header

        $rawOutput = $PromptText | & claude @cliArgs 2>&1
        $exitCode = $LASTEXITCODE
        $combined = ($rawOutput | ForEach-Object { $_.ToString() }) -join "`n"
        Write-LogLine $combined
        Write-LogLine "===== EXIT CODE: $exitCode ====="

        # Fallback if bypassPermissions flag isn't accepted by this CLI version
        if (-not $UseDangerouslySkip -and $exitCode -ne 0 -and $combined -match $FlagErrorPattern) {
            Write-Warning "Flag --permission-mode bypassPermissions rejected; falling back to --dangerously-skip-permissions"
            $script:UseDangerouslySkip = $true
            return Invoke-ClaudeOnce -PromptText $PromptText -ContinueSession:$ContinueSession -MaxTurns $MaxTurns
        }

        $parsed = $null
        $jsonLine = $null
        $lines = $combined -split "`r?`n"
        for ($i = $lines.Length - 1; $i -ge 0; $i--) {
            $candidate = $lines[$i].Trim()
            if ($candidate.StartsWith("{") -and $candidate.EndsWith("}")) {
                $jsonLine = $candidate
                break
            }
        }
        if ($jsonLine) {
            try {
                $parsed = $jsonLine | ConvertFrom-Json
            } catch {
                $parsed = $null
            }
        }

        $isError = $true
        $resultText = $combined
        if ($null -ne $parsed) {
            if ($null -ne $parsed.is_error) {
                $isError = [bool]$parsed.is_error
            } elseif ($exitCode -eq 0) {
                $isError = $false
            }
            if ($null -ne $parsed.result) {
                $resultText = [string]$parsed.result
            } elseif ($null -ne $parsed.error) {
                $resultText = [string]$parsed.error
            }
        }

        $isLimit = $false
        if ($exitCode -ne 0 -or $isError) {
            if ($combined -match $LimitPattern -or $resultText -match $LimitPattern) {
                $isLimit = $true
            }
        }

        return [pscustomobject]@{
            ExitCode   = $exitCode
            IsError    = $isError
            IsLimit    = $isLimit
            ResultText = $resultText
            RawOutput  = $combined
            Json       = $parsed
        }
    }

    function Get-WaitSecondsFromMessage {
        param([string]$Message)

        $now = Get-Date
        # Match patterns like "resets 3am", "resets 14:30", "resets at 2:15pm", "resets 3:00 PM"
        if ($Message -match '(?i)resets?(?:\s+at)?\s+(\d{1,2})(?::(\d{2}))?\s*(am|pm)?') {
            $hour = [int]$Matches[1]
            $minute = if ($Matches[2]) { [int]$Matches[2] } else { 0 }
            $ampm = if ($Matches[3]) { $Matches[3].ToLowerInvariant() } else { "" }

            if ($ampm -eq "pm" -and $hour -lt 12) { $hour += 12 }
            if ($ampm -eq "am" -and $hour -eq 12) { $hour = 0 }

            if ($hour -ge 0 -and $hour -le 23 -and $minute -ge 0 -and $minute -le 59) {
                $target = Get-Date -Hour $hour -Minute $minute -Second 0
                if ($target -le $now) {
                    $target = $target.AddDays(1)
                }
                # Add 2-minute safety margin
                $target = $target.AddMinutes(2)
                $secs = [int][Math]::Ceiling(($target - $now).TotalSeconds)
                if ($secs -gt 0 -and $secs -le 86400) {
                    return $secs
                }
            }
        }
        return 0
    }

    function Wait-WithHeartbeat {
        param([int]$TotalSeconds)

        $endTime = (Get-Date).AddSeconds($TotalSeconds)
        while ($true) {
            $remaining = [int][Math]::Ceiling(($endTime - (Get-Date)).TotalSeconds)
            if ($remaining -le 0) { break }
            $minsLeft = [int][Math]::Ceiling($remaining / 60.0)
            $nowStr = Get-Date -Format "HH:mm:ss"
            Write-Host "[AGUARDANDO COTA $nowStr] Próxima checagem em $minsLeft min..."
            $sleepSecs = [Math]::Min(60, $remaining)
            Start-Sleep -Seconds $sleepSecs
        }
    }

    function Wait-ForQuotaRecovery {
        param([string]$Message)

        $explicitWait = Get-WaitSecondsFromMessage -Message $Message
        if ($explicitWait -gt 0) {
            Write-Host "Reset detectado na mensagem. Aguardando $([Math]::Ceiling($explicitWait / 60.0)) min (inclui +2 min de margem)."
            Wait-WithHeartbeat -TotalSeconds $explicitWait
        }

        while ($true) {
            Write-Host "[$(Get-Date -Format 'HH:mm:ss')] Testando disponibilidade da cota com probe minimo..."
            $probeOutput = "ok" | & claude -p --max-turns 1 --output-format json 2>&1
            $probeExit = $LASTEXITCODE
            $probeText = ($probeOutput | ForEach-Object { $_.ToString() }) -join "`n"
            Write-LogLine "`n===== PROBE [$(Get-Date -Format 'yyyy-MM-dd HH:mm:ss')] exit=$probeExit ====="
            Write-LogLine $probeText

            $probeOk = ($probeExit -eq 0) -and (-not ($probeText -match $LimitPattern))
            if ($probeOk) {
                $probeOk = $probeText -match '"is_error"\s*:\s*false'
            }

            if ($probeOk) {
                Write-Host "[$(Get-Date -Format 'HH:mm:ss')] Cota disponivel novamente. Retomando fase $Phase..."
                return
            }

            $nextWait = Get-WaitSecondsFromMessage -Message $probeText
            if ($nextWait -le 0) { $nextWait = 600 }
            Wait-WithHeartbeat -TotalSeconds $nextWait
        }
    }

    function Get-ErrorExcerpt {
        param([string]$Text)
        if (-not $Text) { return "(sem saida)" }
        $trimmed = $Text.Trim()
        if ($trimmed.Length -gt 2000) {
            return $trimmed.Substring($trimmed.Length - 2000)
        }
        return $trimmed
    }

    $currentPrompt = $OriginalPrompt
    $continueNext = $false
    $realErrorCount = 0
    $prevFingerprint = $null
    $resumeMessage = "A cota voltou. Verifique o estado atual com git status e continue exatamente de onde parou nesta fase sem refazer o que ja esta pronto e passando."

    Write-Host "Iniciando Claude Code (fase=$Phase, effort=$Effort, log=$LogFile)"

    while ($true) {
        $resp = Invoke-ClaudeOnce -PromptText $currentPrompt -ContinueSession:$continueNext

        if ($resp.ExitCode -eq 0 -and -not $resp.IsError -and -not $resp.IsLimit) {
            $duration = if ($resp.Json -and $null -ne $resp.Json.duration_ms) { "$([Math]::Round($resp.Json.duration_ms / 1000.0, 1))s" } else { "n/a" }
            $cost = if ($resp.Json -and $null -ne $resp.Json.total_cost_usd) { ('${0:N4}' -f [double]$resp.Json.total_cost_usd) } else { "n/a" }
            Write-Host "OK: fase=$Phase concluida (is_error=false, duration=$duration, cost=$cost, log=$LogFile)"
            $summary = $resp.ResultText.Trim()
            if ($summary.Length -gt 1200) {
                $summary = $summary.Substring(0, 1200) + "... [truncated; see log]"
            }
            Write-Host $summary
            exit 0
        }

        if ($resp.IsLimit) {
            Write-Host "Limite de cota/rate limit detectado. Preservando arquivos atuais e aguardando liberacao..."
            Wait-ForQuotaRecovery -Message $resp.ResultText
            $currentPrompt = $resumeMessage
            $continueNext = $true
            continue
        }

        # If --continue failed due to expired session, restart with original prompt + git state
        if ($continueNext -and ($resp.RawOutput -match $SessionExpiredPattern -or $resp.ResultText -match $SessionExpiredPattern)) {
            Write-Warning "Sessao expirada no --continue. Reiniciando com prompt original + resumo do git."
            $gs = (git status --short 2>$null) -join "`n"
            $gd = (git diff --stat 2>$null) -join "`n"
            $currentPrompt = "$OriginalPrompt`n`n## Estado atual do repositorio (retomada apos limite de cota)`n### git status --short`n$gs`n`n### git diff --stat`n$gd`n`nContinue exatamente de onde parou sem refazer o que ja esta pronto e passando."
            $continueNext = $false
            continue
        }

        $realErrorCount++
        $excerpt = Get-ErrorExcerpt -Text $resp.ResultText
        $curFingerprint = Get-GitStateFingerprint

        Write-Host "ERRO REAL (tentativa $realErrorCount/$MaxRealErrorRetries, exit=$($resp.ExitCode), is_error=$($resp.IsError))"
        Write-Host $excerpt

        if ($null -ne $prevFingerprint -and $curFingerprint -eq $prevFingerprint) {
            Write-Error "Abortando fase ${Phase}: git status/HEAD nao mudaram entre duas falhas consecutivas de erro real. Log: $LogFile"
            exit 1
        }

        if ($realErrorCount -ge $MaxRealErrorRetries) {
            Write-Error "Abortando fase ${Phase}: maximo de $MaxRealErrorRetries tentativas de erro real atingido. Log: $LogFile"
            exit 1
        }

        $prevFingerprint = $curFingerprint
        $currentPrompt = "A tentativa anterior falhou com o erro abaixo. Corrija apenas a causa desse erro sem desfazer o que ja esta funcionando.`n`n$excerpt"
        $continueNext = $true
    }
} finally {
    Pop-Location
}
