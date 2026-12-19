param(
    [int]$Runs = 5,
    [switch]$SkipRef
)

$ErrorActionPreference = "Stop"
$RepoRoot = (Resolve-Path "$PSScriptRoot\..\..\..").Path
$BenchDir = $PSScriptRoot
$Raw80m   = Join-Path $BenchDir "raw_80m.adesh"
$Raw8m    = Join-Path $RepoRoot "examples\perf\raw_loops.adesh"
$NativeOpt = Join-Path $RepoRoot "examples\perf\native_optimization_benchmark.adesh"

function Measure-Adesh {
    param(
        [string]$Label,
        [string]$Exe,
        [string]$File,
        [string[]]$ExtraArgs,
        [double]$Ops,
        [int]$Count
    )
    $execTimes = @()
    $compTimes = @()
    $prevEap = $ErrorActionPreference
    $ErrorActionPreference = "Continue"
    try {
        # 1 warmup run
        $null = & $Exe run $File @ExtraArgs --profile 2>&1
        for ($i = 0; $i -lt $Count; $i++) {
            $out = & $Exe run $File @ExtraArgs --profile 2>&1 | Out-String
            if ($out -match "Native JIT Compilation:\s*([0-9.]+)(µs|us|ms|s)") {
                $v = [double]$Matches[1]; $u = $Matches[2]
                $compTimes += switch ($u) { "µs" { $v / 1000.0 } "us" { $v / 1000.0 } "ms" { $v } "s" { $v * 1000.0 } }
            }
            if ($out -match "Direct Native CPU Execution:\s*([0-9.]+)(µs|us|ms|s)") {
                $v = [double]$Matches[1]; $u = $Matches[2]
                $execTimes += switch ($u) { "µs" { $v / 1000.0 } "us" { $v / 1000.0 } "ms" { $v } "s" { $v * 1000.0 } }
            } elseif ($out -match "Execution time:\s*([0-9.]+)(µs|us|ms|s)") {
                $v = [double]$Matches[1]; $u = $Matches[2]
                $execTimes += switch ($u) { "µs" { $v / 1000.0 } "us" { $v / 1000.0 } "ms" { $v } "s" { $v * 1000.0 } }
            }
        }
    } finally {
        $ErrorActionPreference = $prevEap
    }
    $s = $execTimes | Sort-Object
    $n = $s.Count
    if ($n -eq 0) { Write-Host "$Label : no timing parsed"; return }
    $med = $s[[int]($n / 2)]
    $min = $s[0]
    $max = $s[$n - 1]
    $medM = $Ops / ($med / 1000.0) / 1e6
    $bestM = $Ops / ($min / 1000.0) / 1e6
    $compStr = ""
    if ($compTimes.Count -gt 0) {
        $cs = $compTimes | Sort-Object
        $compStr = (" | comp_med={0,6:F3}ms" -f $cs[[int]($cs.Count / 2)])
    }
    Write-Host ("{0,-30} n={1,2} | min={2,7:F3}ms  med={3,7:F3}ms  max={4,7:F3}ms | med={5,8:F2} M/s  best={6,8:F2} M/s{7}" -f $Label, $n, $min, $med, $max, $medM, $bestM, $compStr)
}

function Run-Suite {
    param([string]$Tag, [string]$Exe)
    if (-not (Test-Path $Exe)) {
        Write-Host "[$Tag] Skipped (binary not found: $Exe)"
        return
    }
    Write-Host ""
    Write-Host "================================================================"
    Write-Host "  $Tag : $Exe"
    Write-Host "================================================================"
    Write-Host "--- raw_80m.adesh (80,250,000 non-foldable iterations) ---"
    Measure-Adesh "Cranelift NJIT (--njit)"    $Exe $Raw80m @("--njit")       80250000.0 $Runs
    Measure-Adesh "Adesh NJIT (--adesh-njit)"  $Exe $Raw80m @("--adesh-njit") 80250000.0 $Runs

    Write-Host "--- raw_loops.adesh (8,250,000 non-foldable iterations) ---"
    $interpRuns = [Math]::Min($Runs, 10)
    Measure-Adesh "Interpreter"                $Exe $Raw8m  @("--backend=interpreter") 8250000.0 $interpRuns
    Measure-Adesh "Cranelift NJIT (--njit)"    $Exe $Raw8m  @("--njit")       8250000.0 $Runs
    Measure-Adesh "Adesh NJIT (--adesh-njit)"  $Exe $Raw8m  @("--adesh-njit") 8250000.0 $Runs

    Write-Host "--- native_optimization_benchmark.adesh (1,410,000 logical iterations) ---"
    Measure-Adesh "Interpreter"                $Exe $NativeOpt @("--backend=interpreter") 1410000.0 $interpRuns
    Measure-Adesh "Cranelift NJIT (--njit)"    $Exe $NativeOpt @("--njit")              1410000.0 $Runs
    Measure-Adesh "Adesh NJIT (--adesh-njit)"  $Exe $NativeOpt @("--adesh-njit")        1410000.0 $Runs
}

Run-Suite "DEBUG"   (Join-Path $RepoRoot "target\debug\adesh.exe")

Write-Host "Release and optimized reference runs are intentionally omitted; AGENTS.md reserves them for certification."
