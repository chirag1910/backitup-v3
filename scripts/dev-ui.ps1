# Opens the app and, every time you save a source file, rebuilds and reopens it.
# Stop with Ctrl+C. It uses its own data folder, so your real settings are safe.
$root = Split-Path $PSScriptRoot -Parent
Set-Location $root
$userTemp = $env:TEMP

# Use the toolchain kept in .tools, when this checkout has one.
if (Test-Path "$root\.tools\cargo\bin\cargo.exe") {
    $env:CARGO_HOME = "$root\.tools\cargo"
    $env:RUSTUP_HOME = "$root\.tools\rustup"
    $env:PATH = "$root\.tools\cargo\bin;$root\.tools\w64devkit\w64devkit\bin;$env:PATH"
    $env:LIBRARY_PATH = "$root\.tools\rustup\toolchains\stable-x86_64-pc-windows-gnu\lib\rustlib\x86_64-pc-windows-gnu\lib\self-contained"
    $env:TMP = $env:TEMP = "$root\.tools\tmp"
    New-Item -ItemType Directory -Force $env:TMP | Out-Null
}
$env:RUST_BACKTRACE = "1"

# The app runs from a copy, so the next build can replace the real exe. The copy
# lives outside the project folder, so it runs with normal Windows permissions.
$copy = Join-Path $userTemp "backitup-dev\backitup-dev.exe"
New-Item -ItemType Directory -Force (Split-Path $copy) | Out-Null
$app = $null
$built = [datetime]::MinValue

function Get-LastChange {
    (Get-ChildItem "$root\crates" -Recurse -File -Include *.rs, *.toml, *.png, *.ttf |
        Measure-Object LastWriteTimeUtc -Maximum).Maximum
}

try {
    while ($true) {
        $change = Get-LastChange
        if ($change -gt $built) {
            $built = $change
            Write-Host "`nBuilding..." -ForegroundColor Cyan
            cargo build -p backitup-cli --bin backitup
            if ($LASTEXITCODE -eq 0) {
                if ($app -and -not $app.HasExited) { $app.Kill(); $app.WaitForExit() }
                Copy-Item "$root\target\debug\backitup.exe" $copy -Force
                $toolTemp = $env:TEMP
                $env:TMP = $env:TEMP = $userTemp
                $app = Start-Process $copy -ArgumentList "--data-dir", "`"$root\target\devdata`"", "ui" -NoNewWindow -PassThru
                $env:TMP = $env:TEMP = $toolTemp
                Write-Host "App reopened. Press F12 inside it for developer tools." -ForegroundColor Green
            }
            else {
                Write-Host "Build failed; fix the error above and save again." -ForegroundColor Red
            }
        }
        Start-Sleep -Milliseconds 500
    }
}
finally {
    if ($app -and -not $app.HasExited) { $app.Kill() }
}
