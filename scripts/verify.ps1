param(
    [ValidateSet("dev", "rust", "lean", "aeneas", "kani", "release")]
    [string]$Mode = "dev",
    [string]$Crate = "",
    [string]$Harness = ""
)

$ErrorActionPreference = "Stop"

$RepoRoot = (Resolve-Path (Join-Path $PSScriptRoot "..")).Path
$Drive = $RepoRoot.Substring(0, 1).ToLowerInvariant()
$Rest = $RepoRoot.Substring(2).Replace('\', '/')
$WslRepo = "/mnt/$Drive$Rest"

$EnvPrefix = "TARGET_CRATE='$Crate' TARGET_HARNESS='$Harness'"
wsl --exec bash -c "cd '$WslRepo' && tr -d '\r' < scripts/verify.sh | $EnvPrefix bash -euo pipefail -s -- '$Mode'"
if ($LASTEXITCODE -ne 0) {
    exit $LASTEXITCODE
}
