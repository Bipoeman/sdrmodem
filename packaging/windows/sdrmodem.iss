; Inno Setup script: Windows installer for sdrmodem (application + command line).
; Built by the release workflow:
;   iscc /DAppVersion=0.1.2 /DSrcDir=<staging dir> /DOutDir=<output dir> packaging\windows\sdrmodem.iss
; The staging dir holds sdrmodem.exe, README.md, LICENSE, profiles\, the SDR driver DLLs
; (librtlsdr, libairspy, libiio, libusb and their MinGW dependencies) and zadig.exe.

#ifndef AppVersion
  #define AppVersion "0.0.0"
#endif
#ifndef SrcDir
  #define SrcDir "..\..\target\release"
#endif
#ifndef OutDir
  #define OutDir "."
#endif

[Setup]
AppId={{6F1C9E52-3B7A-4C1D-9E7B-5D2A8C4F1B63}
AppName=sdrmodem
AppVersion={#AppVersion}
AppPublisher=sdrmodem contributors
AppPublisherURL=https://github.com/Bipoeman/sdrmodem
DefaultDirName={autopf}\sdrmodem
DefaultGroupName=sdrmodem
DisableProgramGroupPage=yes
; Per-machine by default; the user may choose a per-user install (no admin rights).
PrivilegesRequired=admin
PrivilegesRequiredOverridesAllowed=dialog
ArchitecturesAllowed=x64compatible
ArchitecturesInstallIn64BitMode=x64compatible
ChangesEnvironment=yes
LicenseFile={#SrcDir}\LICENSE
SetupIconFile=..\..\assets\icon\sdrmodem.ico
UninstallDisplayIcon={app}\sdrmodem.exe
OutputDir={#OutDir}
OutputBaseFilename=sdrmodem-v{#AppVersion}-windows-x86_64-setup
Compression=lzma2
SolidCompression=yes
WizardStyle=modern
; Self-update runs this installer with /SILENT /UPDATE=1 while sdrmodem is closing:
; close it if it is still running, and start it again afterwards ([Run], IsUpdate).
CloseApplications=yes
RestartApplications=no

[Tasks]
Name: "addtopath"; Description: "Add sdrmodem to PATH (use it from a terminal)"; GroupDescription: "Command line:"
Name: "desktopicon"; Description: "Create a desktop icon"; GroupDescription: "Shortcuts:"; Flags: unchecked

[Files]
Source: "{#SrcDir}\sdrmodem.exe"; DestDir: "{app}"; Flags: ignoreversion
Source: "{#SrcDir}\*.dll"; DestDir: "{app}"; Flags: ignoreversion skipifsourcedoesntexist
Source: "{#SrcDir}\zadig.exe"; DestDir: "{app}"; Flags: ignoreversion skipifsourcedoesntexist
Source: "{#SrcDir}\README.md"; DestDir: "{app}"; Flags: ignoreversion
Source: "{#SrcDir}\LICENSE"; DestDir: "{app}"; Flags: ignoreversion
Source: "{#SrcDir}\profiles\*"; DestDir: "{app}\profiles"; Flags: ignoreversion recursesubdirs skipifsourcedoesntexist

[Icons]
Name: "{autoprograms}\sdrmodem"; Filename: "{app}\sdrmodem.exe"; WorkingDir: "{app}"
Name: "{autoprograms}\sdrmodem USB driver (Zadig)"; Filename: "{app}\zadig.exe"; Check: HasZadig
Name: "{autodesktop}\sdrmodem"; Filename: "{app}\sdrmodem.exe"; WorkingDir: "{app}"; Tasks: desktopicon

[Run]
; RTL-SDR and Airspy need the WinUSB driver: select the device in Zadig, choose WinUSB, Install Driver.
Filename: "{app}\zadig.exe"; Description: "Install the USB driver for an RTL-SDR / Airspy now (Zadig: pick the device, WinUSB, Install Driver)"; Flags: postinstall skipifsilent unchecked shellexec waituntilterminated; Check: HasZadig
Filename: "{app}\sdrmodem.exe"; Description: "Start sdrmodem"; Flags: nowait postinstall skipifsilent
; Self-update (sdrmodem ran this installer with /UPDATE=1): start the new version, not elevated.
Filename: "{app}\sdrmodem.exe"; Flags: nowait runasoriginaluser; Check: IsUpdate

[Code]
function IsUpdate: Boolean;
begin
  Result := ExpandConstant('{param:update|0}') = '1';
end;

function HasZadig: Boolean;
begin
  Result := FileExists(ExpandConstant('{app}\zadig.exe'));
end;

// PATH handling: machine PATH for an admin install, user PATH otherwise.
function EnvRoot: Integer;
begin
  if IsAdminInstallMode then Result := HKEY_LOCAL_MACHINE else Result := HKEY_CURRENT_USER;
end;

function EnvKey: String;
begin
  if IsAdminInstallMode then
    Result := 'SYSTEM\CurrentControlSet\Control\Session Manager\Environment'
  else
    Result := 'Environment';
end;

function PathHas(Paths, Dir: String): Boolean;
begin
  Result := Pos(';' + Uppercase(Dir) + ';', ';' + Uppercase(Paths) + ';') > 0;
end;

procedure CurStepChanged(CurStep: TSetupStep);
var
  Paths: String;
begin
  if (CurStep = ssPostInstall) and WizardIsTaskSelected('addtopath') then
  begin
    if not RegQueryStringValue(EnvRoot, EnvKey, 'Path', Paths) then Paths := '';
    if not PathHas(Paths, ExpandConstant('{app}')) then
    begin
      if (Paths <> '') and (Copy(Paths, Length(Paths), 1) <> ';') then Paths := Paths + ';';
      RegWriteExpandStringValue(EnvRoot, EnvKey, 'Path', Paths + ExpandConstant('{app}'));
    end;
  end;
end;

procedure CurUninstallStepChanged(CurUninstallStep: TUninstallStep);
var
  Paths, Dir: String;
  P: Integer;
begin
  if CurUninstallStep = usPostUninstall then
  begin
    if RegQueryStringValue(EnvRoot, EnvKey, 'Path', Paths) then
    begin
      Dir := ExpandConstant('{app}');
      Paths := ';' + Paths + ';';
      P := Pos(';' + Uppercase(Dir) + ';', Uppercase(Paths));
      if P > 0 then
      begin
        Delete(Paths, P, Length(Dir) + 1);
        Paths := Copy(Paths, 2, Length(Paths) - 2);
        RegWriteExpandStringValue(EnvRoot, EnvKey, 'Path', Paths);
      end;
    end;
  end;
end;
