# Run once, as the current user, before the very first database is opened.
$ErrorActionPreference = 'Stop'
[Console]::OutputEncoding = [Text.UTF8Encoding]::new($false)
try {
    # NSIS records the actual $INSTDIR here, including a custom drive.
    $key = 'Software\Microsoft\Windows\CurrentVersion\Uninstall\Flock'
    $entry = foreach ($hive in 'HKCU:', 'HKLM:') {
        $item = Get-ItemProperty -LiteralPath "$hive\$key" -ErrorAction SilentlyContinue
        if ($item.MainBinaryName -eq 'flock-desktop.exe' -and $item.InstallLocation) {
            $item
            break
        }
    }
    if (!$entry) { exit 0 }
    $root = $entry.InstallLocation.Trim('"')
    if ($root -notmatch '^[A-Za-z]:\\' -or $root -match '(^|\\)\.\.(\\|$)' -or
        ![IO.File]::Exists([IO.Path]::Combine($root, 'flock-desktop.exe'))) {
        throw 'The registered Flock installation is unavailable.'
    }
    $sid = [Security.Principal.WindowsIdentity]::GetCurrent().User
    $data = [IO.Path]::Combine($root, 'data')
    $private = [IO.Path]::Combine($data, $sid.Value)
    function Test-Directory([string]$Path) {
        if ([IO.File]::GetAttributes($Path) -band [IO.FileAttributes]::ReparsePoint) {
            throw 'The installation data path contains a junction or link.'
        }
    }
    for ($parent = [IO.DirectoryInfo]::new($root); $parent; $parent = $parent.Parent) {
        Test-Directory $parent.FullName
    }
    [void][IO.Directory]::CreateDirectory($data)
    Test-Directory $data
    $acl = [Security.AccessControl.DirectorySecurity]::new()
    $acl.SetOwner($sid)
    $acl.SetAccessRuleProtection($true, $false)
    $acl.AddAccessRule([Security.AccessControl.FileSystemAccessRule]::new(
        $sid, 'FullControl', 'ContainerInherit, ObjectInherit', 'None', 'Allow'))
    [void][IO.Directory]::CreateDirectory($private, $acl)
    Test-Directory $private
    $actual = [IO.Directory]::GetAccessControl($private)
    $rules = $actual.GetAccessRules($true, $true, [Security.Principal.SecurityIdentifier])
    if (!$actual.AreAccessRulesProtected -or $actual.GetOwner([Security.Principal.SecurityIdentifier]) -ne $sid -or
        $rules.Count -ne 1 -or $rules[0].IdentityReference -ne $sid -or
        $rules[0].AccessControlType -ne 'Allow' -or $rules[0].FileSystemRights -ne 'FullControl' -or
        $rules[0].InheritanceFlags -ne 'ContainerInherit, ObjectInherit') {
        throw 'The installation directory cannot provide private per-user storage.'
    }
    [Console]::Write($private)
} catch {
    [Console]::Error.Write($_.Exception.Message)
    exit 1
}
