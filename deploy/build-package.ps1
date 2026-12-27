# 在開發電腦執行：編譯並產生給其他電腦使用的安裝包（dist\NotebookRust-日期.zip）。
param([switch]$SkipBuild)
$ErrorActionPreference = "Stop"
$root = Split-Path -Parent $PSScriptRoot
Set-Location -LiteralPath $root
if (-not $SkipBuild) {
    & cargo build --release --bin notebook-rust --bin web_transfer_worker
    if ($LASTEXITCODE -ne 0) { throw "編譯失敗。如果 notebook-rust.exe 正在執行，請先按 Ctrl+C 關掉。" }
}

$name = "NotebookRust-$(Get-Date -Format 'yyyyMMdd')"
$dist = Join-Path $root "dist"
$package = Join-Path $dist $name
if (Test-Path -LiteralPath $package) { Remove-Item -LiteralPath $package -Recurse -Force }
New-Item -ItemType Directory -Force -Path (Join-Path $package "vendor\pdfium\bin") | Out-Null

foreach ($exe in "notebook-rust.exe", "web_transfer_worker.exe") { Copy-Item (Join-Path $root "target\release\$exe") $package }
Copy-Item (Join-Path $root "vendor\pdfium\bin\pdfium.dll") (Join-Path $package "vendor\pdfium\bin")
Copy-Item (Join-Path $root "vendor\pdfium\LICENSE") (Join-Path $package "vendor\pdfium")
# 只放 Git 管理的檔案，避免把 .env、上傳的 PDF 或備份帶出去。
$files = & git -c core.quotepath=off ls-files --cached --others --exclude-standard -- static deploy .env.example LICENSE
foreach ($file in $files) {
    if ($file -eq "deploy/build-package.ps1") { continue }
    $target = Join-Path $package $file
    New-Item -ItemType Directory -Force -Path (Split-Path -Parent $target) | Out-Null
    Copy-Item -LiteralPath (Join-Path $root $file) -Destination $target
}
foreach ($guide in Get-ChildItem -LiteralPath $root -Filter "*.md" | Where-Object { $_.Name -in "README.md", "系統介紹.md", "架設步驟.md" }) { Copy-Item -LiteralPath $guide.FullName -Destination $package }

# Visual C++ 執行元件，新電腦就不必另外安裝。
$redist = Get-ChildItem "$env:ProgramFiles\Microsoft Visual Studio\2022\*\VC\Redist\MSVC\*\x64\Microsoft.VC143.CRT" -Directory -ErrorAction SilentlyContinue | Sort-Object FullName | Select-Object -Last 1
if (-not $redist) { throw "找不到 Visual Studio 2022 的 VC++ 執行元件。" }
foreach ($dll in "msvcp140.dll", "vcruntime140.dll", "vcruntime140_1.dll") { Copy-Item (Join-Path $redist.FullName $dll) $package }

$commit = & git rev-parse --short HEAD
$changed = if (& git status --porcelain) { "（含尚未 commit 的修改）" } else { "" }
[IO.File]::WriteAllText((Join-Path $package "VERSION.txt"), "$name`r`n原始碼版本：$commit$changed`r`n", [Text.UTF8Encoding]::new($true))

$zip = "$package.zip"
if (Test-Path -LiteralPath $zip) { Remove-Item -LiteralPath $zip -Force }
Compress-Archive -Path $package -DestinationPath $zip
Write-Host "安裝包：$zip（$([math]::Round((Get-Item $zip).Length / 1MB, 1)) MB）" -ForegroundColor Green
