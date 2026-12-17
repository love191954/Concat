[Setup]
AppId=ConcatPersonalAI080Test
AppName=Concat Personal AI Test
AppVersion=0.8.0
DefaultDirName={code:DefaultFolder}
PrivilegesRequired=lowest
ArchitecturesAllowed=x64compatible
ArchitecturesInstallIn64BitMode=x64compatible
OutputDir=..\..\..\..\outputs
OutputBaseFilename=Concat-Personal-AI-0.8.0-test-x64
Compression=lzma2/fast
SolidCompression=yes
DisableDirPage=yes
UsePreviousAppDir=no
UninstallDisplayIcon={app}\concat.exe
[Dirs]
Name: "{app}\portable"
[Files]
Source: "..\..\..\stageAI\*"; DestDir: "{app}"; Excludes: "__pycache__,*.pyc,*.log,*.gguf,*.onnx,device.json,portable,unins*"; Flags: recursesubdirs ignoreversion createallsubdirs
[Icons]
Name: "{userprograms}\Concat Personal AI 0.8 Test"; Filename: "{app}\concat.exe"
Name: "{userdesktop}\Concat Personal AI 0.8 Test"; Filename: "{app}\concat.exe"
[Code]
function DefaultFolder(Param: String): String;
begin
  if DirExists('D:\') then Result := 'D:\Concat Personal AI Test 080'
  else Result := ExpandConstant('{localappdata}\Programs\Concat Personal AI Test 080');
end;
