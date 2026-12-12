# M3b hardware test plan

Use the reviewed M3b build on Windows with **exactly one** Apex Pro TKL (2022), USB `1038:1628`,
running firmware `1.19.7`. Disconnect any other matching keyboard before starting. `mdapex`
refuses to open if it finds more than one matching configuration interface. Keep the same
physical keyboard connected throughout, including for the replug and every dump.

Close SteelSeries GG from the tray, Engine, Prism, all other SteelSeries processes, and any
other program that may have the keyboard open, including other `mdapex` sessions and the
`listen` example. Keep them closed through the final dump. Leave onboard settings and the
active profile as they are. Record the original OLED image and lighting.

## Stop conditions

**STOP all experimental writes** if any condition below occurs. The matching restore, where
permitted, is a single recovery attempt. After any stop, finish with a replug and read-only dump
and compare all five slots against the baseline. Keep the logs and both sets of slot files.

| Condition | Recovery |
|---|---|
| Post-write `90` fails, returns a different firmware version, or the keyboard becomes unresponsive | Go straight to replug and read-only dump and comparison. Skip both restore commands. |
| The OLED result is missing or falls outside the two outcomes in steps 2–3 | If `90` passed and a wrong image is still visible, try `oled-restore` once. If the original image is already back, go straight to replug and dump. |
| A key shows the wrong colour, a different key changes, or lighting otherwise behaves unexpectedly | If `90` passed and lighting is still altered, try `rgb-clear` once. If the original lighting is already back, go straight to replug and dump. |
| A restore returns an unexpected result or fails to restore the visible state | Go straight to replug and read-only dump and comparison. Skip retries. Handle a `41` reply timeout as described in step 7. |
| Any slot differs or a follow-up backup or comparison fails | Skip both restores and all further writes. If this is the mid-test check, replug and make a separate read-only dump and comparison. Preserve all backups, including a mismatched final dump. |

## Steps

1. **Back up all five slots.** Run `mdapex dump --out <before-folder>`, then
   `mdapex verify-backup <before-folder>`. Use a fresh folder. Begin writes once all five slots
   pass and the dump reports firmware `1.19.7`.
2. **Send the OLED test pattern.** Run `mdapex live --write oled-test`. Require a successful
   post-write `90`, then compare the screen with the ASCII preview. A full match establishes
   MSB-first packing. The only expected alternative is a pattern reversed within each 8-pixel
   group. Its top and bottom borders stay intact, the side borders move from x=0 and x=127 to
   x=7 and x=120, and the bar moves from x=8 to x=15. Record which appears and whether it stays
   visible for 10 seconds or returns to the profile image sooner. Save any raw input printed
   around the `90` exchange. An absent image, inversion, or different distortion triggers STOP.
3. **Confirm LSB-first packing if indicated.** Only if step 2 showed the expected per-byte
   reversal, run `mdapex live --write oled-test --lsb-first`. Require a successful `90` and an
   exact match to the preview. Record duration and raw input. A mismatch triggers STOP.
4. **Restore the OLED.** Run `mdapex live --write oled-restore` with the pattern visible. Expect
   `1F 00 82` and the original profile image. If a correctly displayed pattern expired, you may
   reapply the working packing once, check its `90`, and restore promptly. If you cannot observe
   the transition from the test pattern back to the profile image, stop before RGB and perform
   the read-only replug check.
5. **Compare all five slots before RGB.** Run `mdapex dump --out <after-oled-folder>` into a fresh
   folder, then `mdapex verify-backup <after-oled-folder>`. Compare all five slot files with the
   baseline as shown below. Proceed to RGB only if every comparison returns `0`.
6. **Light one key.** Run `mdapex live --write rgb-key A FF0000`, or choose a colour that contrasts
   with the onboard lighting. Require a successful `90` and check that A takes the requested
   colour. Check that other keys continue their original lighting. Record whether the direct
   colour holds for more than 10 seconds before sending `41`. Save the raw input around `90`.
   If the result is unexpected, STOP.
7. **Clear direct RGB.** Run `mdapex live --write rgb-clear` with the direct colour still visible.
   Expect reply `41 00` and a visible return to onboard lighting. Record the raw reply or
   timeout, and inspect the lighting before any retry. If `41` is silent and `40` could have
   expired on its own, a visible return is inconclusive. If lighting fails to return or the
   transition could not be observed, stop and treat the clear as unconfirmed.
8. **Replug and compare again.** Unplug and reconnect the same keyboard with other programs
   still closed. Confirm the original image and lighting. Run `mdapex dump --out <after-replug-folder>`
   into a fresh folder, then `mdapex verify-backup <after-replug-folder>`. Compare all five raw
   slots against the baseline again, including when the procedure stopped early.

## Compare the slot files

In PowerShell, set `$before` to the baseline folder and `$after` to the fresh OLED or replug dump.

```powershell
$before = 'C:\path\to\before-folder'
$after = 'C:\path\to\comparison-folder'
foreach ($slot in 0..4) {
    $file = "slot$slot.bin"
    fc.exe /b (Join-Path $before $file) (Join-Path $after $file)
    Write-Host "$file comparison exit code $LASTEXITCODE"
}
```

Require exit code `0` for every slot. Exit `1` means a byte differs. Exit `2` means the
comparison failed. M3b passes when the correct OLED packing is identified, OLED restore and RGB
clear are both visible, the selected key takes its requested colour, and every slot is
byte-identical in both the OLED and replug checks. Keep dumps, captures, and observations local.

## Result (2026-12-13)

**Passed** on firmware `1.19.7` with one keyboard and all SteelSeries processes closed. The
baseline dump and `verify-backup` passed.

- `1F 81` matched the default MSB-first preview exactly and stayed visible for more than 10
  seconds until restored. The post-write `90` succeeded with no stray input. The operator used
  the default packing for the entire test. `1F 82` replied `1F 00 82` (the next five bytes printed were zero) and brought
  back the profile image. The post-OLED dump matched all five baseline slots byte-for-byte.
- `40 01 04 FF 00 00` with zero padding lit A red for more than 10 seconds until cleared. Other
  keys kept onboard lighting. The post-write `90` succeeded with no reply from `40` or stray
  input. `41` replied `41 00` with zero padding and returned A to onboard lighting.
- OLED and lighting were normal after replug. The final dump matched all five baseline slots
  byte-for-byte and passed `verify-backup`.
