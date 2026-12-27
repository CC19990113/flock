; Move and stop only the installed executables before replacing or removing
; files. The helper compares normalized executable paths so another Flock CLI
; installed elsewhere is never terminated by name. It also cleans stale
; .flock-old-*.exe backups during install and post-install cleanup.
!macro FlockStopInstalledCli Mode
  InitPluginsDir
  SetOutPath "$PLUGINSDIR"
  File "/oname=flock-stop-installed-cli.ps1" "${TAURIDIR}\nsis\stop-flock-installed-cli.ps1"
  nsExec::ExecToStack `"$SYSDIR\WindowsPowerShell\v1.0\powershell.exe" -NoProfile -NonInteractive -ExecutionPolicy Bypass -WindowStyle Hidden -File "$PLUGINSDIR\flock-stop-installed-cli.ps1" -InstallDir "$INSTDIR" -Mode "${Mode}"`
  Pop $0
  Pop $1
  SetOutPath "$INSTDIR"
  ${If} $0 != 0
    DetailPrint "Failed to stop $INSTDIR\flock.exe (exit code $0): $1"
    Abort "Unable to stop Flock CLI at $INSTDIR\flock.exe. Close it and try again."
  ${EndIf}
!macroend

!macro NSIS_HOOK_PREINSTALL
  !insertmacro FlockStopInstalledCli PreInstall
!macroend

!macro NSIS_HOOK_PREUNINSTALL
  !insertmacro FlockStopInstalledCli PreUninstall
!macroend

!macro NSIS_HOOK_POSTINSTALL
  !insertmacro FlockStopInstalledCli PostInstall
!macroend
