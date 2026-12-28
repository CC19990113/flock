@echo off
setlocal DisableDelayedExpansion
set "NODE="
for %%I in (node.exe) do set "NODE=%%~$PATH:I"
if not defined NODE (
  echo Node.js 24 is required on PATH.
  exit /b 1
)
if "%~1"=="" goto guide
"%NODE%" "%~dp0..\src\cli\index.mjs" %*
exit /b %errorlevel%
:guide
"%NODE%" "%~dp0..\src\cli\index.mjs" ngrok-wizard --interactive --write
set "RESULT=%errorlevel%"
pause
exit /b %RESULT%
