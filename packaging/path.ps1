# Adds a folder to the PATH of the user, or takes it out.
param([string]$action, [string]$folder)
$ErrorActionPreference = 'Stop'
$key = [Microsoft.Win32.Registry]::CurrentUser.CreateSubKey('Environment')
$old = [string]$key.GetValue('Path', '', 'DoNotExpandEnvironmentNames')
$parts = @($old.Split(';') | Where-Object { $_ -and $_ -ne $folder })
if ($action -eq 'add') { $parts += $folder }
$new = $parts -join ';'
if ($new -ne $old) { $key.SetValue('Path', $new, 'ExpandString') }
