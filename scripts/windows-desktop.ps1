# What the smoke tests need from Windows and Git Bash does not have.
#
# Usage: windows-desktop.ps1 crash PID      makes a program crash
#        windows-desktop.ps1 picture FILE   makes a picture of the screen
param([string]$what, [string]$which)
$ErrorActionPreference = "Stop"
if ($what -eq "crash") {
    Add-Type -Namespace Pi -Name Win -MemberDefinition @'
[DllImport("kernel32.dll", SetLastError = true)]
public static extern IntPtr OpenProcess(uint access, bool inherit, uint pid);
[DllImport("kernel32.dll", SetLastError = true)]
public static extern IntPtr CreateRemoteThread(IntPtr process, IntPtr security, UIntPtr stack, IntPtr start, IntPtr parameter, uint flags, IntPtr id);
'@
    $process = [Pi.Win]::OpenProcess(0x1FFFFF, $false, [uint32]$which)
    if ($process -eq [IntPtr]::Zero) { throw "cannot open the process $which" }
    # A thread that begins where there is no code.
    $thread = [Pi.Win]::CreateRemoteThread($process, [IntPtr]::Zero, [UIntPtr]::Zero, [IntPtr]16, [IntPtr]::Zero, 0, [IntPtr]::Zero)
    if ($thread -eq [IntPtr]::Zero) { throw "cannot start a thread in $which" }
} elseif ($what -eq "picture") {
    Add-Type -AssemblyName System.Windows.Forms, System.Drawing
    $screen = [System.Windows.Forms.Screen]::PrimaryScreen.Bounds
    $picture = New-Object System.Drawing.Bitmap $screen.Width, $screen.Height
    [System.Drawing.Graphics]::FromImage($picture).CopyFromScreen($screen.Location, [System.Drawing.Point]::Empty, $screen.Size)
    $picture.Save($which, [System.Drawing.Imaging.ImageFormat]::Png)
} else {
    throw "crash or picture?"
}
