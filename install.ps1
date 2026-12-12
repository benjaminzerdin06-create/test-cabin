# Builds Test Cabin and adds it to the Start menu, so typing "Test Cabin" in
# Windows search opens the window. Safe to run again after an update.
$ErrorActionPreference = 'Stop'
Set-Location $PSScriptRoot

cargo build --release
if ($LASTEXITCODE -ne 0) { throw 'cargo build --release failed' }

$exe = Join-Path $PSScriptRoot 'target\release\test-cabin.exe'
$programs = [Environment]::GetFolderPath('Programs')
$link = Join-Path $programs 'Test Cabin.lnk'

$shell = New-Object -ComObject WScript.Shell
$shortcut = $shell.CreateShortcut($link)
$shortcut.TargetPath = $exe
$shortcut.WorkingDirectory = $PSScriptRoot
$shortcut.IconLocation = "$exe,0"
$shortcut.Description = 'Test apps in the Test Cabin VM'
$shortcut.Save()

Write-Host "Added $link"
