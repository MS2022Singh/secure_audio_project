<# : Windows command part - starts the PowerShell part below. Double-click this file.
@echo off
title Equalizer APO 1.4.2 - configuration test
powershell -NoProfile -ExecutionPolicy Bypass -Command "Invoke-Expression ([System.IO.File]::ReadAllText('%~f0'))"
echo.
pause
exit /b
#>

# ============================================================================================
#  Equalizer APO 1.4.2 configuration test (independent of Diviora)
#
#  Runs Equalizer APO's own engine (Benchmark.exe, installed with Equalizer APO) on test tones
#  with the configuration saved in the Equalizer APO Configuration Editor, then removes each
#  line in turn to find out whether that line changes the sound in Equalizer APO, and how much.
#
#  * Nothing is sent anywhere. Everything stays on this PC.
#  * config.txt is changed temporarily for the test and restored exactly afterwards.
#  * The report contains command names, filter types and measured dB changes only:
#    every number from the configuration is replaced by #.
# ============================================================================================

$ErrorActionPreference = 'Stop'
$report = New-Object System.Collections.Generic.List[string]
function Say([string]$t) { Write-Host $t; $report.Add($t) }
function Mask([string]$t) { return ($t -replace '[0-9]+([.,][0-9]+)?', '#') }

# ---------------------------------------------------------------- find Equalizer APO
$reg = Get-ItemProperty 'HKLM:\SOFTWARE\EqualizerAPO' -ErrorAction SilentlyContinue
if (-not $reg -or -not $reg.ConfigPath) { Write-Host 'Equalizer APO is not installed on this PC.' -ForegroundColor Red; return }
$install = $reg.InstallPath
if (-not $install) { $install = Join-Path $env:ProgramFiles 'EqualizerAPO' }
$bench = Join-Path $install 'Benchmark.exe'
if (-not (Test-Path $bench)) { Write-Host "Benchmark.exe not found in $install" -ForegroundColor Red; return }
$cfgFile = Join-Path $reg.ConfigPath 'config.txt'
if (-not (Test-Path $cfgFile)) { Write-Host "No config.txt in $($reg.ConfigPath). Save your configuration in the Configuration Editor first." -ForegroundColor Red; return }

$original = [System.IO.File]::ReadAllBytes($cfgFile)
try { [System.IO.File]::WriteAllBytes($cfgFile, $original) }
catch { Write-Host 'Windows does not allow changing config.txt. Right-click this file and choose "Run as administrator".' -ForegroundColor Red; return }

$reader = New-Object System.IO.StreamReader($cfgFile, $true)
$text = $reader.ReadToEnd(); $enc = $reader.CurrentEncoding; $reader.Close()
$lines = $text -split "`r?`n"

$work = Join-Path $env:TEMP ('eqapo_test_' + [guid]::NewGuid().ToString('N').Substring(0, 8))
New-Item -ItemType Directory -Path $work | Out-Null
[System.IO.File]::WriteAllBytes((Join-Path $work 'config_backup.txt'), $original)

Write-Host ''
Write-Host 'Testing... (a few minutes). Do not play sound on this PC and do not close this window.' -ForegroundColor Yellow

try {
    # ------------------------------------------------------------ test tones (stereo, 48 kHz)
    # Each tone 0.15 s, first on Left only, then on Right only.
    $sr = 48000
    $freqs = @(30, 60, 100, 200, 500, 1000, 2000, 4000, 8000, 12000, 16000)
    $seg = [int]($sr * 0.15)
    $frames = $freqs.Count * 2 * $seg
    $inWav = Join-Path $work 'tones.wav'
    $fs = [System.IO.File]::Create($inWav)
    $bw = New-Object System.IO.BinaryWriter($fs)
    $bw.Write([byte[]][char[]]'RIFF'); $bw.Write([int](36 + $frames * 8)); $bw.Write([byte[]][char[]]'WAVE')
    $bw.Write([byte[]][char[]]'fmt '); $bw.Write([int]16); $bw.Write([int16]3); $bw.Write([int16]2)
    $bw.Write([int]$sr); $bw.Write([int]($sr * 8)); $bw.Write([int16]8); $bw.Write([int16]32)
    $bw.Write([byte[]][char[]]'data'); $bw.Write([int]($frames * 8))
    $zero = [single]0
    for ($side = 0; $side -lt 2; $side++) {
        foreach ($f in $freqs) {
            $w = 2.0 * [Math]::PI * $f / $sr
            for ($n = 0; $n -lt $seg; $n++) {
                $v = [single](0.1 * [Math]::Sin($w * $n))
                if ($side -eq 0) { $bw.Write($v); $bw.Write($zero) } else { $bw.Write($zero); $bw.Write($v) }
            }
        }
    }
    $bw.Close(); $fs.Close()

    # ------------------------------------------------------------ helpers
    function Run-Bench([string]$cfgText, [string]$outWav, [bool]$verbose) {
        [System.IO.File]::WriteAllText($cfgFile, $cfgText, $enc)
        if (Test-Path $outWav) { Remove-Item $outWav }
        $argLine = '-i "{0}" -o "{1}" --nopause' -f $inWav, $outWav
        if ($verbose) { $argLine = $argLine + ' -v' }
        $null = Start-Process -FilePath $bench -ArgumentList $argLine -NoNewWindow -Wait -PassThru `
            -RedirectStandardOutput (Join-Path $work 'stdout.txt') -RedirectStandardError (Join-Path $work 'stderr.txt')
        if (-not (Test-Path $outWav)) { throw ('Equalizer APO did not produce output. Its messages: ' + (Get-Content (Join-Path $work 'stderr.txt') -Raw)) }
    }

    function Read-Wav([string]$path) {
        $b = [System.IO.File]::ReadAllBytes($path)
        $pos = 12; $fmt = 0; $ch = 0; $bits = 0; $data = -1; $len = 0
        while ($pos + 8 -le $b.Length) {
            $id = [System.Text.Encoding]::ASCII.GetString($b, $pos, 4)
            $sz = [BitConverter]::ToInt32($b, $pos + 4)
            if ($id -eq 'fmt ') {
                $fmt = [BitConverter]::ToUInt16($b, $pos + 8); $ch = [BitConverter]::ToUInt16($b, $pos + 10)
                $bits = [BitConverter]::ToUInt16($b, $pos + 22)
                if ($fmt -eq 65534) { $fmt = [BitConverter]::ToUInt16($b, $pos + 32) }
            }
            elseif ($id -eq 'data') { $data = $pos + 8; $len = [Math]::Min($sz, $b.Length - $data); break }
            $pos = $pos + 8 + $sz + ($sz % 2)
        }
        if ($data -lt 0 -or $ch -lt 1) { throw "Cannot read $path" }
        $step = [int]($bits / 8); $n = [int][Math]::Floor($len / $step)
        if ($fmt -eq 3 -and $bits -eq 32) {
            $f = New-Object 'single[]' $n
            [System.Buffer]::BlockCopy($b, $data, $f, 0, $n * 4)
            return , @($ch, $f)
        }
        $s = New-Object 'double[]' $n
        for ($i = 0; $i -lt $n; $i++) {
            $o = $data + $i * $step
            if ($fmt -eq 3 -and $bits -eq 32) { $s[$i] = [BitConverter]::ToSingle($b, $o) }
            elseif ($fmt -eq 3 -and $bits -eq 64) { $s[$i] = [BitConverter]::ToDouble($b, $o) }
            elseif ($bits -eq 16) { $s[$i] = [BitConverter]::ToInt16($b, $o) / 32768.0 }
            elseif ($bits -eq 24) { $s[$i] = (([int]$b[$o] -shl 8) -bor ([int]$b[$o + 1] -shl 16) -bor ([int]$b[$o + 2] -shl 24)) / 2147483648.0 }
            else { $s[$i] = [BitConverter]::ToInt32($b, $o) / 2147483648.0 }
        }
        return , @($ch, $s)
    }

    # Gain in dB for every tone: paths L->L, L->R, R->R, R->L.
    function Response($wav) {
        $ch = $wav[0]; $s = $wav[1]
        $ref = 0.1 / [Math]::Sqrt(2)
        $skip = [int]($sr * 0.04)
        $res = @{}
        for ($side = 0; $side -lt 2; $side++) {
            for ($k = 0; $k -lt $freqs.Count; $k++) {
                $start = ($side * $freqs.Count + $k) * $seg
                $e0 = 0.0; $e1 = 0.0; $cnt = 0
                for ($fr = $start + $skip; $fr -lt $start + $seg; $fr++) {
                    $i = $fr * $ch
                    if ($i + 1 -ge $s.Length) { break }
                    $e0 += $s[$i] * $s[$i]; $e1 += $s[$i + 1] * $s[$i + 1]; $cnt++
                }
                $cnt = [Math]::Max($cnt, 1)
                $d0 = 20 * [Math]::Log10([Math]::Max([Math]::Sqrt($e0 / $cnt), 1e-9) / $ref)
                $d1 = 20 * [Math]::Log10([Math]::Max([Math]::Sqrt($e1 / $cnt), 1e-9) / $ref)
                if ($side -eq 0) { $res["LL$k"] = $d0; $res["LR$k"] = $d1 } else { $res["RR$k"] = $d1; $res["RL$k"] = $d0 }
            }
        }
        return $res
    }

    function MaxDiff($a, $b) {
        $sa = $a[1]; $sb = $b[1]; $m = 0.0
        $n = [Math]::Min($sa.Length, $sb.Length)
        for ($i = 0; $i -lt $n; $i++) { $d = [Math]::Abs($sa[$i] - $sb[$i]); if ($d -gt $m) { $m = $d } }
        return $m
    }

    function Describe([string]$line) {
        $t = $line.Trim()
        $parts = $t -split ':', 2
        $cmd = $parts[0].Trim()
        $rest = ''
        if ($parts.Count -gt 1) { $rest = $parts[1] }
        $d = $cmd
        if ($cmd -match '^Filter') {
            if ($rest -match '^\s*(?:ON|OFF)?\s*([A-Za-z]+)') { $d = "$d type $($matches[1].ToUpper())" }
            if ($rest -match 'Channels\s*=') { $d = "$d, with Channels=" }
            if ($rest -match '\bk\s*Hz') { $d = "$d, kHz" }
        }
        elseif ($cmd -eq 'Delay') { if ($rest -match '=') { $d = "$d per channel" } }
        elseif ($cmd -eq 'Channel' -or $cmd -eq 'Copy') { $d = "$d`:" + $rest }
        return (Mask $d)
    }

    function Fmt([double]$v) { if ($v -lt -90) { return ' silent' }; return ('{0,7:+0.0;-0.0; 0.0}' -f $v) }

    # ------------------------------------------------------------ 1. the whole configuration
    $logFile = Join-Path $env:TEMP 'EqualizerAPO.log'
    if (Test-Path $logFile) { Remove-Item $logFile -ErrorAction SilentlyContinue }
    $fullWav = Join-Path $work 'full.wav'
    Run-Bench $text $fullWav $true
    $messages = @()
    foreach ($f in @((Join-Path $work 'stderr.txt'), (Join-Path $work 'stdout.txt'), $logFile)) {
        if (Test-Path $f) { $messages += Get-Content $f }
    }
    $full = Read-Wav $fullWav
    $fullResp = Response $full

    # Same run again: Equalizer APO must give identical output (otherwise the line test is not valid).
    $againWav = Join-Path $work 'again.wav'
    Run-Bench $text $againWav $false
    $noise = MaxDiff $full (Read-Wav $againWav)
    $threshold = [Math]::Max(1e-6, $noise * 10)

    Say '=================================================================================='
    Say ' Equalizer APO 1.4.2 - how it processes this configuration'
    Say (' Tested: ' + (Get-Date -Format 'yyyy-MM-dd HH:mm') + '   Configuration values are hidden (#).')
    Say '=================================================================================='
    Say ''
    Say '1) Effect of the whole configuration on test tones (dB; L->R = how much Left leaks into Right)'
    Say ('   Hz     ' + (($freqs | ForEach-Object { '{0,7}' -f $_ }) -join ''))
    foreach ($p in @(@('LL', 'L->L'), @('RR', 'R->R'), @('LR', 'L->R'), @('RL', 'R->L'))) {
        $row = ''
        for ($k = 0; $k -lt $freqs.Count; $k++) { $row += Fmt $fullResp["$($p[0])$k"] }
        Say ('   ' + $p[1] + '   ' + $row)
    }
    Say ''

    # ------------------------------------------------------------ 2. every line removed in turn
    Say '2) Every line, removed one at a time: does it change the sound in Equalizer APO?'
    $noEffect = New-Object System.Collections.Generic.List[string]
    for ($i = 0; $i -lt $lines.Count; $i++) {
        $l = $lines[$i].Trim()
        if ($l -eq '' -or $l.StartsWith('#')) { continue }
        $variant = $lines.Clone()
        $variant[$i] = '# ' + $lines[$i]
        $vWav = Join-Path $work 'variant.wav'
        Run-Bench ($variant -join "`r`n") $vWav $false
        $v = Read-Wav $vWav
        $md = MaxDiff $full $v
        $label = ('   Line {0,-4} {1}' -f ($i + 1), (Describe $l))
        if ($label.Length -gt 62) { $label = $label.Substring(0, 62) }
        $label = $label.PadRight(63)
        if ($md -le $threshold) {
            Say ($label + 'NO EFFECT')
            $noEffect.Add(('line {0} ({1})' -f ($i + 1), (Describe $l)))
        }
        else {
            $vr = Response $v
            $best = 0.0; $where = ''
            foreach ($p in @('LL', 'RR', 'LR', 'RL')) {
                for ($k = 0; $k -lt $freqs.Count; $k++) {
                    $d = $fullResp["$p$k"] - $vr["$p$k"]
                    if ([Math]::Abs($d) -gt [Math]::Abs($best)) { $best = $d; $where = '{0} Hz {1}->{2}' -f $freqs[$k], $p[0], $p[1] }
                }
            }
            if ([Math]::Abs($best) -gt 90) { Say ($label + ('CHANGES SOUND, switches {0} on/off' -f $where)) }
            elseif ([Math]::Abs($best) -lt 0.05) { Say ($label + 'CHANGES SOUND (tiny at the test tones)') }
            else { Say ($label + ('CHANGES SOUND, largest {0} dB at {1}' -f (Fmt $best).Trim(), $where)) }
        }
    }
    Say ''
    Say '3) Lines Equalizer APO does not use (removing them changes nothing):'
    if ($noEffect.Count -eq 0) { Say '   none' } else { foreach ($x in $noEffect) { Say "   $x" } }
    Say ''
    Say "4) Equalizer APO's own messages about problems (numbers hidden):"
    $bad = $messages | Where-Object { $_ -match '(?i)error|invalid|unknown|warn|ignor|not supported|failed' } | Select-Object -Unique -First 60
    if (-not $bad) { Say '   none' } else { foreach ($m in $bad) { Say ('   ' + (Mask $m.Trim())) } }
    Say ''
    Say ("   (Repeat-run difference: {0:E1}; lines below that count as no effect.)" -f $noise)
}
catch {
    Say ''
    Say ('TEST STOPPED: ' + (Mask $_.Exception.Message))
}
finally {
    # Restore the configuration exactly and remove the test files.
    [System.IO.File]::WriteAllBytes($cfgFile, $original)
    $ok = [Convert]::ToBase64String([System.IO.File]::ReadAllBytes($cfgFile)) -eq [Convert]::ToBase64String($original)
    Remove-Item -Recurse -Force $work -ErrorAction SilentlyContinue
    if ($ok) { Write-Host ''; Write-Host 'Your config.txt has been restored exactly.' -ForegroundColor Green }
    else { Write-Host 'WARNING: could not verify config.txt. Re-save your configuration in the Configuration Editor.' -ForegroundColor Red }
}

$desk = [Environment]::GetFolderPath('Desktop')
if (-not $desk) { $desk = $env:USERPROFILE }
if (-not (Test-Path $desk)) { New-Item -ItemType Directory -Force $desk | Out-Null }
$out = Join-Path $desk 'EqualizerAPO_Test_Report.txt'
[System.IO.File]::WriteAllLines($out, $report)
Write-Host ''
Write-Host "Report saved on the Desktop: $out" -ForegroundColor Green
Start-Process notepad.exe -ArgumentList "`"$out`""
