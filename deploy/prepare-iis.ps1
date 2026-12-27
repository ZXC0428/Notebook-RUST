# 檢查 IIS、URL Rewrite 和 ARR 是否都裝好了，並開啟 ARR 的反向代理。
. (Join-Path $PSScriptRoot "common.ps1")
Assert-Administrator
try { Import-Module WebAdministration -ErrorAction Stop }
catch { throw "尚未安裝 IIS 或 IIS 管理工具，請見架設步驟 3。" }

$missing = @()
if (-not (Get-WebGlobalModule -Name "RewriteModule" -ErrorAction SilentlyContinue)) {
    $missing += "URL Rewrite 2.1：https://www.iis.net/downloads/microsoft/url-rewrite"
}
try { Get-WebConfigurationProperty -PSPath "MACHINE/WEBROOT/APPHOST" -Filter "system.webServer/proxy" -Name "enabled" -ErrorAction Stop | Out-Null }
catch { $missing += "ARR 3.0：https://www.iis.net/downloads/microsoft/application-request-routing" }
if ($missing) { throw "還缺少下列元件，安裝後再執行一次：`n$($missing -join "`n")" }

Set-WebConfigurationProperty -PSPath "MACHINE/WEBROOT/APPHOST" -Filter "system.webServer/proxy" -Name "enabled" -Value "True"
Write-Host "IIS、URL Rewrite 和 ARR 都準備好了。" -ForegroundColor Green
