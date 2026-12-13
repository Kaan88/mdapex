# Apex Pro TKL 2022 (1038:1628) protocol notes

Sources:
- USBPcap captures of GG: `captures/baseline_hub3.pcap` (remaps), `captures/batch2_hub3.pcap` (actuation); time markers in `captures/markers.txt`.
- Flash-save timing and replies checked in `captures/baseline_hub3_clean.pcapng` and `captures/batch2_hub3_clean.pcapng`.
- Decrypted GG device descriptors (golisp), supplied by the user: `reference/edescriptors/`.
  Main files: `apex_pro_tkl_2022.txt`, `base_apex_2022_wired.txt`, `base_apex_2022_tkl_layout_lighting*.txt`.

Status: ✅ = confirmed in a capture or on hardware, 📄 = from the descriptor only.

## Transport ✅
- HID interface with usage page `0xFFC0`, usage `0x0001` (USB **interface 1**). Report ID is **0** for everything.
- The saved startup descriptors for `1038:1628` show `iSerialNumber = 0` and a single endpoint
  on interface 1, interrupt IN `0x82`. The backup's Windows instance path binds to a port.
  The operator must confirm the physical unit when recovering from a path-backed backup.
- Two report types:
  - **Feature** reports, 644 data bytes (645 with ID): `SET_REPORT wValue=0x0300 wIndex=1`.
  - **Output/input** reports ("HIDIO"), 64 data bytes (65 with ID): `wValue=0x0200`.
- The first data byte is the **command**.
- Captured output replies arrive on interrupt IN `0x82` with the command echoed back plus a status byte (the erase reply takes about 130 ms). Live feature writes `38 61` (layer 0), `1F 81`, and `40` produced no reply on hardware.
- Pace flash feature writes about 13–15 ms apart (GG's HIDCONFIG setting, which is host-side and not sent over USB).
- **Shared host path (hidapi 2.6, `windows-native` on Windows 11, previously tested with mdapex):**
  - Output: `write()` gets 65 bytes, report ID `00` then the 64-byte payload. Any failed or
    short output closes its handle. hidapi 2.6.7's `send_output_report` uses the feature buffer
    and is excluded.
  - Input (the reply): `read_timeout` returns **64** bytes with the **command echo at `buf[0]`**; the backend strips the report ID 0 that Windows puts in front.
  - Feature GET: `get_feature_report` with `buf[0] = 0` returns **645**; `buf[0]` stays 0 and the payload is `buf[1..645]`.
  - Reads (`90`, `F2`, `F5`, 125 × `83`) worked with GG, Engine and Prism running: no stale or stray input reports were seen. GG only talks to the keyboard at start-up and when saving.
- **Exclusive flash host path (verified on firmware 1.19.7 on 2026-12-13):**
  - Opens interface 1 with zero sharing and requires HID caps of 65 input, 65 output and
    645 feature bytes, including report ID `00`. Output and input use overlapped Windows
    `WriteFile` and `ReadFile` and require a 65-byte completion, including the report ID.
    Features use overlapped `IOCTL_HID_SET_FEATURE` and `IOCTL_HID_GET_FEATURE`. Each must
    complete with 644 bytes transferred, the payload count excluding the report ID. GET must
    leave ID `00` in the 645-byte buffer. A deadline cancels the operation and waits for completion.
  - On 2026-12-13 the exclusive dry run observed `IOCTL_HID_SET_FEATURE` complete with 644
    bytes for the first `83` read request. The previous host count check stopped the dry run
    before its first feature GET and before any erase.
  - The `info` checkpoint confirmed GG's framing on interface 1: 64-byte control
    SET_REPORT outputs (`bRequest = 9`, `wValue = 0x0200`, `wIndex = 1`) and 64-byte
    replies on interrupt IN `0x82`. The exclusive dry run confirmed 125 feature SET/GET
    pairs with 644-byte replies starting `83 00`. The `info` and identity write captures
    showed no interrupt OUT.
  - The named lock excludes all mdapex configuration sessions, including readers. Every
    mutating send also checks SteelSeries with a 500 ms result deadline. Close all other HID
    clients before the hardware checkpoint.
- The `06 12 …` traffic seen once a second is a **different USB device** (address 5), not the keyboard.
- ⚠️ In `02/03/83 <fs_id> <file_id>`, the bytes are a flash filesystem id and a file id. **fs 01 / file 02 is probably the firmware image** (see the descriptor's `fw_update`). Only ever use file ids `0x80–0x84` (profile slots).

## Commands
| Cmd | Type | Payload | Meaning | |
|---|---|---|---|---|
| `02 01 <file>` | output → interrupt IN | reply `02 00` + zeros in 130–132 ms | erase profile file `0x80+idx` in filesystem `01` | ✅ GG capture and M4 hardware test |
| `03 01 <file> F4 01 <off:u32 LE> <data>` | feature SET | 500 image bytes, then zero padding to 644 bytes. No reply. | write a profile-file chunk in filesystem `01` | ✅ GG capture and M4 hardware test |
| `83 01 <file> <size:u16> <off:u32>` | feature SET, then feature GET | reply (644-byte feature report) `83 <status=00> <size bytes>` | read flash file chunk. GG reads all 5 slots at start-up, 25 × 500 bytes each, SET and GET ~15 ms apart; `mdapex dump` does the same and gets back exactly GG's bytes | ✅ capture + hardware |
| `F5 00` | output→input | reply `F5 00 <region>` | read region id (= 1 on this unit) | ✅ |
| `B1 <idx>` | output → interrupt IN | `B1 00 01 01` observed for slot 1. Bytes 2 and 3 are recorded without interpretation. | validate profile by slot index `00..04` | ✅ GG capture and M4 hardware test |
| `B2 <idx>` | output | reply `B2 00 <idx?>` (`B2 01` → `B2 00 01`, ~19 ms) | **load / activate** onboard profile `idx` (0–4); loading the active slot drops live changes | ✅ |
| `34 <volatile>` | output | 0 or 1; reply `34 00` (~2 ms) | set profile volatile flag (0 after saving to a slot). `34 01` only in the descriptor (`post_deploy_onboard` for a non-slot deploy), never captured | ✅ `34 00` |
| `90 00` | output→input | | firmware version (reply: `90 00 "1.19.7"`) | ✅ |
| `75 …` | output | | region write: **writes flash on every call, never send** | 📄 |
| `38 61 <n=0x44> <layer> (hid,h,l)×n` | feature, no reply | layer 0 = main, 2 = second actuation | **live actuation thresholds**, always all 68 analog keys in ascending HID order (the descriptor's key count is a constant) | ✅ layer 0 |
| `38 62 <n> (hid,mode)×n` | feature | mode ∈ {0,2,3,4} | release mode (rapid trigger) | 📄 |
| `38 65 <n> (hid,sens)×n` | feature | | rapid-trigger sensitivity | 📄 |
| `38 66 <en>` | output | | rapid tap (SOCD) enable | 📄 |
| `38 67 <n> (i,hid1,hid2,mode\|0x80 if both,0,0)×n` | output | | rapid tap pairs | 📄 |
| `38 83 00 <640 bytes>` | feature | | set the OLED image stored in the profile | 📄 |
| `1F 81 <640 bytes>` | feature | 2 zero bytes after the frame, no reply | **OLED direct write**, uses stored-profile image packing | ✅ hardware (M3b) |
| `1F 82` | output | reply `1F 00 82` (status **before** the sub-command echo) | OLED: stop direct write, back to the profile image; GG sends it at start-up | ✅ capture and mdapex hardware test |
| `40 <n> (hid,r,g,b)×n` | feature | distinct LED keys, zero padded, no reply | **per-key RGB direct write**, omitted keys kept onboard lighting in the one-key test | ✅ hardware (M3b, `n=1`) |
| `41` | output | zero padded, reply `41 00` | clear direct RGB (back to onboard lighting) | ✅ hardware (M3b) |
| `F2 00` | output→input | reply `F2 00 01` | read layout ID (= 1) | ✅ |

GG start-up sequence (✅, `startup` capture): `90`, `F5`, `90`, `F2`, `F5`, 5 × 25 `83` reads, then `1F 82`, `B2 01`, `34 00`, `90`.

Captured GG save of slot 1 (✅, file `0x81`). Output SET_REPORT payloads are 64 bytes and feature
SET_REPORT payloads are 644 bytes. Output replies arrive on interrupt IN endpoint `0x82`.

1. `02 01 81` → `02 00` + zeros, about 131 ms later (four captures, 130–132 ms).
2. About 14 ms after the erase reply, GG starts sending 25 ×
   `03 01 81 F4 01 <offset u32 LE> <500 bytes>`. Offsets run from 0 to 12000 in 500-byte
   steps. The chunks arrive about 15–18 ms apart and have no replies.
3. About 16 ms after the last chunk, GG sends `B1 01` → `B1 00 01 01` + zeros about 26 ms
   later. `B1` takes index `01`, while `02` and `03` take file `81`.
4. GG separately sends `B2 01` → `B2 00 01`, then `34 00`, then `90`.

The M4 writer sends the first three steps through the flash gate. It allows up to 5 s for
`02 00`, requires status `00` for both output replies, and prints the two uninterpreted
bytes from `B1`. Afterward it reads the target and then all five slots with `83`. The M4
CLI sequence ends with verification and leaves any reload to a separate operator command.
During verification, an `83` GET response with a different opcode or interrupt input
during read-back or the final 50 ms quiet check stops the session.
Erase and `B1` replies lack a slot or attempt identifier. If either exchange is ambiguous,
including timeout or nonzero status, mdapex stops automatic mutation. A report deadline,
competing client or uncertain delivery after erase also stops it. Erase requires at least
1 s without input on the configuration interface, or 2 s for explicit recovery. Queued or
unrelated input during a flash exchange is a failure. Retrying an unambiguous failure requires
all four peer images to verify again. Automatic recovery uses the last verified target bytes.
The library edit API can perform `B2` and `34 00` after verification, when the caller supplies
a current active-slot assertion for the written slot.

Reply framing: every reply seen is `<command> <status> <payload>` (`B1 00 01 01`, `B2 00 01`,
`F5 00 01`, `1F 00 82`). What the payload byte means differs per command; do not assume.

## Identity rewrite on hardware (M4, 2026-12-13) ✅

On firmware `1.19.7`, mdapex `0b91db6` rewrote active slot 1 on its first attempt. After
1.09 s of configuration-interface quiet, `02 01 81` returned `02 00` in 131.8 ms (GG about
131 ms). All 25 `03` chunks arrived in offset order, 24.5–31.5 ms apart, with no replies.
`B1 01` returned `B1 00 01 01` in 26.6 ms, with the same bytes 2 and 3 as GG. The CLI
sent neither `B2` nor `34`. The 12500-byte target matched on read-back, all five slots
verified on the subsequent sweep, and the post-replug dump matched the baseline byte for
byte. See the [hardware result](docs/m4-test-plan.md#result-2026-12-13).

## Events (usage page 0xFFC1, interface 4) ✅
64-byte input reports, which arrive without any enabling command. Every open handle gets a copy,
so mdapex can listen while GG runs (`cargo run -p mdapex-device --example listen`, read-only).
Seen while settings were changed from the OLED menu:
- `0F <h> <l> f0 ff ff ff ff fd ff 03 …`: actuation changed to the level whose `(l h)` pair is in
  the table below. The values seen are exact table pairs, from 1.0 mm (`15 12`) down to 0.1 mm (`05 05`), so this is the
  **setting**, not a live key depth.
- `0D <mode> f0 ff …` followed by `0D <n>`: rapid trigger toggled from the OLED menu (the user confirmed it). Seen
  as `0D 02` + `0D 04` and `0D 00` + `0D 03`.
- `07 01`: seen once, around leaving the menu. Meaning unknown.
- No reports while a key was pressed on the OLED screen: **the keyboard does not stream key depth**.
- GG's own `90` reply also appeared on the `0xFFC0` handle, so replies are shared too. This is why
  stray-reply handling matters.
- **GG writes OLED-menu changes to flash by itself.** About 20 s after the menu changes, the `0xFFC0`
  handle showed `02` → `B1 00 01 01` → `B2 00 01` → `34` → `90`, a full slot save. Slot 1
  then held the new actuation values. A tool that is open while GG runs can see its profile
  change under it.

## Actuation ✅
- Each key is a `(hid, h, l)` triple. The level is `n × 0.1 mm`, n = 1…40, looked up from the `(l h)` pair table in
  `apex_pro_tkl_2022.txt` (`hall-thresholds-to-actuation-alist`).
  - Seen: 1.0 mm = `h=21 l=18`, 1.8 mm = `h=47 l=42`, 2.0 mm = `h=57 l=52`.
- 68 (`0x44`) analog keys. The firmware has 70 analog key slots and 24 mechanical ones.
- Live (`38 61`): the 68 keys are the non-zero HIDs of firmware indices 0..70, **sorted ascending**
  (`04 05 … 39 64 87 … 8B E0 … E7 F0`), each `(hid, h, l)`; then zero padding to 644 bytes.
  `mdapex` rebuilds batch2 frames 25 and 121 byte for byte from the profiles saved right after them.

## Onboard profile (flash file `0x80+idx`, schema 8 on fw ≥ 1.19.0) ✅
Layout from `profile_fs_device_schema_8`, all fields unaligned:
```
u32 schema
u8  name[24]
lighting_profile  (lock-key brightness/colour/hids, meta-key colour/mask, dimmer …, 48 B)
keyboard:
  u32 meta_key_phys_hid
  profile_key_mapping button_mappings[100]       // {u8 function; u8 key_codes[4]}
  profile_key_mapping button_meta_mappings[100]
  device_profile (schema 8):
    u32 schema; u8 sensitivity_h[70]; u8 sensitivity_l[70]; u32 zone_levels[3]; u8 zone_key_subscriptions[70]
    multi_actuation_v2 { h[70], l[70], release_mode[70], adaptive_dist_10[70], u32 protection_dur_ms,
                         protection_dist_10[70], profile_key_mapping ma_mappings[70] }
    u8 oled[640]; rapid_tap { pair[10] (5 B each), u8 enable }; u8 padding[3]
  u8 macro_events[9600]
u8 guid[16]
u32 crc        // stm32-crc over everything above
```
- Key index → HID usage: `device-key-idx-to-hid` table in `apex_pro_tkl_2022.txt`. The firmware key order is
  `` ` 1 2 3 … ``, and index 29 is A.
- Remapping: `function=0x51` means "send these HID codes". A's mapping entry is at blob offset 225 (function byte `51`); key_codes[0] is at 226 (✅ `04`→`05`→`06`).
- **CRC** ✅: STM32 hardware CRC-32 (poly `0x04C11DB7`, init `0xFFFFFFFF`, 32-bit LE words, no reflection/xorout),
  stored LE right after the struct (blob offset 12320). The rest of the last chunk is padded with `0xFF`.

## OLED
128×40 pixels, 1 bit per pixel = 640 bytes. Both the image stored in a profile (blob 2010..2650) and the `1F 81` direct image use **row-major packing, 16 bytes per row, MSB = leftmost pixel, 1 = lit** ✅.
GIFs are sent as frames at up to 10 FPS.
`mdapex-proto::oled` packs and unpacks this format (`Frame`) and converts grey or RGBA images to it (fit to 128×40, threshold or Floyd–Steinberg dither). The direct commands are available in `mdapex-proto::command`. The CLI defaults to stored-image packing and can send each byte's bits in reverse order with `--lsb-first`. `38 83` stays in `mdapex-proto::pending` and is refused by the transport because it may write flash.

## Volatile OLED and RGB on hardware (M3b, `mdapex live`, 2026-12-13) ✅

Firmware `1.19.7`, one matching keyboard, all SteelSeries processes closed.

- `1F 81` showed the correctly oriented MSB-first test pattern. It stayed visible for more than
  10 seconds until restored. The feature write produced no reply of its own, and the read-only
  `90 00` liveness check succeeded. The test used the default bit order.
- `1F 82` returned `1F 00 82` (the next five bytes printed were zero; the rest of the report was not logged) and restored the profile image.
- `40 01 04 FF 00 00` with zero padding lit A red. The other keys kept their onboard lighting.
  A stayed red for more than 10 seconds until cleared. The feature write produced no reply of
  its own, and the liveness check succeeded.
- `41` returned `41 00` with zero padding and restored onboard lighting. The CLI checks the
  status byte. A timeout reports that the command may have been sent and advises checking the
  lighting before any retry.
- OLED and lighting were normal after replug. The mid-test and final dumps matched the
  baseline byte-for-byte across all five slots.

The CLI logs full unmatched input around the `90` check and the `41` exchange. After the matching
reply, diagnostics get up to 50 ms. A trailing read failure is printed separately from the reply.
See the [test plan and result](docs/m3b-test-plan.md).

## Volatile commands on hardware (M3, `mdapex live`, 2026-12-06) ✅
GG fully quit. Each step was followed by a dump of all five slots, and every dump was
byte-identical to the slots before the test:
- `34 00` → `34 00`.
- `B2 01` (slot 1 active) → `B2 00 01`.
- `38 61` with A at 2.0 mm (frame 25), 1.0 mm (frame 121), then 3.6 mm: no reply. `90` still
  answers 100 ms later. At 3.6 mm, A needed a much deeper press than its neighbours (checked by
  hand). **So `38 61` takes effect at once, without `34 01`.**
- `B2 01` again → A back at its stored 1.8 mm (checked by hand).
- After an unplug and replug: firmware 1.19.7, all slots identical. Nothing persisted.
- Not tested: `34 01` (never captured; `mdapex` refuses to send it), `B2` to a slot other than
  the active one, and the second-actuation layer (`38 61 … 02`).

## Still to verify on hardware
- mdapex flash writes to slots other than the tested active slot 1 and recovery of an
  interrupted slot remain unverified on hardware.
- Real slots padded with `FF` after the profile (bytes 12324..12500): the flash writer refuses
  any other padding. The golden test `all_slots_parse_and_reimage_identically` checks it.
- Profile names of 24 characters (no NUL left): the setters cap names at 23 until seen.
- Maximum key count accepted by `40`. M3b verified a single key.
