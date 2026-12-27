# 更新到新版。在「新版安裝包」解壓縮後的資料夾執行，-Target 填目前安裝的位置。
# 只更換程式，.env、tasks、backups、logs 和資料庫都不會動。
param([Parameter(Mandatory = $true)][string]$Target)
$ErrorActionPreference = "Stop"
$source = Split-Path -Parent $PSScriptRoot
$Target = [IO.Path]::GetFullPath($Target).TrimEnd('\')
if ($source -eq $Target) { throw "請把新版解壓縮到另一個資料夾，再從那裡執行。" }
if (-not (Test-Path -LiteralPath (Join-Path $source "notebook-rust.exe"))) { throw "這裡不是完整的安裝包。" }
if (-not (Test-Path -LiteralPath (Join-Path $Target "notebook-rust.exe")) -or -not (Test-Path -LiteralPath (Join-Path $Target ".env"))) { throw "$Target 不是已安裝的 Notebook-RUST。" }

. (Join-Path $Target "deploy\common.ps1")
Assert-Administrator
$items = Get-ChildItem -LiteralPath $source -Force | Where-Object { $_.Name -notin ".env", "tasks", "backups", "logs", "previous" }
$previous = Join-Path $Target "previous"

function Copy-Program {
    param([string]$From, [string]$To, [string[]]$Names)
    foreach ($name in $Names) {
        $new = Join-Path $From $name
        if (-not (Test-Path -LiteralPath $new)) { continue }
        $old = Join-Path $To $name
        # deploy\iis-site 是 IIS 正在使用的設定，要留著。
        if ((Test-Path -LiteralPath $old) -and $name -ne "deploy") { Remove-Item -LiteralPath $old -Recurse -Force }
        if ($name -eq "deploy" -and (Test-Path -LiteralPath $old)) { Copy-Item -Path (Join-Path $new "*") -Destination $old -Recurse -Force }
        else { Copy-Item -LiteralPath $new -Destination $old -Recurse -Force }
    }
}

Stop-App
if (Test-Path -LiteralPath $previous) { Remove-Item -LiteralPath $previous -Recurse -Force }
New-Item -ItemType Directory -Path $previous | Out-Null
Copy-Program $Target $previous $items.Name
try {
    Copy-Program $source $Target $items.Name
    Start-App
}
catch {
    Write-Warning "新版沒有成功啟動，正在換回舊版：$($_.Exception.Message)"
    Stop-App
    Copy-Program $previous $Target $items.Name
    Start-App
    throw "已換回舊版，系統可以繼續使用。"
}
Write-Host "更新完成。舊版保留在 $previous。" -ForegroundColor Green
& (Join-Path $Target "deploy\check.ps1")
