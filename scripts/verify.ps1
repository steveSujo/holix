$ErrorActionPreference = "Stop"

$RepoRoot = (Resolve-Path (Join-Path $PSScriptRoot "..")).Path
$Drive = $RepoRoot.Substring(0, 1).ToLowerInvariant()
$Rest = $RepoRoot.Substring(2).Replace('\', '/')
$WslRepo = "/mnt/$Drive$Rest"

wsl --exec bash -c "cd '$WslRepo' && tr -d '\r' < scripts/verify.sh | bash -euo pipefail"
if ($LASTEXITCODE -ne 0) {
    exit $LASTEXITCODE
}
