# 建立（或更新）IIS 站台：對外提供網站（HTTPS 或 http），再轉給本機的 notebook-rust.exe。
# 只會動到名稱為 NotebookRust 的站台，不會修改其他站台。
. (Join-Path $PSScriptRoot "common.ps1")
Assert-Administrator
& (Join-Path $PSScriptRoot "prepare-iis.ps1")
Import-Module WebAdministration

$hostName = Get-Setting "PUBLIC_HOST_NAME"
$httpsPort = [int](Get-Setting "PUBLIC_HTTPS_PORT" "443")
$httpPort = [int](Get-Setting "PUBLIC_HTTP_PORT" "0")
$thumbprint = (Get-Setting "HTTPS_CERT_THUMBPRINT") -replace '[^0-9A-Fa-f]', ''
$backendPort = [int](Get-Setting "NOTEBOOK_RUST_PORT" "50003")

# 有填網址就用 HTTPS；沒有網址、只填 PUBLIC_HTTP_PORT 時，用 http://IP:連接埠 開放。
$useHttps = [bool]$hostName
if ($useHttps) {
    if ($hostName -notmatch '^[A-Za-z0-9.-]+$') { throw "PUBLIC_HOST_NAME 只填網址本身，不要有 https:// 或斜線。" }
    if (-not $thumbprint) { throw ".env 的 HTTPS_CERT_THUMBPRINT 還沒填寫。" }
    $certificate = Get-Item -LiteralPath "Cert:\LocalMachine\My\$thumbprint" -ErrorAction SilentlyContinue
    if (-not $certificate) { throw "「本機電腦 > 個人」裡找不到這張憑證，請先匯入憑證，或檢查指紋。" }
    if (-not $certificate.HasPrivateKey) { throw "這張憑證沒有私密金鑰，請匯入 .pfx 檔。" }
    if ($certificate.NotAfter -lt (Get-Date)) { throw "這張憑證已在 $($certificate.NotAfter.ToString('yyyy-MM-dd')) 過期。" }
    $matching = $certificate.DnsNameList.Unicode | Where-Object { $hostName -like $_ }
    if (-not $matching) { Write-Warning "憑證的網域（$($certificate.DnsNameList.Unicode -join '、')）和 $hostName 不同，瀏覽器會顯示不安全。" }
    $publicPort = $httpsPort
}
else {
    if ($httpPort -lt 1 -or $httpPort -gt 65535) { throw "請在 .env 填寫 PUBLIC_HOST_NAME（使用 HTTPS），或 PUBLIC_HTTP_PORT（使用 http）。" }
    if (Test-Setting "NOTEBOOK_RUST_COOKIE_SECURE") { throw "使用 http 時，請先把 .env 的 NOTEBOOK_RUST_COOKIE_SECURE 改成 false，否則使用者無法登入。" }
    $publicPort = $httpPort
}
if ($publicPort -eq $backendPort) { throw "對外的連接埠不能和 NOTEBOOK_RUST_PORT（$backendPort）相同。" }

# 先確認站台和連接埠沒有衝突，再開始修改。
$siteRoot = Join-Path $PSScriptRoot "iis-site"
$sitePath = "IIS:\Sites\$SiteName"
$protocol = if ($useHttps) { "https" } else { "http" }
$publicBinding = if ($useHttps) { "*:${publicPort}:$hostName" } else { "*:${publicPort}:" }
$siteExists = Test-Path -LiteralPath $sitePath
if ($siteExists) {
    $existing = (Get-ItemProperty -LiteralPath $sitePath -Name physicalPath).physicalPath
    if ([IO.Path]::GetFullPath($existing) -ne [IO.Path]::GetFullPath($siteRoot)) {
        throw "已經有另一個名稱為 $SiteName 的 IIS 站台（$existing），請先確認，沒有做任何變更。"
    }
}
$samePort = @(Get-WebBinding | Where-Object { $_.protocol -in "http", "https" -and $_.bindingInformation.Split(":")[-2] -eq "$publicPort" })
$ownOnPort = @($samePort | Where-Object { $_.ItemXPath -match "name='$SiteName'" })
$ownPublic = @($ownOnPort | Where-Object { $_.protocol -eq $protocol -and $_.bindingInformation -eq $publicBinding }).Count -gt 0
$others = @($samePort | Where-Object { $_.ItemXPath -notmatch "name='$SiteName'" })
# 不同網址的 HTTPS 站台可以共用連接埠，其他情況不行。
if ($others | Where-Object { -not $useHttps -or $_.protocol -ne "https" -or $_.bindingInformation -eq $publicBinding }) {
    throw "連接埠 $publicPort 已經被另一個 IIS 站台使用，請換一個。沒有做任何變更。"
}
if ($samePort.Count -eq 0 -and (Get-NetTCPConnection -LocalPort $publicPort -State Listen -ErrorAction SilentlyContinue)) {
    throw "連接埠 $publicPort 已經被其他程式使用，請換一個。沒有做任何變更。"
}
# 同一個連接埠從 http 換成 https（或相反）時，要先移除自己的舊設定。
$switching = @($ownOnPort | Where-Object { $_.protocol -ne $protocol })
if ($switching) { $switching | Remove-WebBinding }

New-Item -ItemType Directory -Path $siteRoot -Force | Out-Null
$portSuffix = if ($httpsPort -eq 443) { "" } else { ":$httpsPort" }
$redirectRule = if ($useHttps) { @"
        <rule name="HTTP to HTTPS" stopProcessing="true">
          <match url="(.*)" />
          <conditions><add input="{HTTPS}" pattern="off" /></conditions>
          <action type="Redirect" url="https://$hostName$portSuffix/{R:1}" redirectType="Found" />
        </rule>

"@ } else { "" }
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
$redirectRule        <rule name="Reverse proxy to Notebook-RUST" stopProcessing="true">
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
if ($useHttps) {
    if ($siteExists) { if (-not $ownPublic) { New-WebBinding -Name $SiteName -Protocol "https" -Port $publicPort -HostHeader $hostName -SslFlags 1 } }
    else { New-Website -Name $SiteName -PhysicalPath $siteRoot -Port $publicPort -HostHeader $hostName -Ssl -SslFlags 1 | Out-Null }
    $binding = Get-WebBinding -Name $SiteName -Protocol "https" | Where-Object { $_.bindingInformation -eq $publicBinding }
    # 更換憑證時，先移除舊的。
    if ($ownPublic) { try { $binding.RemoveSslCertificate() } catch { } }
    $binding.AddSslCertificate($certificate.Thumbprint, "My")
    # 使用者輸入 http:// 時自動轉到 https://；80 已被同網址的站台使用時略過。
    $redirectBinding = "*:80:$hostName"
    $http = Get-WebBinding -Protocol "http" | Where-Object { $_.bindingInformation -eq $redirectBinding }
    if (-not $http) { New-WebBinding -Name $SiteName -Protocol "http" -Port 80 -HostHeader $hostName }
    elseif ($http.ItemXPath -notmatch "name='$SiteName'") { Write-Warning "80 連接埠已有 $hostName 的站台，不設定 http 自動轉址。" }
}
else {
    $redirectBinding = ""
    if ($siteExists) { if (-not $ownPublic) { New-WebBinding -Name $SiteName -Protocol "http" -Port $publicPort } }
    else { New-Website -Name $SiteName -PhysicalPath $siteRoot -Port $publicPort | Out-Null }
}
# 換網址或連接埠後，移除這個站台自己的舊設定。
Get-WebBinding -Name $SiteName | Where-Object { $_.bindingInformation -notin $publicBinding, $redirectBinding } | Remove-WebBinding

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

$rule = "NotebookRust Web"
Get-NetFirewallRule -DisplayName $rule -ErrorAction SilentlyContinue | Remove-NetFirewallRule
New-NetFirewallRule -DisplayName $rule -Direction Inbound -Protocol TCP -LocalPort $(if ($useHttps) { @(80, $publicPort) } else { $publicPort }) -Action Allow | Out-Null
Start-Website -Name $SiteName
if ($useHttps) { Write-Host "IIS 設定完成：https://$hostName$portSuffix/" -ForegroundColor Green }
else {
    Write-Host "IIS 設定完成：http://這台電腦的IP:$publicPort/" -ForegroundColor Green
    Write-Warning "http 沒有加密，帳號密碼可能被同一網路上的人看到。有憑證後請改用 HTTPS。"
}
