# M3b hardware test plan

Run on Windows with the Apex Pro TKL (2022), USB `1038:1628`, and firmware `1.19.7`. Use the
reviewed M3b build. Exit SteelSeries GG from the tray and close all SteelSeries processes. Keep
them closed through the final dump. Leave the active profile and onboard settings as they are.
Record the OLED image and lighting before the test so you can recognize both after restore.

1. **Back up all five slots.** Run `mdapex dump --out <before-folder>`, then
   `mdapex verify-backup <before-folder>`. Use a fresh folder and keep the complete backup.
   Proceed once all five slots pass and the dump reports firmware `1.19.7`.
2. **Show the test pattern.** Run `mdapex live --write oled-test`. Compare the OLED with the
   ASCII preview. Look for the one-pixel border, the filled block in the upper-left, the
   right-pointing arrow above the centre line, and the one-pixel vertical bar at x=8. A match
   supports the stored-image packing (row-major, MSB first, 1 = lit). Record whether the image
   stays visible for 10 seconds or goes away sooner. A `90` reply confirms the keyboard still
   responds. Use the OLED itself to judge whether the feature write took effect.
3. **Try the other bit order if needed.** If the result is missing or differs from the preview,
   run `mdapex live --write oled-test --lsb-first`. If only this version matches, direct writes
   use LSB first. If neither matches, record what appeared for each run, including any mirroring,
   flipping, shifts, inverted pixels, or timeouts. The direct frame packing is still unresolved.
4. **Restore the OLED.** Run `mdapex live --write oled-restore` while the test pattern is visible.
   If it timed out, send the working pattern again and restore it promptly. Look for the
   original profile image and record the CLI reply. `1F 00 82` matches the GG capture. A reply
   with no visible change leaves restoration unconfirmed if the profile image was already back.
5. **Light one key.** Run `mdapex live --write rgb-key A FF0000`, or choose a colour that contrasts
   with the onboard lighting. Check that A takes the selected colour, observe what happens to
   the other keys, and record whether the colour holds for 10 seconds. A different key or colour
   points to an addressing or channel-order mismatch. No visible change leaves the effect
   unconfirmed, even if the keyboard answers `90`.
6. **Clear direct RGB.** Run `mdapex live --write rgb-clear` with the direct colour still visible.
   Reapply the single-key colour first if it expired. Check for the original onboard lighting
   and record any raw reply or timeout. If the lighting visibly returns to normal, `41` worked
   even if no matching input report arrived. If the colour had already expired and could not be
   restored for this step, the effect of `41` is still unconfirmed.
7. **Replug.** Unplug the keyboard and plug it back in with GG still closed. Check that it
   starts with the original profile image and lighting. Record any direct effect that survives.
8. **Compare all five slots.** Run `mdapex dump --out <after-folder>` into a separate fresh
   folder, then `mdapex verify-backup <after-folder>`. In PowerShell, substitute the two backup
   folder paths and compare the raw slot files.

   ```powershell
   $before = 'C:\path\to\before-folder'
   $after = 'C:\path\to\after-folder'
   foreach ($slot in 0..4) {
       $file = "slot$slot.bin"
       fc.exe /b (Join-Path $before $file) (Join-Path $after $file)
       Write-Host "$file comparison exit code $LASTEXITCODE"
   }
   ```

   Require exit code `0` for every slot. Exit `1` means a byte differs. Exit `2` means the
   comparison failed. Keep both backups and record the affected slots if any comparison fails.

M3b passes when one OLED packing matches the preview, `1F 82` visibly restores the profile image,
the selected key takes the requested colour, `41` visibly restores onboard lighting, and all five
slot images are byte-identical after replug. If a command reports that it may have been sent,
record the message and observe the device before retrying. If the keyboard becomes unresponsive,
replug and proceed to the final dump if it responds again. Keep dumps and captures local.
