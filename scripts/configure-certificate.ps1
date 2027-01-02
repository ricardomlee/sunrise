# Interactive Windows credential intake. No secrets on the command line or stdout.
[CmdletBinding()]
param([Parameter(Mandatory)][ValidatePattern('^[a-z0-9.-]+$')][string]$Domain)
$ErrorActionPreference = 'Stop'
if (!$IsWindows -or $Domain -notmatch '^[a-z0-9][a-z0-9.-]*\.[a-z]{2,}$' -or $Domain.Contains('..')) { throw 'Invalid DNS name or platform' }
$root = Join-Path $env:LOCALAPPDATA 'Sunrise\Certificates'
$p = Join-Path $root "$Domain.xml"
$terms = (Invoke-RestMethod 'https://acme-v02.api.letsencrypt.org/directory' -TimeoutSec 15).meta.termsOfService
if ($terms -notmatch '^https://letsencrypt\.org/documents/[\w.-]+\.pdf$') { throw 'Check the current subscriber agreement.' }
Add-Type -AssemblyName PresentationFramework
[xml]$markup = @'
<Window xmlns="http://schemas.microsoft.com/winfx/2006/xaml/presentation"
  Title="Sunrise · 本机证书配置" Width="512" SizeToContent="Height" ResizeMode="NoResize"
  WindowStartupLocation="CenterScreen" Background="#141720" Foreground="White"
  FontFamily="Microsoft YaHei UI" FontSize="14">
  <StackPanel Margin="28">
    <TextBlock Text="Cloudflare DNS 授权" FontSize="21" FontWeight="SemiBold"/>
    <TextBlock Name="Domain" Margin="0,10,0,20" Foreground="#9EC8FE"/>
    <TextBlock TextWrapping="Wrap" Text="请粘贴仅限目标区域的 DNS 编辑令牌。凭据由当前 Windows 用户加密保存，供独立续期程序使用。不要输入全局 API Key。"/>
    <PasswordBox Name="Token" Margin="0,16,0,10" Padding="8" MaxLength="512"/>
    <TextBlock Name="Info" TextWrapping="Wrap" Foreground="#FEC88B" Margin="0,0,0,10"/>
    <TextBlock Margin="0,0,0,12"><Hyperlink Name="Terms" Foreground="#9EC8FE">阅读 Let's Encrypt 订户协议</Hyperlink></TextBlock>
    <CheckBox Name="Accept" Foreground="White" Margin="0,0,0,20" Content="同意此协议，并为上方域名申请和自动续期证书"/>
    <StackPanel Orientation="Horizontal" HorizontalAlignment="Right">
      <Button Width="90" Padding="6" IsCancel="True" Content="取消"/>
      <Button Name="Save" Width="132" Padding="6" Margin="10,0,0,0" IsDefault="True" Content="验证并保存"/>
    </StackPanel>
  </StackPanel>
</Window>
'@
$form = [Windows.Markup.XamlReader]::Load([System.Xml.XmlNodeReader]::new($markup))
$form.FindName('Domain').Text = $Domain
$form.FindName('Terms').Add_Click({ Start-Process -FilePath $terms })
$box = $form.FindName('Token')
$info = $form.FindName('Info')
$form.FindName('Save').Add_Click({
    if (!$form.FindName('Accept').IsChecked) { $info.Text = '请先阅读并同意订户协议。'; return }
    if ($box.SecurePassword.Length -lt 24) { $info.Text = '请粘贴完整的 API 令牌。'; return }
    $secret = $box.SecurePassword
    try {
        $names = $Domain.Split('.')
        $found = $false
        foreach ($i in 0..($names.Length - 2)) {
            $zone = $names[$i..($names.Length-1)] -join '.'
            $response = Invoke-RestMethod -Uri "https://api.cloudflare.com/client/v4/zones?name=$zone" -Authentication Bearer -Token $secret -TimeoutSec 8 -MaximumRedirection 0
            if ($response.success -and $response.result.Count -eq 1 -and $response.result[0].name -eq $zone) { $found = $true; break }
        }
        if (!$found) { $info.Text = '无法找到对应区域。请检查令牌的区域范围和 DNS 权限。'; return }
        New-Item -ItemType Directory -Force -Path $root | Out-Null
        [pscustomobject]@{Domain=$Domain;Token=$secret;Terms=$terms} | Export-Clixml -LiteralPath "$p.new"
        [IO.File]::Move("$p.new", $p, $true)
        $box.Clear()
        $form.DialogResult = $true
    } catch { $info.Text = '未保存。请检查令牌、区域读取权限与网络后重试。' }
    finally { $secret.Dispose() }
})
$form.Add_ContentRendered({$null = $box.Focus()})
if (!$form.ShowDialog()) { exit 2 }
