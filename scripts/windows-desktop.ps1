# What the smoke tests need from Windows and Git Bash does not have.
#
# Usage: windows-desktop.ps1 crash PID      makes a program crash
#        windows-desktop.ps1 picture FILE   makes a picture of the screen
#        windows-desktop.ps1 inside PID     fails if its window is not all on the screen
#        windows-desktop.ps1 minimize PID   puts its window into the taskbar
#        windows-desktop.ps1 shown PID      waits until it is back from there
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
} elseif ($what -in "inside", "minimize", "shown") {
    Add-Type -AssemblyName System.Windows.Forms
    Add-Type -Namespace Pi -Name Win -MemberDefinition @'
public struct Rect { public int Left, Top, Right, Bottom; }
[DllImport("user32.dll")] public static extern bool GetWindowRect(IntPtr window, out Rect rect);
[DllImport("user32.dll")] public static extern bool ShowWindow(IntPtr window, int how);
[DllImport("user32.dll")] public static extern bool IsIconic(IntPtr window);
'@
    $window = (Get-Process -Id $which).MainWindowHandle
    if ($window -eq [IntPtr]::Zero) { throw "$which has no window" }
    if ($what -eq "inside") {
        $rect = New-Object Pi.Win+Rect
        [void][Pi.Win]::GetWindowRect($window, [ref]$rect)
        $room = [System.Windows.Forms.Screen]::PrimaryScreen.WorkingArea
        $said = "the window is at $($rect.Left),$($rect.Top) to $($rect.Right),$($rect.Bottom), and there is room for $room"
        $said
        if ($rect.Left -lt $room.Left -or $rect.Top -lt $room.Top -or $rect.Right -gt $room.Right -or $rect.Bottom -gt $room.Bottom) { throw $said }
    } elseif ($what -eq "minimize") {
        [void][Pi.Win]::ShowWindow($window, 6)
        if (-not [Pi.Win]::IsIconic($window)) { throw "it is not in the taskbar" }
    } else {
        for ($i = 0; [Pi.Win]::IsIconic($window); $i++) {
            if ($i -gt 40) { throw "the window stays in the taskbar" }
            Start-Sleep -Milliseconds 250
        }
    }
} else {
    throw "what?"
}
