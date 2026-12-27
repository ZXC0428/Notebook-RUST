# 由 Windows 排程工作執行：啟動程式，意外停止時 10 秒後重新啟動。
. (Join-Path $PSScriptRoot "common.ps1")
$ErrorActionPreference = "Continue"
Set-Location -LiteralPath $Root
New-Item -ItemType Directory -Force -Path (Split-Path -Parent $LogFile) | Out-Null

function Write-Log { param([string]$Text) [IO.File]::AppendAllText($LogFile, "[$(Get-Date -Format 'yyyy-MM-dd HH:mm:ss')] $Text`r`n") }

while ($true) {
    if ((Test-Path -LiteralPath $LogFile) -and (Get-Item -LiteralPath $LogFile).Length -gt 20MB) {
        Move-Item -LiteralPath $LogFile -Destination "$LogFile.old" -Force
    }
    Write-Log "Starting notebook-rust.exe"
    # cmd 直接寫入檔案，保留程式輸出的 UTF-8 文字。
    & $env:ComSpec /d /c ".\notebook-rust.exe >> logs\notebook-rust.log 2>&1"
    Write-Log "notebook-rust.exe stopped (exit code $LASTEXITCODE); restarting in 10 seconds"
    Start-Sleep -Seconds 10
}
