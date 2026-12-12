# M4 hardware test plan

M4 is the first mdapex flash write. The code has been tested with a mock keyboard and recording
sinks. Run this procedure on hardware only after an independent review of the branch.

## Preconditions

- Connect exactly one Apex Pro TKL (2022), USB `1038:1628`, with firmware `1.19.7`.
- Exit GG from its tray menu and check Task Manager for any remaining SteelSeries process,
  including Engine, Prism and Sonar. Close other mdapex instances and anything else that has
  the keyboard's configuration interface open.
- Use a stable USB connection and leave the keyboard untouched during each command.
- Choose the slot you care about least. Use its zero-based index `N` (0–4). Record whether
  it is currently active so you can observe any change to the active profile.
- Keep the backup folders private and retain the original baseline and every later snapshot.
  Use new, separate folder names for every dump.

## Required pre-erase STOP gate

Use the candidate build for every step. Keep GG and all other HID clients closed. In a separate
PowerShell window, list capture interfaces, then start a fresh capture on the USBPcap interface
for the keyboard. The operator must select the correct root hub. Save captures outside the
repository and stop each capture cleanly with Ctrl+C.

```powershell
$tshark = 'C:\Program Files\Wireshark\tshark.exe'
& $tshark -D
$usbpcap = Read-Host 'USBPcap interface number from the list'
$capture = Read-Host 'Absolute path for a new .pcapng capture outside the repository'
& $tshark -i $usbpcap -w $capture
```

1. Capture `mdapex info` using the generic hidapi path. Require `90`, `F2` and `F5` on the
   keyboard's interface 1 as control SET_REPORT (`bRequest = 0x09`, `wValue = 0x0200`,
   `wIndex = 1`). Each must carry exactly **64 USB payload bytes**, starting with the opcode.
   The replies must be 64 bytes on interrupt IN `0x82`. The Windows WriteFile buffers are
   65 bytes including report ID `00`. The GG captures show control SET_REPORT, and the
   repository review infers that interface 1 lacks interrupt OUT. Accept the captured control
   form for this gate. If interrupt OUT appears, stop and collect the configuration descriptor
   on a replug for review before accepting a different transfer path.
2. Run `mdapex dump --out <baseline-folder>` and `mdapex verify-backup <baseline-folder>`.
   Record firmware, layout, region and unit ID. Require all five 12500-byte images to verify.
   The manifest records a USB serial if available, otherwise the Windows configuration
   interface instance path. Keep the same connection and Windows instance when using a
   path-backed backup.
3. Capture `mdapex flash identity --slot N` through the **exclusive flash transport**.
   Expect read-only traffic consisting of `90`, the `F2`/`F5` metadata queries, and exactly
   125 `83` feature SET/GET pairs (25 per slot). Require **645 bytes per Windows feature buffer**
   including report ID `00`, corresponding to **644 USB payload bytes** on interface 1.
   USBPcap shows the USB payload. Feature SET_REPORT uses `wValue = 0x0300`, and the reads
   return the `83` echo, status and the 500-byte chunks. Require no erase, write, validation
   or volatile reports. Run `mdapex verify-backup <dry-run-folder>`, compare all five complete
   images with the baseline, and confirm that `identity-preview.txt` records slot N and the
   dry-run folder.
4. Check the dry-run plan. The file byte is `0x80 + N`. `B1` takes the slot index N.
   Require one `02 01 <file>` output, 25 `03 01 <file> F4 01 <offset u32 LE>` feature writes
   (0, 500, …, 12000), and one `B1 <index>` output. Each chunk carries 500 image bytes and
   135 zero padding bytes. Outputs are 64 payload bytes and feature reports 644 payload
   bytes, each with one additional Windows report ID byte.
5. Re-run the previously verified volatile pair on the same build with
   `mdapex live --write oled-test` and `mdapex live --write oled-restore`. Confirm the visible
   test pattern appears and the profile image returns. The feature write itself produces
   no reply, the follow-up `90` must answer successfully, and restore must return `1F 00 82`.
   Take a fresh read-only dump and compare all five slot files byte for byte with the baseline.

**STOP before any erase** if any capture, reply, visible behavior, or five-slot comparison
differs. Save the evidence for review. Proceed to the identity write only after all checks pass.

## Identity write

1. Run `mdapex flash --write identity --slot N --baseline <dry-run-folder>` once. All five
   fresh images must match the dry-run backup byte for byte. Keep the fresh backup path
   and exact recovery command that the tool prints and flushes before erase.
2. Expect a successful erase reply `02 00`, 25 paced feature SETs with no replies, and
   `B1 00`. Record the two `B1` reply bytes printed by mdapex. GG saw `01 01` for slot 1.
   With a USB capture, check that the outgoing mutating sequence matches the plan and that
   the chunks are at least 15 ms apart. Expect at least 1 s of configuration-interface
   quiet before the first erase.
3. Require a full target read-back match and a successful reread of all five slots. The
   target must still match the intended 12500 bytes, and each of the other four must
   match its fresh backup. Expect the tool to report that the active profile was not
   reloaded. Record whether the keyboard still behaves as it did at baseline.

## Hard STOP and recovery

Keep the full output, the dry-run baseline and the write invocation's backup. Leave all other
HID clients closed. Do not induce failures on hardware. If an attempt fails with a known-unsent
chunk or a target read-back failure after a successful `B1`, the tool can retry from erase
twice, then try the last verified backup up to twice. Every additional erase requires four
exact peer matches and another quiet observation. Let the command report its outcome before
taking any further action.

| Failure | What happens |
|---|---|
| Before the first erase | The tool reports the refusal. Resolve the gate, baseline or quiet-period issue before a new run. |
| Erase send or reply fails, times out, or has nonzero status | The erase may have happened. The tool skips the chunks and stops automatic mutation. |
| A chunk send fails | The tool reports the byte offset. An uncertain delivery stops automatic mutation. A known-unsent refusal can trigger a verified retry. |
| `B1` fails, times out, or has nonzero status | Automatic mutation stops. Record the reply bytes when present. |
| Target read-back differs after `B1 00` | The tool still checks all five slots. It can retry only if all four peers verify. |
| Any peer differs or cannot be read | The tool reports every peer failure and retains earlier diagnostics. It stops all writes. Review with read-only checks. |
| A report deadline, ambiguous delivery, unexpected input, sharing failure or SteelSeries detection after erase | The tool ends automatic mutation and closes the exclusive handle after settling any pending I/O. Use read-only checks before considering explicit recovery. |
| Automatic restore verifies | The tool returns a failed identity result, reports recovery, and leaves the session read-only. |
| Automatic restore fails or an outcome is ambiguous | The tool stops and prints the exact explicit restore command. The target may be incomplete. |
| Process is killed, USB is unplugged, output stops mid-write, or the configuration interface is missing | Treat the outcome as ambiguous. Preserve the command printed before erase. Stop any further writes until the original process and its configuration session are gone and the device is identified again. Cancellation settlement and close may still wait in the Windows driver. |

For operator-directed recovery after an ambiguous outcome:

1. With GG and every other client closed, reconnect the same physical keyboard and run
   `mdapex info`. Require the expected configuration interface and matching firmware, layout,
   and region. Stop if the device is missing, in bootloader mode, or a different keyboard.
2. Verify the original source with `mdapex verify-backup <pre-write-backup>`. If a read-only dump
   completes, compare **all five** files byte for byte. If they already match, stop and skip
   recovery. Any non-target difference blocks recovery. If the target prevents a full dump,
   the recovery gate compares the four peers and records the target read error.
3. After review, run the exact command printed for the failed operation. The gate re-identifies
   the device, verifies the serial or instance path and four peer images against the pinned
   backup, and skips erase if the target already matches too. Otherwise it requires at least
   2 s without input before erase and verifies all five slots afterward. Example for slot 3
   in PowerShell:

```powershell
mdapex flash --write restore --slot 3 --from 'C:\path\to\pre-write-backup'
```

Keep flash operations stopped if recovery refuses or fails. Preserve the output and verified source.

## Replug and final five-slot compare

After a clean run, or once a reviewed recovery has completed, unplug and replug the keyboard.
Keep GG closed. Record that the configuration interface and normal keyboard input return.
Run `mdapex dump --out <post-replug-folder>` and
`mdapex verify-backup <post-replug-folder>`. Compare each entire slot file with the original
baseline, not just its name, CRC or parsed fields. For example, in PowerShell with
`$baseline` and `$postReplug` set to the two absolute folder paths:

```powershell
foreach ($index in 0..4) {
    $slotFile = "slot$index.bin"
    fc.exe /b (Join-Path $baseline $slotFile) (Join-Path $postReplug $slotFile)
    if ($LASTEXITCODE -ne 0) { throw "Slot $index failed byte-for-byte comparison" }
}
```

Record the result for each of the five slots, the slot chosen, its active state, the `B1`
bytes and any change in keyboard behavior. M4 passes only if the identity write verifies and
all five slots match the baseline after replug.
