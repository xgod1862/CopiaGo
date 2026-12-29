; Generated from the reviewed deploy.ps1, also used to remove an old signed extension.
#include DeploymentDir + "\deployment-source.iss"

procedure UpdateExplorerIdentity(Installing: Boolean; Directory: String);
var
  Parameters, ExeName, Action, Warning: String;
  ResultCode: Integer;
  Started: Boolean;
begin
  if GetWindowsVersion < $0A0055F0 then
    Exit;
  ExeName := ExpandConstant('{sys}\WindowsPowerShell\v1.0\powershell.exe');
  if Installing then
  begin
    Action := 'Install';
    Warning := 'ExplorerAddFailed';
  end
  else
  begin
    Action := 'Remove';
    Warning := 'ExplorerRemoveFailed';
  end;
  Parameters := '-NoLogo -NoProfile -NonInteractive -Command "' +
    ExplorerDeployment + 'Sync-CopiaGoExplorerPackage ' + Action + '"';
  if Installing then
    Started := ExecAsOriginalUser(ExeName, Parameters, Directory, SW_HIDE, ewWaitUntilTerminated, ResultCode)
  else
    Started := Exec(ExeName, Parameters, Directory, SW_HIDE, ewWaitUntilTerminated, ResultCode);
  if (not Started) or (ResultCode <> 0) then
  begin
    Log('Explorer package ' + Action + ' failed. Code ' + IntToStr(ResultCode));
    SuppressibleMsgBox(CustomMessage(Warning), mbInformation, MB_OK, IDOK);
  end;
end;
