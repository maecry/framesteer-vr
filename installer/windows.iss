#define AppName "FrameSteer VR"
#define FFmpegArchive "ffmpeg-9.1-essentials_build.zip"
#define FFmpegUrl "https://github.com/GyanD/codexffmpeg/releases/download/9.1/" + FFmpegArchive
#define FFmpegSHA256 "b9bbbb3acece000cbeec994f856649354e52c773807841e78908374b24d658fd"

[Setup]
AppId={{12B95C77-B688-4E32-82BC-72235FC1384F}
AppName={#AppName}
AppVersion={#AppVersion}
DefaultDirName={localappdata}\Programs\{#AppName}
DefaultGroupName={#AppName}
UninstallDisplayIcon={app}\vr2normal.exe
PrivilegesRequired=lowest
ArchitecturesAllowed=x64compatible
ArchitecturesInstallIn64BitMode=x64compatible
MinVersion=10.0
DisableWelcomePage=no
WizardStyle=modern dynamic
Compression=lzma2
SolidCompression=yes
ArchiveExtraction=full
OutputDir={#InstallerDir}
OutputBaseFilename=FrameSteer-VR-Setup-{#AppVersion}-x64

[INI]
Filename: "{app}\framesteer-install.ini"; Section: "FrameSteer"; Key: "Version"; String: "{#AppVersion}"

[UninstallDelete]
Type: files; Name: "{app}\framesteer-install.ini"

[Tasks]
Name: "ffmpeg"; Description: "Download FFmpeg and FFprobe (114 MB)"; GroupDescription: "Video tools:"
Name: "desktopicon"; Description: "Create a desktop shortcut"; GroupDescription: "Shortcuts:"; Flags: unchecked

[Files]
Source: "{#ReleaseDir}\vr2normal.exe"; DestDir: "{app}"; Flags: ignoreversion
Source: "{#ReleaseDir}\vr2normal-cli.exe"; DestDir: "{app}"; Flags: ignoreversion
Source: "..\LICENSE"; DestDir: "{app}"; Flags: ignoreversion
Source: "{#FFmpegUrl}"; DestName: "{#FFmpegArchive}"; DestDir: "{app}\ffmpeg"; ExternalSize: 119467219; Hash: "{#FFmpegSHA256}"; Flags: external download extractarchive ignoreversion recursesubdirs createallsubdirs; Tasks: ffmpeg; Check: NeedFFmpeg

[Icons]
Name: "{group}\{#AppName}"; Filename: "{app}\vr2normal.exe"; WorkingDir: "{app}"
Name: "{autodesktop}\{#AppName}"; Filename: "{app}\vr2normal.exe"; WorkingDir: "{app}"; Tasks: desktopicon

[Run]
Filename: "{app}\vr2normal.exe"; Description: "Launch {#AppName}"; Flags: nowait postinstall skipifsilent

[Code]
function NeedFFmpeg: Boolean;
var
  Bin: String;
begin
  Bin := ExpandConstant('{app}\ffmpeg\ffmpeg-9.1-essentials_build\bin\');
  Result := not (FileExists(Bin + 'ffmpeg.exe') and FileExists(Bin + 'ffprobe.exe'));
end;
