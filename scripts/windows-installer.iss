; The installer of Pi Desktop for Windows. scripts/windows-app.sh calls it with
; the version (/DVersion=) and the folder that has the app (/DApp=).

[Setup]
; Never changes: it tells Windows which app a new version replaces.
AppId={{6E0C5C0B-7F0E-4B7D-9C55-6B0E0B8F3A51}
AppName=Pi Desktop
AppVersion={#Version}
AppVerName=Pi Desktop {#Version}
AppSupportURL=https://github.com/geojakes/pi-desktop/issues
; The app has this name while it runs. The installer and the uninstaller then ask
; the user to close it, because Windows can't replace or delete it.
AppMutex=dev.pi-desktop.app
; For this user alone, so no administrator has to agree.
PrivilegesRequired=lowest
DefaultDirName={autopf}\Pi Desktop
DisableDirPage=auto
DisableProgramGroupPage=yes
ArchitecturesAllowed=x64compatible
ArchitecturesInstallIn64BitMode=x64compatible
; The first with sockets that have a file name is 1803. This is 1809.
MinVersion=10.0.17763
SetupIconFile=..\assets\icon.ico
UninstallDisplayIcon={app}\pi-desktop.exe
WizardStyle=modern
Compression=lzma2
SolidCompression=yes
OutputDir=..\target\windows
OutputBaseFilename=Pi-Desktop-{#Version}-setup

[Files]
Source: "{#App}\*"; DestDir: "{app}"; Flags: ignoreversion

[Icons]
; The ID is the one that crates/app gives to Windows.
Name: "{autoprograms}\Pi Desktop"; Filename: "{app}\pi-desktop.exe"; AppUserModelID: "dev.pi-desktop.app"

[Run]
Filename: "{app}\pi-desktop.exe"; Description: "Start Pi Desktop"; Flags: nowait postinstall skipifsilent
