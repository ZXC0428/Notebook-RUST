# 停止系統。資料不會被刪除，下次開機仍會自動啟動。
. (Join-Path $PSScriptRoot "common.ps1")
Assert-Administrator
Stop-App
Write-Host "已停止。" -ForegroundColor Green
