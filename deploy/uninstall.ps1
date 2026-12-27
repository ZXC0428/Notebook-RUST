# 停止系統並取消開機自動啟動。不會刪除 IIS 站台、資料庫、上傳的檔案或這個資料夾。
. (Join-Path $PSScriptRoot "common.ps1")
Assert-Administrator
Stop-App
Unregister-ScheduledTask -TaskName $TaskName -Confirm:$false -ErrorAction SilentlyContinue
Write-Host "已停止，也不會再自動啟動。" -ForegroundColor Green
