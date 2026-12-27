; Tauri may render the template in a temporary build directory.
!ifdef TAURIDIR
  !define FLOCK_HOOK_SCRIPT "${TAURIDIR}\nsis\stop-flock-installed-cli.ps1"
!else
  !define FLOCK_HOOK_SCRIPT "${__FILEDIR__}\stop-flock-installed-cli.ps1"
!endif

!macro FlockRunHook MODE
  InitPluginsDir
  File "/oname=$PLUGINSDIR\stop-flock-installed-cli.ps1" "${FLOCK_HOOK_SCRIPT}"
  Push $0
  ; A 32-bit installer needs native PowerShell to inspect 64-bit image paths.
  StrCpy $0 "$SYSDIR\WindowsPowerShell\v1.0\powershell.exe"
  ${If} ${FileExists} "$WINDIR\Sysnative\WindowsPowerShell\v1.0\powershell.exe"
    StrCpy $0 "$WINDIR\Sysnative\WindowsPowerShell\v1.0\powershell.exe"
  ${EndIf}
  nsExec::ExecToLog '"$0" -NoProfile -NonInteractive -WindowStyle Hidden -ExecutionPolicy Bypass -File "$PLUGINSDIR\stop-flock-installed-cli.ps1" -InstallDir "$INSTDIR\." -Mode ${MODE}'
  Pop $0
  ${If} $0 != "0"
    DetailPrint "Flock ${MODE} hook failed ($0)"
    !if "${MODE}" != "PostInstall"
      Pop $0
      SetErrorLevel 1
      Abort "Could not prepare the Flock installation directory."
    !endif
  ${EndIf}
  Pop $0
!macroend

!macro NSIS_HOOK_PREINSTALL
  !insertmacro FlockRunHook PreInstall
!macroend

!macro NSIS_HOOK_PREUNINSTALL
  !insertmacro FlockRunHook PreUninstall
!macroend

!macro NSIS_HOOK_POSTINSTALL
  !insertmacro FlockRunHook PostInstall
!macroend
