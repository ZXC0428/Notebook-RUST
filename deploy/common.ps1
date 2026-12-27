# 其他腳本共用的設定與函式，不需要單獨執行。
$ErrorActionPreference = "Stop"
$Root = Split-Path -Parent $PSScriptRoot
$EnvFile = Join-Path $Root ".env"
$Exe = Join-Path $Root "notebook-rust.exe"
$TaskName = "NotebookRust"
$SiteName = "NotebookRust"
$FarmName = "NotebookRustBackend"
$LogFile = Join-Path $Root "logs\notebook-rust.log"

function Assert-Administrator {
    $principal = New-Object Security.Principal.WindowsPrincipal([Security.Principal.WindowsIdentity]::GetCurrent())
    if (-not $principal.IsInRole([Security.Principal.WindowsBuiltInRole]::Administrator)) {
        throw "請用「以系統管理員身分執行」開啟 PowerShell，再執行一次。"
    }
}

function Get-Setting {
    param([string]$Name, [string]$Default = "")
    if (-not (Test-Path -LiteralPath $EnvFile)) { throw "找不到 .env。請先複製 .env.example 成 .env 並填寫。" }
    try { $lines = [IO.File]::ReadAllLines($EnvFile) }
    catch { throw "無法讀取 .env。請用「以系統管理員身分執行」開啟 PowerShell，再執行一次。" }
    $line = $lines | Where-Object { $_ -match ("^\s*{0}\s*=" -f [regex]::Escape($Name)) } | Select-Object -Last 1
    if (-not $line) { return $Default }
    $value = $line.Substring($line.IndexOf("=") + 1).Trim().Trim('"').Trim("'")
    if ($value) { return $value }
    return $Default
}

function Test-Setting { param([string]$Name) return (Get-Setting $Name) -match '^(1|true|yes|on)$' }

function Get-LocalUrl { return "http://127.0.0.1:$(Get-Setting 'NOTEBOOK_RUST_PORT' '50003')" }

# 只找這個資料夾裡的程式，不會碰到同一台主機的其他系統。
function Get-AppProcess {
    $names = "notebook-rust.exe", "web_transfer_worker.exe" | ForEach-Object { Join-Path $Root $_ }
    return @(Get-CimInstance Win32_Process -Filter "Name='notebook-rust.exe' OR Name='web_transfer_worker.exe'" | Where-Object { $names -contains $_.ExecutablePath })
}

function Test-App {
    param([string]$Path)
    try { return (Invoke-RestMethod -Uri "$(Get-LocalUrl)$Path" -TimeoutSec 10).status -eq "ok" } catch { return $false }
}

function Stop-App {
    if (Get-ScheduledTask -TaskName $TaskName -ErrorAction SilentlyContinue) { Stop-ScheduledTask -TaskName $TaskName }
    foreach ($process in (Get-AppProcess)) { Stop-Process -Id $process.ProcessId -Force -ErrorAction SilentlyContinue }
    for ($i = 0; $i -lt 20 -and (Get-AppProcess).Count -gt 0; $i++) { Start-Sleep -Milliseconds 500 }
    if ((Get-AppProcess).Count -gt 0) { throw "程式無法停止，請重新開機後再試。" }
}

function Start-App {
    if (-not (Get-ScheduledTask -TaskName $TaskName -ErrorAction SilentlyContinue)) { throw "尚未安裝，請先執行 deploy\install.ps1。" }
    Start-ScheduledTask -TaskName $TaskName
    for ($i = 0; $i -lt 30; $i++) {
        if (Test-App "/health") { return }
        Start-Sleep -Seconds 1
    }
    throw "程式 30 秒內沒有啟動，請查看 $LogFile。"
}
