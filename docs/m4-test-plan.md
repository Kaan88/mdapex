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

## Baseline and dry run

1. Run `mdapex info` and record firmware, layout and region.
2. Run `mdapex dump --out <baseline-folder>`, then run
   `mdapex verify-backup <baseline-folder>`. Require all five 12500-byte files to match
   the manifest and parse. Record the absolute baseline folder path.
3. Run `mdapex flash identity --slot N`. Record the printed backup folder and verify it with
   `mdapex verify-backup <dry-run-folder>`. Compare all five files byte for byte with the
   baseline. The plan must name the intended slot and report no flash mutation.
4. Check the plan. For slot N, the file byte is `80 + N` in hex and the `B1` parameter is
   the index N. The plan must show one `02 01 <file>` output, 25 feature chunks
   `03 01 <file> F4 01 <offset u32 LE>` at offsets 0, 500, …, 12000, and one
   `B1 <index>` output. Expect 64-byte output and 644-byte feature payloads, plus the
   leading report ID `00` in the Windows buffers. Each chunk includes 500 image bytes and
   135 zero padding bytes. Stop on any unexpected command, report length, file id, offset,
   padding or baseline difference.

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
| Target read-back fails after `B1 00` | The tool still checks all five slots. It can retry only if all four peers verify. |
| Any peer differs or cannot be read | The tool reports every peer failure and retains earlier diagnostics. It stops all writes. Review with read-only checks. |
| Automatic restore verifies | The tool returns a failed identity result, reports recovery, and leaves the session read-only. |
| Automatic restore fails or an outcome is ambiguous | The tool stops and prints the exact explicit restore command. The target may be incomplete. |
| Process is killed, USB is unplugged, output stops mid-write, or the configuration interface is missing | Treat the outcome as ambiguous. Preserve the command printed before erase. Stop any further writes until the original process and its configuration session are gone and the device is identified again. An output or feature call may wait in the Windows driver without a caller deadline. |

For operator-directed recovery after an ambiguous outcome:

1. With GG and every other client closed, reconnect the same physical keyboard and run
   `mdapex info`. Require the expected configuration interface and matching firmware, layout,
   and region. Stop if the device is missing, in bootloader mode, or a different keyboard.
2. Verify the original source with `mdapex verify-backup <pre-write-backup>`. If a read-only dump
   completes, compare each of the four non-target files byte for byte against that backup. A
   difference blocks recovery. If the target prevents a full dump, the recovery gate still
   reads and compares all four peers before issuing erase and records the target read error.
3. After review, run the exact command printed for the failed operation. The gate re-identifies
   the device, verifies the source manifest and all four current peers, and requires at least
   2 s with no input before erase. It verifies all five slots after restoring. Example for slot
   3 in PowerShell:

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
