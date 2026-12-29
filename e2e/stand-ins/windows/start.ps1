# Runs at each sign-in, without the rights of an administrator: installs OS Services as people do, hands out
# the code that it shows, and covers the screen with the first picture of the clip.
$ErrorActionPreference = 'Stop'
$shared = '\\host.lan\Data'
Start-Transcript "$shared\start.log"

Copy-Item "$shared\setup.exe" $env:TEMP
Start-Process "$env:TEMP\setup.exe" /S -Wait
New-Item "$env:APPDATA\ipkvm-os-services\config.toml" -Force -Value 'reachable-from-local-network = true'
Start-Process "$env:LOCALAPPDATA\IP-KVM OS Services\ipkvm-os-services.exe" '--install-service', '--serve'

$code = "$env:LOCALAPPDATA\ipkvm-os-services\code"
while (-not (Test-Path $code)) { Start-Sleep 1 }
Copy-Item $code "$shared\code"

while (-not (Test-Path "$shared\clip.png")) { Start-Sleep 1 }
Add-Type -AssemblyName System.Drawing, System.Windows.Forms
[Windows.Forms.Application]::Run((New-Object Windows.Forms.Form -Property @{
    FormBorderStyle = 'None'; WindowState = 'Maximized'; TopMost = $true; BackgroundImageLayout = 'Stretch'
    BackgroundImage = [Drawing.Image]::FromFile("$shared\clip.png")
}))
