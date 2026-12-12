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

Keep the full output, the baseline and the write invocation's backup. Let mdapex finish its
bounded recovery before taking any further action. Once an erase may have happened, a failed
attempt can restart from erase with the same image, for up to three write attempts in total.
If all fail, mdapex can make up to two automatic restore attempts using the original verified
backup of the target. The write lock and SteelSeries checks apply to every attempt. When
the command exits, review its result before any further write. Do not induce a failure on the
keyboard.

If automatic restore fails, take read-only diagnostics and verify the specified pre-write
backup. The printed command is the explicit fallback. It backs up the current state, then
allows up to two attempts to restore the selected slot from that verified source. Example for
slot 3 in PowerShell:

```powershell
mdapex flash --write restore --slot 3 --from 'C:\path\to\pre-write-backup'
```

| Where it failed | Automatic behavior and operator check |
|---|---|
| Before the first erase | mdapex reports the refusal and exits before mutation. Resolve the pre-flight issue before considering a new run. |
| Erase send or reply, including timeout or nonzero status | The tool records that erase may have happened and skips chunks for that attempt. The next allowed attempt starts with `02`. |
| During the chunks | The tool records the failed byte offset. The next allowed attempt starts from erase and rewrites the whole image. |
| At `B1` | The tool records the failure and the reply bytes when available. The next allowed attempt starts from erase. |
| Target read-back fails or differs | The tool reports that the target did not verify. The next allowed attempt starts from erase. |
| Another slot differs or cannot be read | The tool reports which slot failed the comparison after target read-back and stops without another erase. Take a read-only dump and investigate cross-slot behavior before authorizing any more writes. |
| SteelSeries stays open or the process check fails during recovery | The send boundary refuses the retry or restore report. Record the failed recovery, exit SteelSeries or resolve the process check, and verify the original backup before using the explicit fallback. |
| Automatic restore verifies | The tool reports that the original bytes were restored and verified, returns a failed identity result, and leaves the session read-only. Record the recovery. |
| Automatic restore fails | The tool reports that the slot may be incomplete, stops writes, and prints the exact recovery command. Preserve the diagnostics. Consider the explicit fallback only after review. |

If the explicit fallback also fails, preserve its output and the original verified source.
Keep flash operations stopped pending further review.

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
