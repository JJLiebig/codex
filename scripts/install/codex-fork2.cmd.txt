@echo off
setlocal DisableDelayedExpansion
if exist "%~dp0.codex-plus-plus-pending.json" (
  set "CODEX_PLUS_PLUS_FINISH_ONLY=1"
  "%SystemRoot%\System32\WindowsPowerShell\v1.0\powershell.exe" -NoProfile -ExecutionPolicy Bypass -File "%~dp0codex.ps1"
  if errorlevel 1 exit /b 1
  set "CODEX_PLUS_PLUS_FINISH_ONLY="
)
for %%I in ("%~dp0.") do set "CODEX_PLUS_PLUS_SHIM_DIR=%%~fI"
set "CODEX_PLUS_PLUS_IDENTITY_FILE=%~dp0.codex-plus-plus-leases\.identity.%RANDOM%%RANDOM%%RANDOM%"
set "CODEX_PLUS_PLUS_PARENT_IDENTITY=1"
"%SystemRoot%\System32\WindowsPowerShell\v1.0\powershell.exe" -NoProfile -NonInteractive -InputFormat None -ExecutionPolicy Bypass -File "%~dp0codex.ps1" >"%CODEX_PLUS_PLUS_IDENTITY_FILE%"
set "CODEX_PLUS_PLUS_PARENT_IDENTITY="
set "CODEX_PLUS_PLUS_IDENTITY="
set /p "CODEX_PLUS_PLUS_IDENTITY="<"%CODEX_PLUS_PLUS_IDENTITY_FILE%"
del /q "%CODEX_PLUS_PLUS_IDENTITY_FILE%" >nul 2>&1
for /f "tokens=1" %%A in ("%CODEX_PLUS_PLUS_IDENTITY%") do set "CODEX_PLUS_PLUS_PID=%%A"
for /f "tokens=2" %%A in ("%CODEX_PLUS_PLUS_IDENTITY%") do set "CODEX_PLUS_PLUS_STARTED=%%A"
if not defined CODEX_PLUS_PLUS_STARTED exit /b 1
:codex_plus_plus_retry
set "CODEX_PLUS_PLUS_GENERATION="
set /p "CODEX_PLUS_PLUS_GENERATION="<"%~dp0.codex-plus-plus-current"
if not defined CODEX_PLUS_PLUS_GENERATION exit /b 1
set "CODEX_PLUS_PLUS_LEASE_DIR=%~dp0.codex-plus-plus-leases\%CODEX_PLUS_PLUS_GENERATION%"
if exist "%CODEX_PLUS_PLUS_LEASE_DIR%\.pruning" goto codex_plus_plus_retry
if exist "%~dp0.codex-plus-plus-leases\%CODEX_PLUS_PLUS_GENERATION%.pruned" goto codex_plus_plus_retry
set "CODEX_PLUS_PLUS_LEASE=%CODEX_PLUS_PLUS_LEASE_DIR%\cmd.%CODEX_PLUS_PLUS_PID%.%CODEX_PLUS_PLUS_STARTED%.lease"
type nul >"%CODEX_PLUS_PLUS_LEASE%" 2>nul
if errorlevel 1 goto codex_plus_plus_retry
if exist "%CODEX_PLUS_PLUS_LEASE_DIR%\.pruning" goto codex_plus_plus_release_and_retry
if exist "%~dp0.codex-plus-plus-leases\%CODEX_PLUS_PLUS_GENERATION%.pruned" goto codex_plus_plus_release_and_retry
if not exist "%~dp0.codex-plus-plus-generations\%CODEX_PLUS_PLUS_GENERATION%\codex.exe" goto codex_plus_plus_release_and_retry
"%~dp0.codex-plus-plus-generations\%CODEX_PLUS_PLUS_GENERATION%\codex.exe" %*
set "CODEX_PLUS_PLUS_EXIT=%ERRORLEVEL%"
del /q "%CODEX_PLUS_PLUS_LEASE%" >nul 2>&1
exit /b %CODEX_PLUS_PLUS_EXIT%
:codex_plus_plus_release_and_retry
del /q "%CODEX_PLUS_PLUS_LEASE%" >nul 2>&1
goto codex_plus_plus_retry
