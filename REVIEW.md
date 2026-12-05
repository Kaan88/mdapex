# Review of the reverse-engineering work (Apex Pro TKL 2022, 1038:1628)

Reviewed: `PROTOCOL.md`, `tools/decode_saves.py`, `tools/capture_all.ps1`, both captures, the five
reassembled blobs, and the four descriptor files. Everything below was re-derived from the
descriptors and re-checked against the pcaps with tshark and a throwaway script; nothing was sent
to the keyboard.

## Verdict

The core is right and solid: transport, report ID 0, the flash-file write sequence, the profile
struct's total size, the CRC, and the actuation table all check out against the captures. There
are **three factual errors**, **one dangerous omission**, several ✅ marks that claim more than
the capture shows, and the tooling threw away the device's replies, which is why `0x90` stayed a
mystery although the answer is in both the descriptor and the capture.

## Errors found

| # | Claim in PROTOCOL.md | What is true | Evidence |
|---|---|---|---|
| E1 | `button_mappings[86]`, `button_meta_mappings[86]` | **100 entries each** (`(length (device-key-idx-to-hid))` = 100: 70 analog slots + 24 mechanical + 6 OLED-navigation keys). 91 of them are user-mappable (`num-keys`). With 86 the struct would be 12180 bytes, which contradicts the note's own CRC offset of 12320. | Table in `apex_pro_tkl_2022.txt` lines 10-20; offsets below |
| E2 | `90` = "? (sent after saves)" | **Firmware version read.** Out `90 00`, reply on the interrupt IN endpoint `90 00 "1.19.7"`. | `fw_version` struct in `base_apex_2022_wired.txt`; batch2 frames 93/95 |
| E3 | "GG also sends `06 12 ...` (31 bytes) to interface 3" of the keyboard | That traffic goes to **USB device address 5, a different device** (report ID 6, `wValue=0x0206`, `wIndex=3`). The keyboard (address 4) has no such traffic in either capture. | `usb.device_address==5` in both pcaps |
| E4 | "A's mapping is at blob offset 226" | A's mapping **entry** starts at **225** (`function` = 0x51); 226 is `key_codes[0]`, the byte that changed. Harmless here, but an off-by-one waiting to happen in code. | 80 + 29*5 = 225 |
| E5 | "Profile save sequence matches `write_onboard_profile_device_schema_8`" | That API is only `02` -> 25 x `03` -> `B1`. `B2` (load_profile), `34` (set_profile_volatile, from `post_deploy_onboard`) and `90` (fw_version) are three separate APIs GG happened to call afterwards. | Descriptor |

## Dangerous omission (read this before writing any code)

**The byte after `02` / `03` / `83` is a flash filesystem id, and the next one is a file id.**
The notes call the pair "`01 <fs>`" and treat `01` as a constant. The `fw_update` struct in the
descriptor uses `fs_id = 0x01, fs_file = 0x02`. So the same filesystem that holds the profiles
(`01 80`..`01 84`) also holds a firmware file at `01 02`. `02 01 02` is, in all likelihood,
"erase the firmware image", and `03 01 02 ...` "write into it". Nothing in the notes warns about
this. The file id must be a closed type in code (only `0x80..=0x84` constructible), never a `u8`.

Other things that write flash or could do damage, none of them mentioned in the notes:

- `75 <region>` (write_region_id): the descriptor says it writes flash on every call.
- `02 01 <file>` erases the slot **before** the new data is written. For about 0.5 s the slot is
  empty; a failure in that window leaves it empty or half-written. GG does not read back.
- `fw_update` (`SSE` / `SSFWFIZZ` transport) and PID `0x1629`: never open, never send.
- `36` / `37` / `3C` (live mappings, macro data, meta mask): not flash by themselves, but they are
  what a `34 00` + save would persist; untested.

## Claim-by-claim check

### Transport
- **Report ID 0: correct.** `wValue` is `0x0300` / `0x0200` (low byte 0) and the data stage is
  exactly 644 / 64 bytes, i.e. no ID byte on the wire. The descriptor's 645 / 65 are the host API
  sizes including the leading zero, which is also what hidapi on Windows wants.
- **Feature 644 / output 64 on interface 1: correct** (`wIndex=1`).
- **Usage page 0xFFC0 on interface 1: not in the capture.** The capture started after
  enumeration, so there is no report descriptor in it. The usage page is from the GG descriptor,
  the interface number from `wIndex`; that the two are the same collection is an inference
  (a safe one, but it is 📄, not ✅).
- **`SET_REPORT wValue=0x0200`, 64 bytes, is an OUTPUT report: correct.** Report type 2 = Output.
  It goes over the control pipe because interface 1 evidently has no interrupt OUT endpoint;
  a normal `hid_write` produces exactly this on Windows.
- **Does `read-chunk HIDIO` mean a reply must be read? Yes, and more than that:** in the capture
  **every** output report is answered by a 64-byte input report on interrupt IN `0x82`, also the
  ones the descriptor declares as plain `chunk HIDIO` writes (`34`). Replies seen:

  | Sent | Reply | Delay |
  |---|---|---|
  | `02 01 81` | `02 00 ...` | **~130 ms** (flash erase) |
  | `B1 01` | `B1 00 01 01` | ~26 ms |
  | `B2 01` | `B2 00 01` | ~19 ms |
  | `34 00` | `34 00` | ~2 ms |
  | `90 00` | `90 00 31 2E 31 39 2E 37` ("1.19.7") | ~1 ms |

  Byte 1 is a status (0 = ok; the descriptor compares against `0x40` as an error marker for
  `90`). A client that does not drain these replies will read a stale one for its next query.
  The meaning of the trailing `01 01` after `B1` is unknown (index + "valid"?).
- The notes say input reports use `wValue=0x0200`. They do not: replies arrive on the interrupt
  IN endpoint, not through GET_REPORT.
- **Feature writes get no reply.** No GET_REPORT appears anywhere in either capture. So the 25
  data chunks are unacknowledged; `B1` is the only check GG makes.
- **HIDCONFIG is host-side: correct.** `(write-chunk HIDCONFIG 12 [...])` is three u32 for the
  Engine's own HID layer (ms between commands, file access mode, USB timeout) and
  `{"hidconfig": []}` resets them. No USB traffic corresponds to it. What it tells us is
  pacing: 13 ms between feature reports during profile I/O (the capture shows ~16 ms), a
  5000 ms timeout for the erase, 10 ms otherwise.

### Command table
- Classification of each command as feature or output matches the descriptor for every row.
- `38 61 <n> <layer> ...`: ✅ only for **layer 0** (two reports, `38 61 44 00`). Layer 2 is 📄.
- `B2 <idx>` "0-4": only index 1 was ever seen. Slots 0, 2, 3, 4 are 📄.
- `83`: the notes give the request but not the reply. From the read-chunk specifier `(3 500 0)`
  and the analogous `B6` / `B7` reads ("header + error byte"), the reply is most likely
  `[id=0] 83 <err> <500 data>` fetched with GET_REPORT(feature). Unverified; see open questions.
- Missing from the table although in the descriptor: `35 <hid>` meta key, `36 <layer> <n>
  (hid,func,codes[4])xn` live mappings (layers 0/1/2), `37 <off:u16> <len:u16> <data>` macro
  data, `3C <32-byte mask>` meta-mapped keys, `B6` / `B7` reads of those, `F5` read region,
  `75` write region (flash), and the event interface (`sync-interface 0xffc1 0x0001 4`) with
  event ids `02` profile switched, `03` macro recorded, `0D` release mode, `0F` actuation
  changed on the keyboard, `11` rapid tap toggled.
- The remap capture contains **no live mapping command**: GG persisted remaps only by rewriting
  the whole slot. So `36` is entirely unobserved.

### Actuation
- `(hid, h, l)` order on the wire: correct (struct `single_key_hall_threshold`).
- The alist entries are `(l h)`: correct. Level 10 = `(18 21)`, 18 = `(42 47)`, 20 = `(52 57)`;
  capture shows A as `04 39 34` (h=57, l=52) for 2.0 and `04 15 12` (h=21, l=18) for 1.0, all
  other keys `2F 2A` (47/42) = 1.8. The same pairs sit in the saved blobs at 1113 / 1183.
- "level n = n x 0.1 mm": consistent with the three points observed against GG's UI; the other
  37 are 📄. Quirks to carry into code: level 1 is `(l=5,h=5)` and level 2 is `(l=4,h=5)`
  (not monotonic); there is a legacy pair `(l=46,h=50)` that also means 18; and
  `actuation-replacements` rewrites `(l=62,h=57)` to `(l=52,h=57)` on import. Use the table
  both ways, never a formula.
- 68 analog keys / 70 slots / 24 mechanical: correct. Unused slots hold `(0,0)`.

### Profile struct
Offsets computed from the descriptor (schema 8), all confirmed consistent with the blobs:

| Offset | Size | Field |
|---|---|---|
| 0 | 4 | schema (= 3) |
| 4 | 24 | name ("zoo") |
| 28 | 48 | lighting_profile (1+3+4+1+3+32+1+3) |
| 76 | 4 | meta_key_phys_hid (= 0xF0) |
| 80 | 500 | button_mappings[100] x 5 |
| 580 | 500 | button_meta_mappings[100] x 5 |
| 1080 | 4 | device_profile_schema (= 8) |
| 1084 | 70 | sensitivity_h |
| 1154 | 70 | sensitivity_l |
| 1224 | 12 | zone_levels[3] (= 4,4,4) |
| 1236 | 70 | zone_key_subscriptions |
| 1306 | 70+70+70+70 | second-actuation h, l, release_mode, adaptive_dist_10 |
| 1586 | 4 | protection_dur_ms (= 500) |
| 1590 | 70 | protection_dist_10 (= 20) |
| 1660 | 350 | ma_mappings[70] x 5 |
| 2010 | 640 | oled |
| 2650 | 51 | rapid_tap (10 x 5 + enable) |
| 2701 | 3 | padding |
| 2704 | 9600 | macro_events |
| 12304 | 16 | guid |
| 12320 | 4 | crc |

- Total 12324, CRC at 12320: **correct**, and it only works out with 100 mappings (E1).
- Extra confirmation the notes do not have: the values at 1080, 1224, 1586, 1590, the rapid-tap
  default pair `04 07` at 2650, and the six OLED-key mappings `61 CD/B5/B6/E2/E9/EA` at the end
  of `button_mappings` are all exactly where the struct says and hold the descriptor's defaults.
- **The OLED question is answerable from the captures already.** Rendering blob bytes
  2010..2650 as 40 rows of 16 bytes, MSB = leftmost pixel, 1 = lit, gives a clean picture (a logo
  and the word "zoo"). So for the stored image: row-major, MSB first. `1F 81` uses the same
  `oled_display_data`, so it is very likely identical, but that one is still 📄.
- The macro area is **not empty** in this profile (78 non-zero bytes). Any writer must carry it
  through untouched.

### CRC
Correct as described. Recomputed for all five blobs with poly `0x04C11DB7`, init `0xFFFFFFFF`,
little-endian 32-bit words, no reflection, no final xor: all five match the stored value. The
tail 12324..12500 is `0xFF` in all five. One addition: the `size` field of the last chunk is
still 500, so GG writes 12500 bytes into the file, not 12324. Copy that exactly.

### Firmware
The keyboard reports **1.19.7**; the descriptor says `fw_version_supported "1.19.5"`. Either the
decrypted descriptors are older than the installed GG or GG simply lags. Schema 8 applies from
1.19.0 and the blobs do carry schema 8, so nothing is contradicted, but record which GG version
the descriptors came from.

## ✅ marks that should be 📄 (or split)

- "Transport ✅": the usage page is not captured.
- "`38 61` ... ✅": layer 2 not captured.
- "`B2` 0-4 ✅", "`02 01 <fs>` slot `0x80+idx` ✅": only slot 1.
- "Onboard profile ✅" over the whole struct: two fields were diffed. (After this review the
  layout as a whole is well supported: total size, CRC position and seven further fields agree.
  But lighting, release mode, rapid tap, second actuation and the meta layer were never changed
  in a capture.)
- "Actuation ✅": three levels of forty.

## Process mistakes

1. **The decoder filters on host-to-device control transfers only** (`direction==0 &&
   bRequest==9`), so the device's replies on `0x82` were never looked at. E2 and the whole
   request/reply model were sitting in the pcap.
2. **`decode_saves.py` mislabels the header.** It reads `d[1:3]` as "total" (it is fs id + file
   id) and gets chunk size and offset right only because the indices happen to be correct. It
   does not group by file id, so two slots saved in one session would be merged into one blob,
   and it crashes if the first `03` seen is not at offset 0.
3. **No "before" blob.** The first save in the baseline already contains A->B. A diff against
   the unmodified profile was never possible; the A->A restore is the nearest thing.
4. **No start-up capture.** Starting the capture before GG launches would have recorded GG
   reading all five slots (`83` request and reply framing, ground-truth blobs for every slot,
   `F2`, `F5`, `90`). That one capture answers most open questions at zero risk.
5. **No descriptors in the capture.** Re-plugging the keyboard during a capture records the
   configuration and HID report descriptors, which settles interface numbers, endpoints, the
   0xFFC0 / 0xFFC1 collections and report sizes.
6. **Traffic was attributed by interface number without checking the device address** (E3).
7. **`capture_all.ps1` stops USBPcapCMD with `Stop-Process -Force`**, which can truncate the
   last packets, and it captures every hub with `-A` (the baseline is 20 MB, almost all of it
   another device). Filter to the keyboard's hub and stop cleanly.
8. **The CRC was documented but the tool does not check it.** It should, on every blob.
9. **One change per capture is good; one setting family is not enough.** Nothing was captured
   for release mode, rapid tap, dual actuation, meta layer, OLED, lighting or profile switching
   to another slot.

## Risk summary

| Risk | Severity | Mitigation |
|---|---|---|
| Erase/write with a file id other than `0x80..=0x84` (firmware lives at `01 02`) | Bricking | Closed enum; no public API takes a raw id |
| `fw_update`, PID `0x1629` | Bricking | Not implemented; open refuses the bootloader PID |
| Slot erased, then write fails | Lost profile (recoverable from backup or GG) | Back up all five slots first; read back and compare; retry from backup |
| Writing a struct for the wrong schema after a firmware update | Corrupt profile | Refuse unless fw is on an allow-list and the slot read back has schema 3 / device schema 8 |
| Dropping macro data, GUID, reserved bytes | Silent data loss | Edit the raw blob in place; never rebuild from fields |
| GG or SteelSeries Engine running at the same time | Interleaved commands, stale replies | Detect the process; refuse to write |
| Unread replies | Wrong answers to later reads | Every output report is a request/reply call |
| Flash wear from frequent saves or `75` | Slow damage | Live commands for tweaking; explicit save; never send `75` |
| Stale descriptors (fw 1.19.7 vs 1.19.5) | Unknown | Start-up capture of the current GG as ground truth |
