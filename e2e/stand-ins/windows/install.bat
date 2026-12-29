rem Runs once, at the first sign-in after the setup of Windows, and turns the computer off at the end.

rem Programs get the rights of an administrator only when they ask, as on any Windows.
reg add HKLM\SOFTWARE\Microsoft\Windows\CurrentVersion\Policies\System /v EnableLUA /t REG_DWORD /d 1 /f

rem The rule that people make for the local network, without which Windows asks about the program.
netsh advfirewall firewall add rule name="IP-KVM OS Services" dir=in action=allow ^
    program="%LOCALAPPDATA%\IP-KVM OS Services\ipkvm-os-services.exe"

reg add HKCU\SOFTWARE\Microsoft\Windows\CurrentVersion\Run /v start /f ^
    /d "powershell -NoProfile -ExecutionPolicy Bypass -File \\host.lan\Data\start.ps1"

shutdown /s /t 0
