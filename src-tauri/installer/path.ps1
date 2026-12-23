# Adds a folder to the user's PATH, or takes it out: path.ps1 add|remove <folder>
param([string]$Action, [string]$Folder)
$ErrorActionPreference = 'Stop'
$key = [Microsoft.Win32.Registry]::CurrentUser.OpenSubKey('Environment', $true)
# As it is written, with %USERPROFILE% and the like still in it.
$old = [string]$key.GetValue('Path', '', [Microsoft.Win32.RegistryValueOptions]::DoNotExpandEnvironmentNames)
$parts = @($old -split ';' | Where-Object { $_ -ne '' })
$rest = @($parts | Where-Object { $_.TrimEnd('\') -ne $Folder.TrimEnd('\') })
if ($Action -eq 'add') {
  if ($rest.Count -ne $parts.Count) { exit 0 }
  $rest += $Folder
} elseif ($rest.Count -eq $parts.Count) { exit 0 }
$key.SetValue('Path', ($rest -join ';'), [Microsoft.Win32.RegistryValueKind]::ExpandString)
$key.Close()
# Setting a variable through .NET tells running programs that the environment has changed.
[Environment]::SetEnvironmentVariable('NoteDeckPathChanged', $null, 'User')
