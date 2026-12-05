# Runs elevated. Captures every USBPcap root hub into captures\<name>_hubN.pcap until stop.flag appears.
param([string]$Name = "session")
$root = Split-Path $PSScriptRoot -Parent
$out = Join-Path $root "captures"
New-Item -ItemType Directory -Force $out | Out-Null
$flag = Join-Path $out "stop.flag"
Remove-Item $flag -ErrorAction SilentlyContinue
$exe = "C:\Program Files\USBPcap\USBPcapCMD.exe"
$procs = @()
for ($i = 1; $i -le 10; $i++) {
    $dev = "\\.\USBPcap$i"
    $file = Join-Path $out ("{0}_hub{1}.pcap" -f $Name, $i)
    try {
        $p = Start-Process $exe -ArgumentList "-d", $dev, "-A", "--inject-descriptors", "-o", "`"$file`"" -WindowStyle Hidden -PassThru -ErrorAction Stop
        $procs += $p
    } catch {}
}
Set-Content (Join-Path $out "capture.running") (Get-Date -Format o)
while (-not (Test-Path $flag)) { Start-Sleep -Milliseconds 300 }
$procs | ForEach-Object { try { Stop-Process -Id $_.Id -Force -ErrorAction Stop } catch {} }
Remove-Item (Join-Path $out "capture.running"), $flag -ErrorAction SilentlyContinue
