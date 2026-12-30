# Ends the user's processes that run this program file, and no other: stop.ps1 <program>
param([string]$Program)
# Not Get-Process: the setup is 32-bit, and so is this PowerShell, which can't see the path there.
Get-CimInstance Win32_Process -Filter "Name = '$([IO.Path]::GetFileName($Program))'" |
  Where-Object { $_.ExecutablePath -eq $Program } |
  ForEach-Object { Stop-Process -Id $_.ProcessId -Force -ErrorAction SilentlyContinue }
