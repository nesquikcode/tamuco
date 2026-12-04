#Requires -Version 5.1
# Thin wrapper for a release build. All build.ps1 options are forwarded:
#   .\build-release.ps1 -Targets mobile -Abis arm64-v8a

& (Join-Path $PSScriptRoot 'build.ps1') -Configuration Release @args
exit $LASTEXITCODE
