# Preview existing system-awareness capsules without changing Windows settings.
param(
    [ValidateSet('input','volume','mute','usb-in','usb-out','network-on','network-off','charging','unplugged','low','all')]
    [string]$Kind = 'all',
    [string]$Text,
    [ValidateRange(0,100)][int]$Percent = 65
)
$app = Join-Path $PSScriptRoot '..\dist\Wacisland-Windows-amd64.exe'
if (-not (Get-Process -Name 'Wacisland-Windows-amd64','Wacisland' -ErrorAction SilentlyContinue)) {
    Write-Warning '请先手动启动最新的 Wacisland，再执行预览命令。'
}
$kinds = if ($Kind -eq 'all') { @('input','volume','mute','usb-in','usb-out','network-on','network-off','charging','unplugged','low') } else { @($Kind) }
foreach ($item in $kinds) {
    if ($item -in @('charging','unplugged','low')) {
        $level = if ($item -eq 'low') { 15 } else { $Percent }
        & $app --preview-power $item $level
    } elseif ($item -eq 'volume') {
        & $app --preview-system volume $Percent
    } elseif ($Text) {
        & $app --preview-system $item $Text
    } else {
        & $app --preview-system $item
    }
    if ($Kind -eq 'all') { Start-Sleep -Seconds 4 }
}
