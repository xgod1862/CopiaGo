; Generated from the static deploy.ps1 by the signed Explorer packaging step.
#include ExplorerDir + "\deployment-source.iss"

procedure UpdateExplorerIdentity(Installing: Boolean);
var
  Parameters, ExeName, Directory, Action, Warning: String;
  ResultCode: Integer;
  Started: Boolean;
begin
  if GetWindowsVersion < $0A0055F0 then
    Exit;
  Directory := ExpandConstant('{app}');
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
