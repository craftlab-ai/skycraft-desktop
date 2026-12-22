$ErrorActionPreference = 'Continue'

Write-Host "==> [1/4] Verificando segredos acidentais no codigo..." -ForegroundColor Cyan
$secretHits = Select-String -Path "src\*.rs", "src\*\*.rs", "AGENTS.md", "PRD.md", "STATUS.md" -Pattern "gho_[A-Za-z0-9]{20,}|sk-[A-Za-z0-9]{20,}|AIza[0-9A-Za-z\-_]{30,}" -ErrorAction SilentlyContinue
if ($secretHits) {
    Write-Host "ERRO: Possivel segredo detectado no repositorio!" -ForegroundColor Red
    $secretHits | ForEach-Object { Write-Host $_.Line }
    exit 1
}

Write-Host "==> [2/4] Encerrando instancia antiga do skycraft (se houver)..." -ForegroundColor Cyan
Stop-Process -Name skycraft -Force -ErrorAction SilentlyContinue
Start-Sleep -Milliseconds 250

Write-Host "==> [3/4] Rodando cargo clippy --all-targets -- -D warnings..." -ForegroundColor Cyan
cargo clippy --all-targets --message-format=short -- -D warnings 2>&1 | Select-Object -Last 25
if ($LASTEXITCODE -ne 0) {
    Write-Host "ERRO: cargo clippy falhou!" -ForegroundColor Red
    exit $LASTEXITCODE
}

Write-Host "==> [4/4] Compilando binario final --release..." -ForegroundColor Cyan
cargo build --release --message-format=short 2>&1 | Select-Object -Last 25
if ($LASTEXITCODE -ne 0) {
    Write-Host "ERRO: cargo build --release falhou!" -ForegroundColor Red
    exit $LASTEXITCODE
}

Write-Host "VERIFY_OK" -ForegroundColor Green
