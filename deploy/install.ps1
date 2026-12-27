# 第一次安裝。可以重複執行：已有資料的資料庫和已填好的設定不會被改掉。
param(
    [string]$AdminAccount = "admin",
    # 只想先在這台電腦測試、還不設定 IIS 時使用
    [switch]$SkipIis
)
. (Join-Path $PSScriptRoot "common.ps1")
Assert-Administrator
if (-not (Test-Path -LiteralPath $Exe)) { throw "找不到 notebook-rust.exe。請解壓縮完整的安裝包，不要只下載原始碼。" }
$connection = Get-Setting "NOTEBOOK_RUST_DATABASE_URL"
if (-not $connection -or $connection -match "=帳號;|=密碼;") { throw ".env 的資料庫帳號和密碼還沒填寫。" }

Write-Host "1/5 登入金鑰"
if ((Get-Setting "NOTEBOOK_RUST_SESSION_KEY").Length -lt 32) {
    $bytes = New-Object byte[] 32
    $random = [Security.Cryptography.RandomNumberGenerator]::Create(); $random.GetBytes($bytes); $random.Dispose()
    $key = -join ($bytes | ForEach-Object { $_.ToString("x2") })
    $lines = @([IO.File]::ReadAllLines($EnvFile) | Where-Object { $_ -notmatch '^\s*NOTEBOOK_RUST_SESSION_KEY\s*=' }) + "NOTEBOOK_RUST_SESSION_KEY=$key"
    [IO.File]::WriteAllLines($EnvFile, [string[]]$lines, [Text.UTF8Encoding]::new($false))
}

Write-Host "2/5 資料夾權限"
Stop-App
foreach ($folder in "tasks", "backups", "logs") { New-Item -ItemType Directory -Force -Path (Join-Path $Root $folder) | Out-Null }
# 程式以權限很小的 LOCAL SERVICE（S-1-5-19）執行，只能寫入這三個資料夾。
& icacls $Root /grant "*S-1-5-19:(OI)(CI)RX" /Q | Out-Null
if ($LASTEXITCODE -ne 0) { throw "無法設定 $Root 的權限。" }
foreach ($folder in "tasks", "backups", "logs") {
    & icacls (Join-Path $Root $folder) /grant "*S-1-5-19:(OI)(CI)M" /Q | Out-Null
    if ($LASTEXITCODE -ne 0) { throw "無法設定 $folder 的權限。" }
}
# .env 有密碼：只有系統管理員、系統和程式可以讀取。
& icacls $EnvFile /inheritance:r /grant "*S-1-5-32-544:F" "*S-1-5-18:F" "*S-1-5-19:R" /Q | Out-Null
if ($LASTEXITCODE -ne 0) { throw "無法設定 .env 的權限。" }
# 備份檔是 SQL Server 自己寫入的，所以它也需要權限。
foreach ($service in (Get-CimInstance Win32_Service | Where-Object { $_.Name -eq "MSSQLSERVER" -or $_.Name -like 'MSSQL$*' })) {
    & icacls (Join-Path $Root "backups") /grant "NT SERVICE\$($service.Name):(OI)(CI)M" /Q | Out-Null
    if ($LASTEXITCODE -ne 0) { Write-Warning "無法讓 $($service.Name) 寫入 backups，自動備份可能會失敗。" }
}

Write-Host "3/5 資料庫"
[Console]::OutputEncoding = [Text.UTF8Encoding]::new($false)
& $Exe --init-database $AdminAccount
if ($LASTEXITCODE -notin 0, 3) { throw "資料庫沒有準備好，請依上面的訊息處理後再執行一次。" }

Write-Host "4/5 開機自動啟動"
$powershell = Join-Path $env:SystemRoot "System32\WindowsPowerShell\v1.0\powershell.exe"
$action = New-ScheduledTaskAction -Execute $powershell -Argument ('-NoProfile -ExecutionPolicy Bypass -File "{0}"' -f (Join-Path $PSScriptRoot "run.ps1"))
$settings = New-ScheduledTaskSettingsSet -AllowStartIfOnBatteries -DontStopIfGoingOnBatteries -StartWhenAvailable
$settings.ExecutionTimeLimit = "PT0S"
$account = New-ScheduledTaskPrincipal -UserId "LOCALSERVICE" -LogonType ServiceAccount
Register-ScheduledTask -TaskName $TaskName -Action $action -Trigger (New-ScheduledTaskTrigger -AtStartup) -Settings $settings -Principal $account -Description "Notebook-RUST PDF 筆記系統" -Force | Out-Null
Start-App

Write-Host "5/5 IIS 與 HTTPS"
if ($SkipIis) { Write-Host "已略過。請在這台電腦開啟 $(Get-LocalUrl)/ 測試。" }
else { & (Join-Path $PSScriptRoot "configure-iis.ps1") }
& (Join-Path $PSScriptRoot "check.ps1")
