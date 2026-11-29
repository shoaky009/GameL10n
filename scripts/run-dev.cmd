@echo off
setlocal DisableDelayedExpansion
rem Preserve the installer lock shared with applications outside this checkout.
if not defined GAMEL10N_INSTALL_LOCK_TEMP (
    if defined TMP (
        set "GAMEL10N_INSTALL_LOCK_TEMP=%TMP%"
    ) else if defined TEMP (
        set "GAMEL10N_INSTALL_LOCK_TEMP=%TEMP%"
    ) else if defined USERPROFILE (
        set "GAMEL10N_INSTALL_LOCK_TEMP=%USERPROFILE%"
    ) else (
        set "GAMEL10N_INSTALL_LOCK_TEMP=%SystemRoot%"
    )
)
for %%D in ("%~dp0..\target\tmp") do set "TMP=%%~fD"
if not exist "%TMP%\." mkdir "%TMP%" 2>nul
if not exist "%TMP%\." exit /b 1
set "TEMP=%TMP%"
set "TMPDIR=%TMP%"
%*
exit /b %errorlevel%
