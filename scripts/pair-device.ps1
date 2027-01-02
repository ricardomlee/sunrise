# Local operator UI. There is deliberately no Web endpoint to create invitations.
[CmdletBinding()]
param(
    [Parameter(Mandatory)][string]$Domain,
    [ValidateRange(1,65535)][int]$Port = 48443,
    [string]$Executable = (Join-Path $PSScriptRoot '..\target\release\sunrise-web.exe')
)
$ErrorActionPreference = 'Stop'
Add-Type -AssemblyName PresentationFramework
if (!($Domain -cmatch '^[a-z0-9][a-z0-9.-]*\.[a-z]{2,}$') -or $Domain.Contains('..')) { throw 'Invalid domain' }
$dialog = [Windows.Window]::new()
$dialog.Title = "Sunrise · $Domain"
$dialog.WindowStartupLocation = 'CenterScreen'
$dialog.ResizeMode = 'NoResize'
$dialog.Width = 490
$dialog.SizeToContent = 'Height'
$dialog.Background = '#141720'
$dialog.Foreground = 'White'
$dialog.FontFamily = 'Microsoft YaHei UI'
$dialog.FontSize = 14
$stack = [Windows.Controls.StackPanel]::new()
$stack.Margin = 26
$dialog.Content = $stack
$title = [Windows.Controls.TextBlock]::new()
$title.Text = '配对新设备'
$title.FontSize = 22
$null = $stack.Children.Add($title)
$info = [Windows.Controls.TextBlock]::new()
$info.Margin = '0,12,0,14'
$info.TextWrapping = 'Wrap'
$info.Text = "在新设备上用浏览器打开 https://$Domain" + ":$Port" + '/，选择「配对新设备」。生成新码会使旧码失效。请勿将配对码交给其他人。'
$null = $stack.Children.Add($info)
$code = [Windows.Controls.TextBox]::new()
$code.IsReadOnly = $true
$code.FontFamily = 'Consolas'
$code.FontSize = 19
$code.Padding = 8
$code.Visibility = 'Collapsed'
$null = $stack.Children.Add($code)
$status = [Windows.Controls.TextBlock]::new()
$status.Foreground = '#FFBB8A'
$status.Margin = '0,8,0,12'
$null = $stack.Children.Add($status)
$generate = [Windows.Controls.Button]::new()
$generate.Content = '生成 10 分钟一次性配对码'
$generate.Padding = 8
$null = $stack.Children.Add($generate)
$generate.Add_Click({
    $reply = & $Executable --pair-device $Domain
    if ($LASTEXITCODE -or $reply -notmatch ':\s([a-f0-9]{32})$') {
        $status.Text = '生成失败，请检查 Sunrise 目录。'
        return
    }
    $code.Text = $Matches[1]
    $code.Visibility = 'Visible'
    $status.Text = '只可使用一次，有效至 ' + (Get-Date).AddMinutes(10).ToString('HH:mm:ss')
    $null = $code.Focus()
    $code.SelectAll()
})
$null = $dialog.ShowDialog()
