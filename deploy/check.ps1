# 檢查系統是否正常，不會修改任何東西。
. (Join-Path $PSScriptRoot "common.ps1")
$script:failed = $false
function Show-Result {
    param([bool]$Ok, [string]$Name, [string]$Hint)
    if ($Ok) { Write-Host "[正常] $Name" -ForegroundColor Green }
    else { Write-Host "[異常] $Name：$Hint" -ForegroundColor Red; $script:failed = $true }
}

Show-Result (Test-App "/health") "程式" "沒有啟動，請執行 deploy\start.ps1，並查看 logs\notebook-rust.log"
Show-Result (Test-App "/api/db/health") "資料庫" "無法連線，請檢查 .env 的帳號密碼，以及 SQL Server 是否已啟動"
Show-Result ((Get-Setting "NOTEBOOK_RUST_SESSION_KEY").Length -ge 32) "登入金鑰" "請重新執行 deploy\install.ps1"
foreach ($file in "web_transfer_worker.exe", "vendor\pdfium\bin\pdfium.dll", "static\css") {
    Show-Result (Test-Path -LiteralPath (Join-Path $Root $file)) $file "檔案不見了，請重新解壓縮安裝包"
}

$hostName = Get-Setting "PUBLIC_HOST_NAME"
if ($hostName) {
    $port = Get-Setting "PUBLIC_HTTPS_PORT" "443"
    try {
        [Net.ServicePointManager]::SecurityProtocol = [Net.ServicePointManager]::SecurityProtocol -bor [Net.SecurityProtocolType]::Tls12
        $ok = (Invoke-RestMethod -Uri "https://${hostName}:$port/health" -TimeoutSec 15).status -eq "ok"
        Show-Result $ok "https://$hostName" "網站有回應，但不是這個系統"
    }
    catch { Show-Result $false "https://$hostName" $_.Exception.Message }
    if (-not (Test-Setting "NOTEBOOK_RUST_COOKIE_SECURE")) { Write-Host "[提醒] 已使用 HTTPS，請把 NOTEBOOK_RUST_COOKIE_SECURE 設為 true" -ForegroundColor Yellow }
}
elseif (Get-Setting "PUBLIC_HTTP_PORT") {
    $port = Get-Setting "PUBLIC_HTTP_PORT"
    $ok = $false
    try { $ok = (Invoke-RestMethod -Uri "http://127.0.0.1:$port/health" -TimeoutSec 15).status -eq "ok" } catch { }
    Show-Result $ok "對外網站（http，連接埠 $port）" "IIS 沒有正常轉送，請執行 deploy\configure-iis.ps1"
    Show-Result (-not (Test-Setting "NOTEBOOK_RUST_COOKIE_SECURE")) "登入設定" "使用 http 時，NOTEBOOK_RUST_COOKIE_SECURE 要設為 false"
}
else { Write-Host "[略過] 對外網站：.env 沒有填寫 PUBLIC_HOST_NAME 或 PUBLIC_HTTP_PORT" -ForegroundColor Yellow }

if (Test-Setting "ENABLE_SCHEDULER") {
    $backup = Get-Setting "DB_BACKUP_PATH" "backups/NotebookRust.bak"
    if (-not [IO.Path]::IsPathRooted($backup)) { $backup = Join-Path $Root $backup }
    if (Test-Path -LiteralPath $backup) {
        $age = (Get-Date) - (Get-Item -LiteralPath $backup).LastWriteTime
        Show-Result ($age.TotalHours -lt 26) "每日備份" "最後一次是 $([int]$age.TotalHours) 小時前，請查看 logs\notebook-rust.log"
    }
    else { Write-Host "[提醒] 還沒有備份檔，第一次會在凌晨 2 點建立" -ForegroundColor Yellow }
}
if (-not ((Get-Setting "GMAIL_SENDER_EMAIL") -and (Get-Setting "GMAIL_SMTP_APP_PASSWORD"))) {
    Write-Host "[提醒] 沒有設定 Gmail，使用者無法自行重設密碼" -ForegroundColor Yellow
}
if ($script:failed) { exit 1 }
