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

1. Run `mdapex flash --write identity --slot N` once. Record the freshly verified backup
   folder printed by this invocation. This is the recovery folder for the attempted write.
2. Expect a successful erase reply `02 00`, 25 paced feature SETs with no replies, and
   `B1 00`. Record the two `B1` reply bytes printed by mdapex. GG saw `01 01` for slot 1.
   With a USB capture, check that the outgoing mutating sequence matches the plan and that
   the chunks are at least 15 ms apart.
3. Require a full target read-back match and a successful reread of all five slots. The
   target must still match the intended 12500 bytes, and each of the other four must
   match its fresh backup. Expect the tool to report that the active profile was not
   reloaded. Record whether the keyboard still behaves as it did at baseline.

## Hard STOP and recovery

Stop at the first unexpected result. Keep the full output and both the baseline and the
write invocation's backup. Do not deliberately induce a failure on the keyboard. An explicit
restore is another flash operation and takes a new five-slot snapshot of the current state
first. Use the exact command printed by mdapex, with the verified pre-write backup as its
source. Example for slot 3 in PowerShell:

```powershell
mdapex flash --write restore --slot 3 --from 'C:\path\to\pre-write-backup'
```

| Where it stopped | What to do |
|---|---|
| Before erase | No restore is needed. Stop and resolve the refusal or bad pre-flight result before considering a new run. |
| Erase send or reply, including timeout or nonzero status | The erase may have happened. No chunks should follow. Verify the recovery backup and check the keyboard with a read-only dump. If the target needs recovery, use `mdapex flash --write restore --slot N --from <pre-write-backup>` once, after review. |
| During the chunks | Record the failed byte offset. The target may be only partly written. After read-only checks and review, use `mdapex flash --write restore --slot N --from <pre-write-backup>` once if the target needs recovery. |
| At `B1` | Record status, reply bytes if present, and the failure. After read-only checks and review, use `mdapex flash --write restore --slot N --from <pre-write-backup>` once if the target needs recovery. |
| Target read-back fails or differs | Keep the snapshot and any USB capture. Treat the target as unverified. Use `mdapex flash --write restore --slot N --from <pre-write-backup>` once if read-only checks and review indicate recovery is needed. |
| Another slot differs or cannot be read | Treat this as unexpected cross-slot behavior until explained. Stop all writes and take a read-only dump. The printed command restores only the target. Use it only if the target actually needs recovery. After an independent review, any recovery of a changed slot K must explicitly name K with `mdapex flash --write restore --slot K --from <pre-write-backup>`. |

If restore fails, preserve its diagnostics and the original verified source. Stop flash
operations pending further review. A failed restore may have left the target incomplete.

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
