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
rem Keep local test providers and desktop IPC on loopback, as in run-dev.sh.
setlocal EnableDelayedExpansion
if defined NO_PROXY (
    set "NO_PROXY=!NO_PROXY!,localhost,127.0.0.1,::1"
) else (
    set "NO_PROXY=localhost,127.0.0.1,::1"
)
setlocal DisableDelayedExpansion
%*
exit /b %errorlevel%
