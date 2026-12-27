# 啟動系統。
. (Join-Path $PSScriptRoot "common.ps1")
Assert-Administrator
Start-App
Write-Host "已啟動。" -ForegroundColor Green
