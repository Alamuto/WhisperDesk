; Instalador do WhisperDesk (Rust + gpui), Inno Setup 6. Gerado por package.ps1 a partir de dist\WhisperDesk\.
; Instala por usuário (sem UAC) por padrão; o usuário pode optar por "todos os usuários".
; AppId, pasta e ProgID próprios. Se a versão Python estiver instalada, oferece desinstalá-la (os dados
; em %LOCALAPPDATA%\WhisperDesk são compartilhados e ficam); se ela for mantida, os atalhos e o "Abrir com"
; ganham " (Rust)" para não colidir com os dela.

#define AppName "WhisperDesk"
#ifndef AppVersion
  #define AppVersion "2.2.6"
#endif
#define AppExe "WhisperDesk.exe"
#define SrcDir "..\dist\WhisperDesk"
#define ProgId "WhisperDeskRs.Media"
; AppId do instalador da versão Python (installer\WhisperDesk.iss na raiz do repositório original)
#define PythonAppId "{6F1C7C1E-3B7A-4C55-9E7B-5A2D8E4B9C21}"

[Setup]
AppId={{B3E0A4D2-6C1F-4E8B-9A57-2F4D7C9E1A63}
AppName={#AppName}
AppVersion={#AppVersion}
AppVerName={#AppName} {#AppVersion}
AppPublisher={#AppName}
AppPublisherURL=https://github.com/Alamuto/whisperdesk-rs
VersionInfoVersion={#AppVersion}.0
DefaultDirName={autopf}\WhisperDesk-rs
DefaultGroupName={#AppName}
DisableProgramGroupPage=yes
PrivilegesRequired=lowest
PrivilegesRequiredOverridesAllowed=dialog
ArchitecturesAllowed=x64compatible
ArchitecturesInstallIn64BitMode=x64compatible
MinVersion=10.0.17763
OutputDir=..\dist
OutputBaseFilename=WhisperDesk-rs-{#AppVersion}-setup-x64
SetupIconFile=..\assets\icon.ico
UninstallDisplayIcon={app}\{#AppExe}
UninstallDisplayName={code:DisplayName}
Compression=lzma2/ultra64
SolidCompression=yes
LZMAUseSeparateProcess=yes
LZMANumBlockThreads=4
WizardStyle=modern
CloseApplications=yes
RestartApplications=no
ChangesAssociations=yes
; avisa o Explorer e os terminais abertos depois de mexer no PATH
ChangesEnvironment=yes

[Languages]
Name: "en"; MessagesFile: "compiler:Default.isl"
Name: "pt"; MessagesFile: "compiler:Languages\BrazilianPortuguese.isl"

[CustomMessages]
en.AssocTask=Add WhisperDesk to "Open with" for audio and video files
pt.AssocTask=Adicionar o WhisperDesk ao "Abrir com" de arquivos de áudio e vídeo
en.RemoveData=Also remove downloaded models, unfinished jobs and settings?%n%nThey are shared with the Python version of WhisperDesk, if installed.%n%n(%1)
en.RemovePython=Uninstall the Python version of WhisperDesk (models, history and settings are kept)
pt.RemovePython=Desinstalar a versão Python do WhisperDesk (modelos, histórico e configurações são mantidos)
en.RemovePythonFailed=The Python version of WhisperDesk could not be uninstalled (code %1). It stays installed; you can remove it later in Settings > Apps.
pt.RemovePythonFailed=Não foi possível desinstalar a versão Python do WhisperDesk (código %1). Ela continua instalada; dá para removê-la depois em Configurações > Aplicativos.
en.AddToPath=Add the command line (whisperdesk-cli) to PATH
pt.AddToPath=Adicionar a linha de comando (whisperdesk-cli) ao PATH
pt.RemoveData=Remover também os modelos baixados, trabalhos inacabados e configurações?%n%nEles são compartilhados com a versão Python do WhisperDesk, se instalada.%n%n(%1)

[Tasks]
Name: "desktopicon"; Description: "{cm:CreateDesktopIcon}"; GroupDescription: "{cm:AdditionalIcons}"; Flags: unchecked
Name: "openwith"; Description: "{cm:AssocTask}"; GroupDescription: "{cm:AdditionalIcons}"
Name: "addtopath"; Description: "{cm:AddToPath}"
Name: "removepython"; Description: "{cm:RemovePython}"; Check: PythonInstalled

[InstallDelete]
; atalhos das versões até a 2.2.6, que se chamavam "WhisperDesk (Rust)"; recriados abaixo se ainda for o caso
Type: files; Name: "{autoprograms}\{#AppName} (Rust).lnk"
Type: files; Name: "{autodesktop}\{#AppName} (Rust).lnk"

[Files]
Source: "{#SrcDir}\*"; DestDir: "{app}"; Flags: ignoreversion recursesubdirs createallsubdirs

[Icons]
Name: "{autoprograms}\{code:DisplayName}"; Filename: "{app}\{#AppExe}"
Name: "{autodesktop}\{code:DisplayName}"; Filename: "{app}\{#AppExe}"; Tasks: desktopicon

[Registry]
; ProgID próprio + "Abrir com" (não sequestra a associação padrão do usuário).
Root: HKA; Subkey: "Software\Classes\{#ProgId}"; ValueType: string; ValueName: ""; ValueData: "{code:DisplayName}"; Flags: uninsdeletekey; Tasks: openwith
Root: HKA; Subkey: "Software\Classes\{#ProgId}\DefaultIcon"; ValueType: string; ValueName: ""; ValueData: "{app}\{#AppExe},0"; Tasks: openwith
Root: HKA; Subkey: "Software\Classes\{#ProgId}\shell\open\command"; ValueType: string; ValueName: ""; ValueData: """{app}\{#AppExe}"" ""%1"""; Tasks: openwith
Root: HKA; Subkey: "Software\Classes\.mp3\OpenWithProgids"; ValueType: string; ValueName: "{#ProgId}"; ValueData: ""; Flags: uninsdeletevalue; Tasks: openwith
Root: HKA; Subkey: "Software\Classes\.wav\OpenWithProgids"; ValueType: string; ValueName: "{#ProgId}"; ValueData: ""; Flags: uninsdeletevalue; Tasks: openwith
Root: HKA; Subkey: "Software\Classes\.m4a\OpenWithProgids"; ValueType: string; ValueName: "{#ProgId}"; ValueData: ""; Flags: uninsdeletevalue; Tasks: openwith
Root: HKA; Subkey: "Software\Classes\.flac\OpenWithProgids"; ValueType: string; ValueName: "{#ProgId}"; ValueData: ""; Flags: uninsdeletevalue; Tasks: openwith
Root: HKA; Subkey: "Software\Classes\.ogg\OpenWithProgids"; ValueType: string; ValueName: "{#ProgId}"; ValueData: ""; Flags: uninsdeletevalue; Tasks: openwith
Root: HKA; Subkey: "Software\Classes\.opus\OpenWithProgids"; ValueType: string; ValueName: "{#ProgId}"; ValueData: ""; Flags: uninsdeletevalue; Tasks: openwith
Root: HKA; Subkey: "Software\Classes\.aac\OpenWithProgids"; ValueType: string; ValueName: "{#ProgId}"; ValueData: ""; Flags: uninsdeletevalue; Tasks: openwith
Root: HKA; Subkey: "Software\Classes\.wma\OpenWithProgids"; ValueType: string; ValueName: "{#ProgId}"; ValueData: ""; Flags: uninsdeletevalue; Tasks: openwith
Root: HKA; Subkey: "Software\Classes\.mp4\OpenWithProgids"; ValueType: string; ValueName: "{#ProgId}"; ValueData: ""; Flags: uninsdeletevalue; Tasks: openwith
Root: HKA; Subkey: "Software\Classes\.mkv\OpenWithProgids"; ValueType: string; ValueName: "{#ProgId}"; ValueData: ""; Flags: uninsdeletevalue; Tasks: openwith
Root: HKA; Subkey: "Software\Classes\.mov\OpenWithProgids"; ValueType: string; ValueName: "{#ProgId}"; ValueData: ""; Flags: uninsdeletevalue; Tasks: openwith
Root: HKA; Subkey: "Software\Classes\.avi\OpenWithProgids"; ValueType: string; ValueName: "{#ProgId}"; ValueData: ""; Flags: uninsdeletevalue; Tasks: openwith
Root: HKA; Subkey: "Software\Classes\.webm\OpenWithProgids"; ValueType: string; ValueName: "{#ProgId}"; ValueData: ""; Flags: uninsdeletevalue; Tasks: openwith
Root: HKA; Subkey: "Software\Classes\.wmv\OpenWithProgids"; ValueType: string; ValueName: "{#ProgId}"; ValueData: ""; Flags: uninsdeletevalue; Tasks: openwith

[Run]
Filename: "{app}\{#AppExe}"; Description: "{cm:LaunchProgram,{#AppName}}"; Flags: nowait postinstall skipifsilent

[Code]
const
  PythonUninstallKey = 'Software\Microsoft\Windows\CurrentVersion\Uninstall\{#PythonAppId}_is1';

{ Comando de desinstalação da versão Python, se ela estiver instalada (por usuário ou para todos). }
function PythonUninstaller(var Cmd: String): Boolean;
begin
  Result := RegQueryStringValue(HKCU, PythonUninstallKey, 'UninstallString', Cmd)
    or RegQueryStringValue(HKLM64, PythonUninstallKey, 'UninstallString', Cmd)
    or RegQueryStringValue(HKLM32, PythonUninstallKey, 'UninstallString', Cmd);
  Result := Result and (Cmd <> '');
end;

function PythonInstalled: Boolean;
var
  Cmd: String;
begin
  Result := PythonUninstaller(Cmd);
end;

{ Nome dos atalhos e do "Abrir com": "WhisperDesk", ou "WhisperDesk (Rust)" ao lado da versão Python. }
function DisplayName(Param: String): String;
begin
  Result := '{#AppName}';
  if PythonInstalled then
    Result := Result + ' (Rust)';
end;

procedure RemovePython;
var
  Cmd: String;
  Code, Waited: Integer;
begin
  if not PythonUninstaller(Cmd) then
    Exit;
  WizardForm.StatusLabel.Caption := CustomMessage('RemovePython');
  { desinstalação silenciosa: o desinstalador dela não pergunta sobre os dados, que ficam }
  if not Exec(RemoveQuotes(Cmd), '/VERYSILENT /SUPPRESSMSGBOXES /NORESTART', '', SW_HIDE,
      ewWaitUntilTerminated, Code) then
    Code := -1;
  { o desinstalador do Inno termina numa cópia de si mesmo; espera a entrada sumir (até 60 s) }
  Waited := 0;
  while (Code = 0) and PythonInstalled and (Waited < 60000) do
  begin
    Sleep(500);
    Waited := Waited + 500;
  end;
  if PythonInstalled then
  begin
    Log(Format('Desinstalação da versão Python falhou: código %d, comando %s', [Code, Cmd]));
    if not WizardSilent then
      MsgBox(FmtMessage(CustomMessage('RemovePythonFailed'), [IntToStr(Code)]), mbError, MB_OK);
  end;
end;

{ PATH do usuário (instalação por usuário) ou do sistema (para todos). }
procedure PathKey(var Root: Integer; var Key: String);
begin
  if IsAdminInstallMode then
  begin
    Root := HKLM;
    Key := 'SYSTEM\CurrentControlSet\Control\Session Manager\Environment';
  end else begin
    Root := HKCU;
    Key := 'Environment';
  end;
end;

function SamePathEntry(Entry, Dir: String): Boolean;
begin
  Entry := RemoveBackslashUnlessRoot(Trim(RemoveQuotes(Trim(Entry))));
  Result := (Entry <> '') and (CompareText(Entry, RemoveBackslashUnlessRoot(Dir)) = 0);
end;

{ Põe ou tira a pasta do app do PATH. Só reescreve o valor se a presença dela mudar; as outras
  entradas ficam como estão. }
procedure SetAppInPath(Add: Boolean);
var
  Root: Integer;
  Key, Dir, Old, Rest, Item, Kept: String;
  P: Integer;
  Found: Boolean;
begin
  PathKey(Root, Key);
  Dir := ExpandConstant('{app}');
  if not RegQueryStringValue(Root, Key, 'Path', Old) then
    Old := '';
  Found := False;
  Kept := '';
  Rest := Old;
  while Rest <> '' do
  begin
    P := Pos(';', Rest);
    if P = 0 then
    begin
      Item := Rest;
      Rest := '';
    end else begin
      Item := Copy(Rest, 1, P - 1);
      Delete(Rest, 1, P);
    end;
    if SamePathEntry(Item, Dir) then
      Found := True
    else begin
      if Kept <> '' then
        Kept := Kept + ';';
      Kept := Kept + Item;
    end;
  end;
  if Add and not Found then
  begin
    if (Old = '') or (Copy(Old, Length(Old), 1) = ';') then
      Kept := Old + Dir
    else
      Kept := Old + ';' + Dir;
  end else if Add or not Found then
    Exit;
  { o PATH do usuário costuma ser REG_EXPAND_SZ (%USERPROFILE%…): mantém as variáveis }
  if not RegWriteExpandStringValue(Root, Key, 'Path', Kept) then
    Log('PATH: falha ao gravar')
  else if Add then
    Log('PATH: adicionado ' + Dir)
  else
    Log('PATH: removido ' + Dir);
end;

procedure CurStepChanged(CurStep: TSetupStep);
begin
  if (CurStep = ssInstall) and WizardIsTaskSelected('removepython') then
    RemovePython;
  { desmarcar a opção numa reinstalação também tira a pasta do PATH }
  if CurStep = ssPostInstall then
    SetAppInPath(WizardIsTaskSelected('addtopath'));
end;

procedure CurUninstallStepChanged(CurUninstallStep: TUninstallStep);
var
  LocalData, RoamingData: String;
begin
  if CurUninstallStep = usUninstall then
    SetAppInPath(False);
  if CurUninstallStep = usPostUninstall then
  begin
    LocalData := ExpandConstant('{localappdata}\WhisperDesk');
    RoamingData := ExpandConstant('{userappdata}\WhisperDesk');
    if (DirExists(LocalData) or DirExists(RoamingData)) and not UninstallSilent then
      if MsgBox(FmtMessage(CustomMessage('RemoveData'), [LocalData]), mbConfirmation, MB_YESNO or MB_DEFBUTTON2) = IDYES then
      begin
        DelTree(LocalData, True, True, True);
        DelTree(RoamingData, True, True, True);
      end;
  end;
end;
