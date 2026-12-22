if (Test-Path .adesh_cache\jit) { Remove-Item -Recurse -Force .adesh_cache\jit }
$files = Get-ChildItem -Path examples\extend -Filter *.adesh | Sort-Object Name
$allPass = $true
foreach ($f in $files) {
    $path = $f.FullName
    $name = $f.Name
    $outInterp = (& .\target\debug\adesh.exe run --interp $path 2>$null | Out-String)
    $ecInterp = $LASTEXITCODE
    $outNjit = (& .\target\debug\adesh.exe run --njit $path 2>$null | Out-String)
    $ecNjit = $LASTEXITCODE
    $outAdeshNjit = (& .\target\debug\adesh.exe run --adesh-njit $path 2>$null | Out-String)
    $ecAdeshNjit = $LASTEXITCODE

    function Normalize($s, $isBench) {
        $lines = $s -split "`r?`n" | ForEach-Object { $_.Trim() } | Where-Object {
            $_ -ne "" -and
            $_ -notmatch "Interpreter ready" -and
            $_ -notmatch "^\[engine\]"
        }
        if ($isBench) {
            $lines = $lines | ForEach-Object {
                $_ -replace ":\s*[0-9.eE+-]+\s*s$", ": <TIME>"
            }
        }
        return ($lines -join "`n")
    }

    $isBench = ($name -eq "04_performance_bench.adesh")
    $nI = Normalize $outInterp $isBench
    $nN = Normalize $outNjit $isBench
    $nA = Normalize $outAdeshNjit $isBench

    $match = ($ecInterp -eq 0) -and ($ecNjit -eq 0) -and ($ecAdeshNjit -eq 0) -and ($nI -eq $nN) -and ($nI -eq $nA)
    if ($match) {
        Write-Host "PASS: $name (exit=$ecInterp/$ecNjit/$ecAdeshNjit)"
    } else {
        $allPass = $false
        Write-Host "FAIL: $name (exit=$ecInterp/$ecNjit/$ecAdeshNjit)"
        Write-Host "  [interp]:`n$nI"
        Write-Host "  [njit]:`n$nN"
        Write-Host "  [adesh-njit]:`n$nA"
    }
}
if ($allPass) {
    Write-Host "`nALL 22 EXAMPLES PASSED AND MATCHED ACROSS ALL 3 BACKENDS!"
    exit 0
} else {
    Write-Host "`nSOME EXAMPLES FAILED!"
    exit 1
}