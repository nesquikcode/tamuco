#Requires -Version 5.1
# Thin wrapper for a debug build. All build.ps1 options are forwarded:
#   .\build-debug.ps1 -Targets desktop

& (Join-Path $PSScriptRoot 'build.ps1') -Configuration Debug @args
exit $LASTEXITCODE
