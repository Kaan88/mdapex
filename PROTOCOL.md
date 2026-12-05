# Apex Pro TKL 2022 (1038:1628) protocol notes

Sources:
- USBPcap captures of GG: `captures/baseline_hub3.pcap` (remaps), `captures/batch2_hub3.pcap` (actuation); time markers in `captures/markers.txt`.
- Decrypted GG device descriptors (golisp), supplied by the user: `reference/edescriptors/`.
  Main files: `apex_pro_tkl_2022.txt`, `base_apex_2022_wired.txt`, `base_apex_2022_tkl_layout_lighting*.txt`.

Status: ✅ = confirmed in a capture, 📄 = from the descriptor only.

## Transport ✅
- HID interface with usage page `0xFFC0`, usage `0x0001` (USB **interface 1**). Report ID is **0** for everything.
- Two report types:
  - **Feature** reports, 644 data bytes (645 with ID): `SET_REPORT wValue=0x0300 wIndex=1`.
  - **Output/input** reports ("HIDIO"), 64 data bytes (65 with ID): `wValue=0x0200`.
- The first data byte is the **command**.
- Every output report gets a reply on interrupt IN `0x82`: the command echoed back plus a status byte (the erase reply takes about 130 ms). Feature writes get no reply.
- Pace flash feature writes about 13–15 ms apart (GG's HIDCONFIG setting, which is host-side and not sent over USB).
- The `06 12 …` traffic seen once a second is a **different USB device** (address 5), not the keyboard.
- ⚠️ In `02/03/83 <fs_id> <file_id>`, the bytes are a flash filesystem id and a file id. **fs 01 / file 02 is probably the firmware image** (see the descriptor's `fw_update`). Only ever use file ids `0x80–0x84` (profile slots).

## Commands
| Cmd | Type | Payload | Meaning | |
|---|---|---|---|---|
| `02 01 <fs>` | output | | erase flash file `fs` (profile slot `0x80+idx`) | ✅ |
| `03 01 <fs> <size:u16> <off:u32> <data>` | feature | 500-byte chunks | write flash file | ✅ |
| `83 01 <fs> <size:u16> <off:u32>` | feature SET, then feature GET | reply `83 <status=00> <size bytes>` | read flash file chunk (GG reads all 5 slots at start-up) | ✅ |
| `F5 00` | output→input | reply `F5 00 01` | ? (read at start-up) | ✅ seen |
| `B1 <idx>` | output | | validate profile `idx` | ✅ |
| `B2 <idx>` | output | | **load / activate** onboard profile `idx` (0–4) | ✅ |
| `34 <volatile>` | output | 0 or 1 | set profile volatile flag (0 after saving to a slot) | ✅ |
| `90 00` | output→input | | firmware version (reply: `90 00 "1.19.7"`) | ✅ |
| `75 …` | output | | region write: **writes flash on every call, never send** | 📄 |
| `38 61 <n=0x44> <layer> (hid,h,l)×n` | feature | layer 0 = main, 2 = second actuation | **live actuation thresholds** | ✅ |
| `38 62 <n> (hid,mode)×n` | feature | mode ∈ {0,2,3,4} | release mode (rapid trigger) | 📄 |
| `38 65 <n> (hid,sens)×n` | feature | | rapid-trigger sensitivity | 📄 |
| `38 66 <en>` | output | | rapid tap (SOCD) enable | 📄 |
| `38 67 <n> (i,hid1,hid2,mode\|0x80 if both,0,0)×n` | output | | rapid tap pairs | 📄 |
| `38 83 00 <640 bytes>` | feature | | set the OLED image stored in the profile | 📄 |
| `1F 81 <640 bytes>` | feature | | **OLED direct write** (temporary) | 📄 |
| `1F 82` | output | | OLED: stop direct write, back to the profile image | 📄 |
| `40 <n> (hid,r,g,b)×n` | feature | | **per-key RGB direct write** | 📄 |
| `41` | output | | clear direct RGB (back to onboard lighting) | 📄 |
| `F2 00` | output→input | reply `F2 00 01` | read layout ID (= 1) | ✅ |

Profile save sequence (✅). Only `02`→`03`×25→`B1` is the descriptor's `write_onboard_profile_device_schema_8`; `B2`, `34` and `90` are separate calls GG makes afterwards:
`02 01 81` → 25 × `03 01 81 f401 <off>` → `B1 01` → `B2 01` → `34 00` → `90`.

## Actuation ✅
- Each key is a `(hid, h, l)` triple. The level is `n × 0.1 mm`, n = 1…40, looked up from the `(l h)` pair table in
  `apex_pro_tkl_2022.txt` (`hall-thresholds-to-actuation-alist`).
  - Seen: 1.0 mm = `h=21 l=18`, 1.8 mm = `h=47 l=42`, 2.0 mm = `h=57 l=52`.
- 68 (`0x44`) analog keys. The firmware has 70 analog key slots and 24 mechanical ones.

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

## OLED 📄
128×40 pixels, 1 bit per pixel = 640 bytes, 16 bytes per row (bit packing per the `reverse-bytepacking` helpers; check against apex-tux).
GIFs are sent as frames at up to 10 FPS.

## Still to verify on hardware
- RGB direct write `0x40` (Prism did not stream it during the captures; static lighting seems to live in the firmware).
- OLED `1F 81` bit order.
- What the `90` command does.
