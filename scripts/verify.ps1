param(
    [switch]$Quick
)

$ErrorActionPreference = 'Continue'
$totalSteps = if ($Quick) { 4 } else { 5 }

Write-Host "==> [1/$totalSteps] Verificando segredos acidentais no codigo..." -ForegroundColor Cyan
$secretHits = Select-String -Path "src\*.rs", "src\*\*.rs", "AGENTS.md", "PRD.md", "STATUS.md" -Pattern "gho_[A-Za-z0-9]{20,}|sk-[A-Za-z0-9]{20,}|AIza[0-9A-Za-z\-_]{30,}" -ErrorAction SilentlyContinue
if ($secretHits) {
    Write-Host "ERRO: Possivel segredo detectado no repositorio!" -ForegroundColor Red
    $secretHits | ForEach-Object { Write-Host $_.Line }
    exit 1
}

Write-Host "==> [2/$totalSteps] Encerrando instancia antiga do skycraft (se houver)..." -ForegroundColor Cyan
Stop-Process -Name skycraft -Force -ErrorAction SilentlyContinue
Start-Sleep -Milliseconds 250

Write-Host "==> [3/$totalSteps] Rodando cargo test (testes unitarios anti-regressao)..." -ForegroundColor Cyan
$testOut = cmd /c "cargo test --quiet 2>&1"
$testCode = $LASTEXITCODE
$testOut | Select-Object -Last 25
if ($testCode -ne 0) {
    Write-Host "ERRO: cargo test falhou!" -ForegroundColor Red
    exit $testCode
}

Write-Host "==> [4/$totalSteps] Rodando cargo clippy --all-targets -- -D warnings..." -ForegroundColor Cyan
$clippyOut = cmd /c "cargo clippy --all-targets --message-format=short -- -D warnings 2>&1"
$clippyCode = $LASTEXITCODE
$clippyOut | Select-Object -Last 25
if ($clippyCode -ne 0) {
    Write-Host "ERRO: cargo clippy falhou!" -ForegroundColor Red
    exit $clippyCode
}

if (-not $Quick) {
    Write-Host "==> [5/$totalSteps] Compilando binario final --release..." -ForegroundColor Cyan
    $buildOut = cmd /c "cargo build --release --message-format=short 2>&1"
    $buildCode = $LASTEXITCODE
    $buildOut | Select-Object -Last 25
    if ($buildCode -ne 0) {
        Write-Host "ERRO: cargo build --release falhou!" -ForegroundColor Red
        exit $buildCode
    }
}

Write-Host "VERIFY_OK" -ForegroundColor Green
