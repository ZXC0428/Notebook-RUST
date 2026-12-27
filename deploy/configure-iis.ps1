# 建立（或更新）IIS 站台：對外提供 HTTPS，再轉給本機的 notebook-rust.exe。
# 只會動到名稱為 NotebookRust 的站台，不會修改其他站台。
. (Join-Path $PSScriptRoot "common.ps1")
Assert-Administrator
& (Join-Path $PSScriptRoot "prepare-iis.ps1")
Import-Module WebAdministration

$hostName = Get-Setting "PUBLIC_HOST_NAME"
$httpsPort = [int](Get-Setting "PUBLIC_HTTPS_PORT" "443")
$thumbprint = (Get-Setting "HTTPS_CERT_THUMBPRINT") -replace '[^0-9A-Fa-f]', ''
$backendPort = [int](Get-Setting "NOTEBOOK_RUST_PORT" "50003")
if (-not $hostName) { throw ".env 的 PUBLIC_HOST_NAME 還沒填寫。" }
if ($hostName -notmatch '^[A-Za-z0-9.-]+$') { throw "PUBLIC_HOST_NAME 只填網址本身，不要有 https:// 或斜線。" }
if (-not $thumbprint) { throw ".env 的 HTTPS_CERT_THUMBPRINT 還沒填寫。" }

$certificate = Get-Item -LiteralPath "Cert:\LocalMachine\My\$thumbprint" -ErrorAction SilentlyContinue
if (-not $certificate) { throw "「本機電腦 > 個人」裡找不到這張憑證，請先匯入憑證，或檢查指紋。" }
if (-not $certificate.HasPrivateKey) { throw "這張憑證沒有私密金鑰，請匯入 .pfx 檔。" }
if ($certificate.NotAfter -lt (Get-Date)) { throw "這張憑證已在 $($certificate.NotAfter.ToString('yyyy-MM-dd')) 過期。" }
$matching = $certificate.DnsNameList.Unicode | Where-Object { $hostName -like $_ }
if (-not $matching) { Write-Warning "憑證的網域（$($certificate.DnsNameList.Unicode -join '、')）和 $hostName 不同，瀏覽器會顯示不安全。" }

$siteRoot = Join-Path $PSScriptRoot "iis-site"
New-Item -ItemType Directory -Path $siteRoot -Force | Out-Null
$portSuffix = if ($httpsPort -eq 443) { "" } else { ":$httpsPort" }
$webConfig = @"
<?xml version="1.0" encoding="utf-8"?>
<configuration>
  <system.webServer>
    <security>
      <requestFiltering>
        <!-- 程式一次最多接受三個 256 MB 的 PDF。 -->
        <requestLimits maxAllowedContentLength="806354944" />
      </requestFiltering>
    </security>
    <!-- 保留程式自己的錯誤訊息，不要換成 IIS 的錯誤頁。 -->
    <httpErrors existingResponse="PassThrough" />
    <rewrite>
      <rules>
        <rule name="HTTP to HTTPS" stopProcessing="true">
          <match url="(.*)" />
          <conditions><add input="{HTTPS}" pattern="off" /></conditions>
          <action type="Redirect" url="https://$hostName$portSuffix/{R:1}" redirectType="Found" />
        </rule>
        <rule name="Reverse proxy to Notebook-RUST" stopProcessing="true">
          <match url="(.*)" />
          <action type="Rewrite" url="http://$FarmName/{R:1}" />
        </rule>
      </rules>
    </rewrite>
  </system.webServer>
</configuration>
"@
[IO.File]::WriteAllText((Join-Path $siteRoot "web.config"), $webConfig, [Text.UTF8Encoding]::new($false))
# IIS 只需要讀取這個資料夾裡的 web.config。
& icacls $siteRoot /grant "*S-1-5-32-568:(OI)(CI)RX" /Q | Out-Null

# 站台
$sitePath = "IIS:\Sites\$SiteName"
$httpsBinding = "*:${httpsPort}:$hostName"
$conflict = Get-WebBinding -Protocol "https" | Where-Object { $_.bindingInformation -eq $httpsBinding -and $_.ItemXPath -notmatch "name='$SiteName'" }
if ($conflict) { throw "$hostName 的 $httpsPort 連接埠已經被另一個 IIS 站台使用。" }
if (Test-Path -LiteralPath $sitePath) {
    $existing = (Get-ItemProperty -LiteralPath $sitePath -Name physicalPath).physicalPath
    if ([IO.Path]::GetFullPath($existing) -ne [IO.Path]::GetFullPath($siteRoot)) {
        throw "已經有另一個名稱為 $SiteName 的 IIS 站台（$existing），請先確認，沒有做任何變更。"
    }
    Get-WebBinding -Name $SiteName -Protocol "https" | Where-Object { $_.bindingInformation -ne $httpsBinding } | Remove-WebBinding
    if (-not (Get-WebBinding -Name $SiteName -Protocol "https")) {
        New-WebBinding -Name $SiteName -Protocol "https" -Port $httpsPort -HostHeader $hostName -SslFlags 1
    }
}
else {
    New-Website -Name $SiteName -PhysicalPath $siteRoot -Port $httpsPort -HostHeader $hostName -Ssl -SslFlags 1 | Out-Null
}
(Get-WebBinding -Name $SiteName -Protocol "https").AddSslCertificate($certificate.Thumbprint, "My")

# 使用者輸入 http:// 時自動轉到 https://；80 已被同網址的站台使用時略過。
$httpBinding = "*:80:$hostName"
$http = Get-WebBinding -Protocol "http" | Where-Object { $_.bindingInformation -eq $httpBinding }
if (-not $http) { New-WebBinding -Name $SiteName -Protocol "http" -Port 80 -HostHeader $hostName }
elseif ($http.ItemXPath -notmatch "name='$SiteName'") { Write-Warning "80 連接埠已有 $hostName 的站台，不設定 http 自動轉址。" }

# ARR：轉給本機的程式
$appCmd = Join-Path $env:windir "System32\inetsrv\appcmd.exe"
& $appCmd set config -section:webFarms "/-`"[name='$FarmName']`"" /commit:apphost 2>$null | Out-Null
foreach ($change in @(
    "/+`"[name='$FarmName']`"",
    "/+`"[name='$FarmName'].[address='127.0.0.1']`"",
    "/[name='$FarmName'].[address='127.0.0.1'].applicationRequestRouting.httpPort:$backendPort",
    "/[name='$FarmName'].applicationRequestRouting.protocol.timeout:00:10:00"
)) {
    & $appCmd set config -section:webFarms $change /commit:apphost | Out-Null
    if ($LASTEXITCODE -ne 0) { throw "ARR 設定失敗：$change" }
}

$rule = "NotebookRust HTTPS"
Get-NetFirewallRule -DisplayName $rule -ErrorAction SilentlyContinue | Remove-NetFirewallRule
New-NetFirewallRule -DisplayName $rule -Direction Inbound -Protocol TCP -LocalPort @(80, $httpsPort) -Action Allow | Out-Null
Start-Website -Name $SiteName
Write-Host "IIS 設定完成：https://$hostName$portSuffix/" -ForegroundColor Green
