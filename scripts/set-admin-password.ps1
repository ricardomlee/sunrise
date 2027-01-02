#requires -Version 7.3
# Interactive local setup only. No credential on the command line or stdout.
[CmdletBinding()]
param(
    [string]$Executable = (Join-Path $PSScriptRoot '..\target\release\sunrise-web.exe'),
    [ValidatePattern('^[0-9a-fA-F]{64}$')][string]$ExpectedHash
)
$ErrorActionPreference = 'Stop'
if (!$IsWindows -or ![Environment]::Is64BitProcess) { throw 'Use 64-bit PowerShell 7 on Windows.' }
$Executable = (Resolve-Path -LiteralPath $Executable).Path
if (!$ExpectedHash) { $ExpectedHash = (Get-FileHash -LiteralPath $Executable).Hash }
if ((Get-FileHash -LiteralPath $Executable).Hash -ne $ExpectedHash) { throw 'Unexpected Sunrise build.' }
$who = [Security.Principal.WindowsPrincipal]::new([Security.Principal.WindowsIdentity]::GetCurrent())
if (!$who.IsInRole([Security.Principal.WindowsBuiltInRole]::Administrator)) {
    $elevated = Start-Process -FilePath (Get-Process -Id $PID).Path -Verb RunAs -WindowStyle Hidden -Wait -PassThru -ArgumentList @(
        '-NoProfile', '-STA', '-File', ('"{0}"' -f $PSCommandPath), '-Executable', ('"{0}"' -f $Executable), '-ExpectedHash', $ExpectedHash)
    exit $elevated.ExitCode
}

function Get-SunriseVerifierPath {
    $root = Join-Path ([Environment]::GetFolderPath('ProgramFiles')) 'Sunrise-DesktopInput'
    # Administrators and SYSTEM only. Limit implicit owner rights on children
    # even when the creating admin also has a filtered standard user token.
    $acl = [Security.AccessControl.DirectorySecurity]::new()
    $acl.SetSecurityDescriptorSddlForm('O:BAG:BAD:P(A;OICI;FA;;;SY)(A;OICI;FA;;;BA)(A;OICI;RC;;;OW)')
    if (!(Test-Path -LiteralPath $root)) {
        [IO.FileSystemAclExtensions]::Create([IO.DirectoryInfo]::new($root), $acl)
    }
    $item = Get-Item -LiteralPath $root -Force
    $sections = [Security.AccessControl.AccessControlSections]'Owner,Access'
    if (!$item.PSIsContainer -or ($item.Attributes -band [IO.FileAttributes]::ReparsePoint) -or
        (Get-Acl -LiteralPath $root).GetSecurityDescriptorSddlForm($sections) -ne $acl.GetSecurityDescriptorSddlForm($sections)) {
        throw 'Unexpected Sunrise password directory. No permissions changed.'
    }
    Join-Path $root 'admin.phc'
}

function ConvertTo-SunrisePasswordBytes([Security.SecureString]$Value) {
    $chars = [char[]]::new($Value.Length)
    $buffer = [Runtime.InteropServices.Marshal]::SecureStringToGlobalAllocUnicode($Value)
    try {
        [Runtime.InteropServices.Marshal]::Copy($buffer, $chars, 0, $chars.Length)
        return ,([Text.UTF8Encoding]::new($false,$true).GetBytes($chars))
    } finally {
        [Runtime.InteropServices.Marshal]::ZeroFreeGlobalAllocUnicode($buffer)
        [Array]::Clear($chars)
        $Value.Dispose()
    }
}

function Save-SunrisePassword([byte[]]$Bytes) {
    $path = Get-SunriseVerifierPath
    if ((Get-FileHash -LiteralPath $Executable).Hash -ne $ExpectedHash) { throw 'Sunrise build changed.' }
    $info = [Diagnostics.ProcessStartInfo]::new($Executable)
    $info.WorkingDirectory = [Environment]::SystemDirectory
    $info.UseShellExecute = $false
    $info.CreateNoWindow = $true
    $info.RedirectStandardInput = $true
    $info.RedirectStandardError = $true
    $info.RedirectStandardOutput = $true
    $info.StandardInputEncoding = [Text.UTF8Encoding]::new($false)
    $info.ArgumentList.Add('--set-admin-password')
    $info.ArgumentList.Add($path)
    $child = [Diagnostics.Process]::Start($info)
    try {
        $child.StandardInput.BaseStream.Write($Bytes,0,$Bytes.Length)
        $child.StandardInput.Close()
        if (!$child.WaitForExit(10000) -or $child.ExitCode -ne 0) { throw 'Cannot save password.' }
    } finally {
        $child.Dispose()
    }
}

Add-Type -AssemblyName PresentationFramework
[xml]$markup = @'
<Window xmlns="http://schemas.microsoft.com/winfx/2006/xaml/presentation"
  Title="Sunrise · 管理员控制" Width="456" SizeToContent="Height" ResizeMode="NoResize"
  WindowStartupLocation="CenterScreen" Background="#151922" Foreground="White"
  FontFamily="Microsoft YaHei UI" FontSize="14">
  <StackPanel Margin="28,24">
    <TextBlock Text="设置管理员控制口令" FontSize="22" FontWeight="SemiBold"/>
    <TextBlock TextWrapping="Wrap" Margin="0,10,0,18" Foreground="#C4CCD9" LineHeight="23"
       Text="仅用于 Sunrise 操作任务管理器等管理员窗口。登录桌面仍用通行密钥。请勿使用 Windows 密码。"/>
    <TextBlock Text="新口令"/>
    <PasswordBox Name="First" MaxLength="96" Margin="0,6,0,12" Padding="9"/>
    <TextBlock Text="再输入一次"/>
    <PasswordBox Name="Again" MaxLength="96" Margin="0,6,0,12" Padding="9"/>
    <TextBlock Name="Info" TextWrapping="Wrap" Foreground="#A8C9F9" Margin="0,2,0,18"
      Text="至少 6 个字符，建议用独立长口令。保存后旧口令失效。"/>
    <StackPanel Orientation="Horizontal" HorizontalAlignment="Right">
      <Button Width="84" Padding="6" IsCancel="True" Content="取消"/>
      <Button Name="Save" Width="116" Padding="6" Margin="10,0,0,0" IsDefault="True" Content="保存口令"/>
    </StackPanel>
  </StackPanel>
</Window>
'@
$form = [Windows.Markup.XamlReader]::Load([System.Xml.XmlNodeReader]::new($markup))
$first = $form.FindName('First')
$again = $form.FindName('Again')
$status = $form.FindName('Info')
$form.Add_ContentRendered({ $null = $first.Focus() })
$form.FindName('Save').Add_Click({
    $a = $b = $null
    try {
        $a = ConvertTo-SunrisePasswordBytes $first.SecurePassword
        $b = ConvertTo-SunrisePasswordBytes $again.SecurePassword
        if ($a.Length -lt 6 -or $a.Length -gt 96) {
            $status.Text = '请输入至少 6 个字符，最多 96 个 UTF-8 字节。'; return
        }
        if (![Linq.Enumerable]::SequenceEqual[byte]($a,$b)) {
            $status.Text = '两次口令不一致，请重新输入。'; return
        }
        Save-SunrisePassword $a
        $form.DialogResult = $true
    } catch {
        $status.Text = '未保存。请确认去除首尾空白后至少有 6 个字符，并检查本机安装。'
    } finally {
        if ($null -ne $a) { [Array]::Clear($a) }
        if ($null -ne $b) { [Array]::Clear($b) }
        $first.Clear()
        $again.Clear()
        $null = $first.Focus()
    }
})
if (!$form.ShowDialog()) { exit 2 }
exit 0
