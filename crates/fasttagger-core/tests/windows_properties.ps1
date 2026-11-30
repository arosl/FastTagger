# What Windows says of one photo through its property system (tests/windows_properties.rs).
# The photo is in $env:FT_PHOTO. The answer is one line of JSON:
#   {"explorer": {"System.Keywords": [...], "System.Title": "...", "System.Comment": "..."}, "photos": {...}}
# "explorer" is what Explorer shows: the shell's own item and its extended properties (Shell.Application).
# "photos" is what the apps of the Store get (Photos): Windows.Storage.StorageFile, RetrievePropertiesAsync.
# Both ask the property handler that Windows has for the file's extension; a value that the handler does not
# give is null, and an error is in "error" instead of the values.
$ErrorActionPreference = 'Stop'
[Console]::OutputEncoding = New-Object System.Text.UTF8Encoding $false
$path = $env:FT_PHOTO
$names = 'System.Keywords', 'System.Title', 'System.Comment'

function Listed($value) {
    if ($null -eq $value) { return $null }
    return , @($value | ForEach-Object { [string]$_ })
}

$answer = [ordered]@{ explorer = [ordered]@{}; photos = [ordered]@{} }

try {
    $shell = New-Object -ComObject Shell.Application
    $folder = $shell.NameSpace((Split-Path -Parent $path))
    $item = $folder.ParseName((Split-Path -Leaf $path))
    foreach ($name in $names) {
        $value = $item.ExtendedProperty($name)
        if ($name -eq 'System.Keywords') { $answer.explorer[$name] = Listed $value } else { $answer.explorer[$name] = $value }
    }
} catch {
    $answer.explorer = [ordered]@{ error = $_.Exception.Message }
}

try {
    Add-Type -AssemblyName System.Runtime.WindowsRuntime
    [void][Windows.Storage.StorageFile, Windows.Storage, ContentType = WindowsRuntime]
    $asTask = [System.WindowsRuntimeSystemExtensions].GetMethods() | Where-Object {
        $_.Name -eq 'AsTask' -and $_.GetParameters().Count -eq 1 -and $_.GetParameters()[0].ParameterType.Name -eq 'IAsyncOperation`1'
    } | Select-Object -First 1
    function Await($operation, $type) {
        $task = $asTask.MakeGenericMethod($type).Invoke($null, @($operation))
        $task.Wait(60000) | Out-Null
        # The comma keeps PowerShell from handing the dictionary on as a list of its pairs.
        return , $task.Result
    }
    $file = Await ([Windows.Storage.StorageFile]::GetFileFromPathAsync($path)) ([Windows.Storage.StorageFile])
    $properties = Await ($file.Properties.RetrievePropertiesAsync([string[]]$names)) ([System.Collections.Generic.IDictionary[string, object]])
    # Whether PowerShell hands the dictionary on whole or as a list of its pairs, the pairs are read.
    $found = @{}
    foreach ($pair in @($properties)) {
        if ($pair -is [System.Collections.IDictionary]) {
            foreach ($key in $pair.Keys) { $found[[string]$key] = $pair[$key] }
        } else {
            $found[[string]$pair.Key] = $pair.Value
        }
    }
    foreach ($name in $names) {
        $value = $found[$name]
        if ($name -eq 'System.Keywords') { $answer.photos[$name] = Listed $value } else { $answer.photos[$name] = $value }
    }
} catch {
    $answer.photos = [ordered]@{ error = $_.Exception.Message }
}

$answer | ConvertTo-Json -Depth 4 -Compress
