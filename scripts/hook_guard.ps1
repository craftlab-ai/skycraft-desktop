$ErrorActionPreference = 'Stop'

try {
    $raw = [Console]::In.ReadToEnd()
    if ([string]::IsNullOrWhiteSpace($raw)) {
        Write-Output '{"decision":"allow"}'
        exit 0
    }

    $payload = $raw | ConvertFrom-Json
    $toolName = $payload.toolCall.name
    $argsJson = ($payload.toolCall.args | ConvertTo-Json -Depth 6 -Compress)

    # 1. Bloqueio mecânico contra vazamento de segredos em write_file / edit_file
    if ($toolName -in @('write_file', 'edit_file')) {
        if ($argsJson -match 'gho_[A-Za-z0-9]{20,}|sk-[A-Za-z0-9]{20,}|AIza[0-9A-Za-z\-_]{30,}') {
            Write-Output '{"decision":"deny","reason":"Skycraft Harness Guard: possível segredo/API key detectado na edição. Use apenas CLIs oficiais."}'
            exit 0
        }
    }

    # 2. Confirmação obrigatória para comandos git destrutivos
    if ($toolName -eq 'run_command') {
        $cmdLine = [string]$payload.toolCall.args.CommandLine
        if ($cmdLine -match 'git\s+push\s+.*(--force|-f)\b|git\s+reset\s+--hard\b') {
            Write-Output '{"decision":"ask","reason":"Skycraft Harness Guard: comando git destrutivo exige confirmação explícita."}'
            exit 0
        }
    }

    Write-Output '{"decision":"allow"}'
} catch {
    # Fail-open seguro caso stdin não seja JSON esperado
    Write-Output '{"decision":"allow"}'
}
