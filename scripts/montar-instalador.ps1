# Monta o instalador do VitralNT: dist\Instalar-VitralNT.exe
# Uso: powershell -ExecutionPolicy Bypass -File scripts\montar-instalador.ps1
$ErrorActionPreference = "Stop"
Set-Location (Split-Path $PSScriptRoot -Parent)
# Primeiro os programas, DEPOIS o instalador, que leva os dois dentro. Tudo junto, o instalador
# ficava pronto antes e levava o vitralnt.exe da vez anterior.
cargo build --release --workspace --exclude vitral-setup
if ($LASTEXITCODE -ne 0) { throw "a compilação falhou" }
cargo build --release --workspace
if ($LASTEXITCODE -ne 0) { throw "a compilação do instalador falhou" }
# Confere se o instalador levou mesmo os programas recém-compilados.
$latin = [Text.Encoding]::GetEncoding(28591)
$setup = $latin.GetString([IO.File]::ReadAllBytes("$PWD\target\release\vitralnt-setup.exe"))
foreach ($f in "vitralnt.exe", "vitralnt-guard.exe") {
    $dentro = $latin.GetString([IO.File]::ReadAllBytes("$PWD\target\release\$f"))
    if ($setup.IndexOf($dentro, [StringComparison]::Ordinal) -lt 0) { throw "o instalador levou um $f antigo" }
}
New-Item -ItemType Directory -Force dist | Out-Null
Copy-Item target\release\vitralnt-setup.exe "dist\Instalar-VitralNT.exe" -Force
$mb = [math]::Round((Get-Item "dist\Instalar-VitralNT.exe").Length / 1MB, 1)
Write-Host "Pronto: dist\Instalar-VitralNT.exe ($mb MB)"
