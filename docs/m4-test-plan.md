# M4 hardware test plan

M4 is the first mdapex flash write. The code has been tested with a mock keyboard and recording
sinks, and the [hardware run passed on 2026-12-13](#result-2026-12-13). Run this procedure on
hardware only after an independent review of the branch.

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

Use the candidate build for every step. Keep GG and all other HID clients closed. Save captures
outside the repository and stop each capture cleanly with Ctrl+C. List interfaces with
`tshark -D`. Use USBPcapCMD's device list to locate the root hub for `1038:1628`, or make a short
read-only replug capture on each candidate USBPcap interface until this descriptor filter matches.
Record that interface, the bus and the assigned device address.

```powershell
$tshark = 'C:\Program Files\Wireshark\tshark.exe'
& $tshark -D
$usbpcap = Read-Host 'USBPcap interface number from the list'
$capture = Read-Host 'Absolute path for a new .pcapng capture outside the repository'
& $tshark -i $usbpcap -w $capture
# Stop with Ctrl+C after reconnect, then identify the device in the saved capture.
& $tshark -r $capture -2 -Y 'usb.idVendor == 0x1038 && usb.idProduct == 0x1628' -T fields -e frame.number -e usb.bus_id -e usb.device_address
```

Start separate captures on that USBPcap interface for `info`, the exclusive dry run, and the
identity write. Use the bus and device address for that connection in each filter. If the
device re-enumerates, confirm its new address by descriptor before analyzing the capture.

```powershell
$bus = Read-Host 'Keyboard USB bus from the capture'
$device = Read-Host 'Keyboard USB device address from the capture'
$kbd = "usb.bus_id == $bus && usb.device_address == $device"
$output = "$kbd && ((usb.setup.bRequest == 0x09 && usb.setup.wValue == 0x0200 && usb.setup.wIndex == 1 && usb.setup.wLength == 64) || (usbhid.setup.bRequest == 0x09 && usbhid.setup.wValue == 0x0200 && usbhid.setup.wIndex == 1 && usbhid.setup.wLength == 64))"
$featureSet = "$kbd && ((usb.setup.bRequest == 0x09 && usb.setup.wValue == 0x0300 && usb.setup.wIndex == 1 && usb.setup.wLength == 644) || (usbhid.setup.bRequest == 0x09 && usbhid.setup.wValue == 0x0300 && usbhid.setup.wIndex == 1 && usbhid.setup.wLength == 644))"
$featureGet = "$kbd && ((usb.setup.bRequest == 0x01 && usb.setup.wValue == 0x0300 && usb.setup.wIndex == 1 && usb.setup.wLength == 644) || (usbhid.setup.bRequest == 0x01 && usbhid.setup.wValue == 0x0300 && usbhid.setup.wIndex == 1 && usbhid.setup.wLength == 644))"
$featureData = "$kbd && usb.transfer_type == 0x02 && usb.request_in && usb.data_len == 644"
$input82 = "$kbd && usb.transfer_type == 0x01 && usb.endpoint_address == 0x82 && usb.data_len == 64"
$interruptOut = "$kbd && usb.transfer_type == 0x01 && usb.endpoint_address.direction == 0"
foreach ($filter in @($output, $featureSet, $featureGet, $featureData, $input82, $interruptOut)) {
    & $tshark -r $capture -2 -Y $filter -T fields -e frame.number -e usb.request_in -e usb.response_in -e usb.setup.wLength -e usbhid.setup.wLength -e usb.data_len
}
# Inspect the complete traffic and the opcode at the start of each HID payload.
& $tshark -r $capture -2 -Y $kbd -V -x
```

Use `usb.setup.wLength` or `usbhid.setup.wLength` for the HID payload length, depending on how
Wireshark dissected the setup. USBPcap can show 72 bytes for an output SET or 652 for a feature
SET when the 8-byte setup is included. Feature GET has an 8-byte request setup and a separate
644-byte response. Two-pass analysis (`-2`) populates the forward link `usb.response_in`.
Match each GET request and response with `usb.response_in` and `usb.request_in`. The interrupt
OUT filter must return no packets.

1. Capture `mdapex info` using the generic hidapi path. Require `90`, `F2` and `F5` on the
   keyboard's interface 1 as control SET_REPORT (`bRequest = 0x09`, `wValue = 0x0200`,
   `wIndex = 1`). Each must carry exactly **64 USB payload bytes**, starting with the opcode.
   The replies must be 64 bytes on interrupt IN `0x82`. The Windows WriteFile buffers are
   65 bytes including report ID `00`. The GG captures show control SET_REPORT, and the
   configuration interface has only interrupt IN `0x82`. An interrupt OUT transfer is a STOP
   condition. Preserve the capture and its descriptor evidence for review.
2. Run `mdapex dump --out <baseline-folder>` and `mdapex verify-backup <baseline-folder>`.
   Record firmware, layout, region and unit ID. Require all five 12500-byte images to verify.
   The manifest records a USB serial if available, otherwise the Windows configuration
   interface instance path. For a `path:` unit ID, keep the same Windows host, USB port and
   physical keyboard.
3. Capture `mdapex flash identity --slot N` through the **exclusive flash transport**.
   Expect read-only traffic consisting of `90`, the `F2`/`F5` metadata queries, and exactly
   125 `83` feature SET/GET pairs (25 per slot). Require the same control SET_REPORT and
   `0x82` replies for `90`, `F2` and `F5` as in the `info` capture. Pair each `83` feature
   SET_REPORT (`bRequest = 0x09`, `wValue = 0x0300`) with the next feature GET_REPORT
   (`bRequest = 0x01`, `wValue = 0x0300`) and its linked 644-byte response. The response
   starts with the `83` echo and status, followed by a 500-byte chunk. Both requests use
   interface 1 and `wLength = 644`. The Windows feature buffer is 645 bytes including report
   ID `00`. Require no erase, write, validation or volatile reports. The tool polls for
   unexpected interrupt input before and after each `83` pair and observes a final 50 ms
   quiet period. Any unexpected input or input I/O error stops the dry run.
   Run `mdapex verify-backup <dry-run-folder>`, compare all five complete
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

1. In its own USBPcap capture, run `mdapex flash --write identity --slot N --baseline <dry-run-folder>` once. All five
   fresh images must match the dry-run backup byte for byte. The pre-erase slot rechecks
   also poll for unexpected input and end with the same 50 ms quiet check. Keep the fresh
   backup path and exact recovery command that the tool prints and flushes before erase.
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
| Target read-back differs after `B1 00` | The tool attempts the five-slot sweep and can retry only if all four peers verify. Transport loss ends the sweep. |
| A peer differs or cannot be read | The tool reports the failures it observed and retains earlier diagnostics. Transport loss ends the sweep immediately. Writes stop. Review with read-only checks. |
| Wrong feature reply opcode or unexpected interrupt input during verification | Automatic mutation stops and the session closes. The tool prints the unexpected opcode or raw interrupt packet in hex. |
| A report deadline, ambiguous delivery, unexpected input, sharing failure or SteelSeries detection after erase | The tool ends automatic mutation and closes the exclusive handle after settling any pending I/O. Use read-only checks before considering explicit recovery. |
| Automatic restore verifies | The tool returns a failed identity result, reports recovery, and leaves the session read-only. |
| Automatic restore fails or an outcome is ambiguous | The tool stops and prints the exact explicit restore command. The target may be incomplete. |
| Process is killed, USB is unplugged, output stops mid-write, or the configuration interface is missing | Treat the outcome as ambiguous. Preserve the command printed before erase. Stop any further writes until the original process and its configuration session are gone and the device is identified again. Cancellation settlement and close may still wait in the Windows driver. |

For operator-directed recovery after an ambiguous outcome:

1. With GG and every other client closed, reconnect the same physical keyboard and run
   `mdapex info --from <pre-write-backup>`. Compare the printed recorded and current unit IDs.
   Require the expected configuration interface and matching firmware, layout, and region.
   For a `path:` ID, require the same Windows host, USB port and physical keyboard. A
   replacement keyboard on the same port with identical peer slots can pass the software
   comparison. The operator must confirm the same physical unit. Stop if the device is
   missing, in bootloader mode, or a different keyboard.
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

## Result (2026-12-13)

**Passed** on firmware `1.19.7` with one keyboard, GG closed, and all SteelSeries processes
closed. Slot 1 was the active profile.

### Pre-erase checkpoint

- **Info and baseline.** `90`, `F2` and `F5` used control SET_REPORT (`bRequest = 0x09`,
  `wValue = 0x0200`, `wIndex = 1`, `wLength = 64`). All replies were 64 bytes on interrupt IN
  `0x82`. The capture showed no interrupt OUT. The five-slot baseline passed verification.
- **Exclusive dry run.** Build `315722c` stopped before erase when `IOCTL_HID_SET_FEATURE`
  returned 644 bytes and the transport expected 0. Build `2b93c71` corrected the completion
  count. The rerun on `2b93c71` sent 125 feature SET/GET pairs, 25 per file `0x80` through
  `0x84`. Each SET used `wValue = 0x0300` and `wLength = 644`. Each GET used `bRequest = 0x01`
  and `wValue = 0x0300` and linked to a 644-byte reply starting `83 00`. Outputs were limited
  to `90`, `F2` and `F5`. No `02`, `03` or `B1` was sent. The dry-run backup verified and
  matched the baseline byte for byte. The preview recorded slot 1. Build `0b91db6` added
  explicit refusal of an unexpected feature report ID before erase.
- **OLED check on `2b93c71`.** The test pattern displayed correctly. Restore returned
  `1F 00 82`, and all five slots remained byte-identical to the baseline.

### Identity write and replug

- On build `0b91db6`, the configuration interface was quiet for 1.09 s before the single
  erase of file `0x81`. `02 01 81` returned `02 00` after 131.8 ms (GG about 131 ms).
- All 25 `03 01 81 F4 01 <off>` chunks went out in order, 24.5–31.5 ms apart, with no
  replies. `B1 01` returned `B1 00 01 01` after 26.6 ms. Reply bytes 2 and 3 were `01 01`,
  matching the GG observation. Their meaning remains uninterpreted.
- The first attempt succeeded with zero retries and zero restores. The complete 12500-byte
  target read-back matched, and all five slots verified on the subsequent reread. No `B2`,
  `34` or interrupt OUT was sent.
- After unplugging and reconnecting on the same port, `info` succeeded and the Windows
  instance-path unit ID was unchanged. The keyboard reports `iSerialNumber = 0`. The final
  dump passed verification and all five slots matched the original baseline byte for byte.
