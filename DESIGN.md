# Design: a Rust replacement for SteelSeries GG (Apex Pro TKL 2022, 1038:1628, Windows 11)

Status (2026-12-13): M0 through M4 and the read-only start of M7 are built. M3b passed on
hardware, and M4 passed its slot-1 identity rewrite on firmware 1.19.7. See sections 4 and 8
and README "Next on the PC". Read `REVIEW.md` first. This design assumes its
corrections (100 mapping entries, request/reply on every output report, `90` = firmware version,
the file-id danger).

## 1. Goal and scope

The user stops running GG. One keyboard, one OS.

| Feature | Mechanism | Confidence today |
|---|---|---|
| Profile read / backup (5 slots) | `83` flash-file read | ✅ five-slot read and reply framing verified on hardware |
| Profile write | `02` erase, 25 x `03`, `B1` | ✅ captured in GG and verified in mdapex for an identity rewrite of slot 1 |
| Profile switch | `B2 <idx>` | ✅ slot 1; others 📄 |
| Key remap, normal + meta layer | fields in the profile blob | ✅ normal layer; meta 📄 |
| Per-key actuation | blob fields + live `38 61` layer 0 | ✅ |
| Dual actuation | blob (`multi_actuation`) + live `38 61` layer 2 | 📄 |
| Rapid trigger / release mode | blob + live `38 62`, `38 65` | 📄 |
| Rapid tap (SOCD) | blob + live `38 66`, `38 67` | 📄 |
| Profile name | blob bytes 4..28 | ✅ (read from capture) |
| OLED image stored in profile | blob bytes 2010..2650 (and `38 83`) | ✅ format decoded from capture |
| OLED live image | `1F 81`, `1F 82` | ✅ single frame and restore on hardware |
| Per-key RGB | `40` direct write, `41` clear | ✅ one key and clear on hardware. See 9.3 for persistence. |

Out of scope, permanently: firmware update, the bootloader (PID `0x1629`), region write (`75`),
GameSense, Prism sync with other devices, macros recording (macro bytes are preserved, not
edited, in v1).

## 2. Workspace layout

```
steel_gg/
  Cargo.toml                 workspace
  crates/
    apex-proto/              pure data. no I/O, no HID, no UI. #![forbid(unsafe_code)]
    apex-device/             transport + sessions + safety. depends on apex-proto, hidapi
    apex-cli/                `apexctl` binary. depends on apex-device
    apex-gui/                window + tray. depends on apex-device, mdshared-ui, mdshared-app
  captures/  reference/  tools/     as now; blobs become test fixtures
```

Dependency rule: `apex-proto` and `apex-device` never depend on anything from `mdshared-*`, and
nothing below `apex-gui` knows a window exists. The CLI and the GUI are two front ends of the same
library and must stay interchangeable.

### apex-proto (everything testable without a keyboard)
- `profile`: the 12324-byte blob as a typed view (section 4), CRC, validation.
- `keys`: the 100-entry firmware-index <-> HID table, analog / mechanical / OLED-key classes,
  key names, and the physical layout (positions from the Prism table) for the GUI.
- `actuation`: the 40-level `(l, h)` table both ways, including the legacy `(46,50)` pair and the
  `(62,57) -> (52,57)` replacement. No formula.
- `command`: builders that return fixed-size report payloads (`[u8; 64]`, `[u8; 644]`) and
  parsers for replies. Pure functions, golden-tested against bytes from the pcaps.
- `oled`: 128x40 1-bpp frame type, RGBA/luma -> frame (threshold, Floyd-Steinberg), frame -> RGBA.
- `flash`: `FileId` (closed enum, section 5), chunk iterator (500-byte chunks, `0xFF` tail to
  12500), reassembly.

### apex-device
- `Transport` trait: `output(&[u8; 64]) -> Result<[u8; 64]>` (send and read the matching reply),
  `set_feature(&[u8; 644])`, `get_feature() -> [u8; 644]`. Implementations: `HidTransport`
  (real), `MockTransport` (a small firmware model: flash files, replies, fault injection),
  `RecordingTransport` (wraps another, logs every report to a file; the log is the dry-run
  output and the bug-report format).
- `Keyboard`: open, identify, the typed operations, pacing, timeouts.
- `backup`: the on-disk store. Exists (`mdapex_device::backup`): new or empty leaf folder, every
  file created with `create_new` and read back (OS-cache level), never overwrites or deletes; the
  manifest, written last, records a CRC-32 of each whole slot file and marks the backup complete.
  `load` requires the manifest and checks each file's length and CRC-32 against it. `verify`
  re-reads the whole backup and compares it with what the session recorded. `mdapex
  dump` writes through it and `mdapex verify-backup <dir>` checks a folder. Per-keyboard subfolders are
  not done yet: backups go to `%APPDATA%\mdapex\backups\<UTC timestamp>`.
- `guard`: the write gate (section 5).

### mdapex-cli

`mdapex` provides `info`, `dump`, `verify-backup`, `show`, `live` and `flash`. Volatile and
flash mutations each require `--write` on their respective subcommand. Flash commands require
the slot index.

## 3. HID on Windows

### Crate choice
Read and volatile sessions use **`hidapi` 2.x with `windows-native`**. Flash sessions share
its discovery and use a Windows-specific report sink behind the same checked HID adapter.

- `windows-native` is a pure-Rust backend over `HidD_*` / `SetupDi*`: no C build, no vendored
  hidapi DLL. It reports `usage_page`, `usage` and `interface_number` per top-level collection,
  which is exactly the selection key needed.
- The flash sink uses overlapped Windows HID I/O so it can request cancellation and observe
  completion before releasing buffers. It keeps the Windows HID class driver bound.
- `hidapi` is a Windows-only dependency: off Windows the device crate builds with the mock
  transport only (for tests and CI), and its process check fails closed, so writes refuse.

### Selecting the interface
Enumerate VID `0x1038`, PID `0x1628`, keep the entry with `usage_page == 0xFFC0 && usage == 0x0001`.
Cross-check `interface_number == 1`; on mismatch, refuse and print what was found. Never fall
back to "the first interface that opens". The event collection `0xFFC1 / 0x0001` is opened
separately and read-only (section 9.4). If PID `0x1629` is present, report "keyboard is in
bootloader mode" and exit; there is no code path that opens it.

### Report sizes and report ID 0
- Generic output uses the previously verified hidapi `write()` path with a **65-byte** buffer
  and report ID `00`. Any write error or short transfer drops the native handle immediately
  and makes further I/O on that session fail. In hidapi 2.6.7 `send_output_report()` passes the
  **feature-sized** buffer to `HidD_SetOutputReport`, so it is excluded.
- Flash requires HidP caps **65 input / 65 output / 645 feature** on the opened configuration
  collection. Output and input use overlapped `WriteFile` and `ReadFile`, with ID `00` as the
  first byte, and require **65 bytes transferred** including that ID. Feature SET uses
  overlapped `DeviceIoControl(IOCTL_HID_SET_FEATURE)` with the
  **645-byte input** buffer. Feature GET uses `IOCTL_HID_GET_FEATURE` with the **645-byte
  output** buffer and must leave ID `00` in the first byte. Both feature IOCTLs must report
  **644 bytes transferred**, excluding the report ID. The 2026-12-13 exclusive dry run
  observed that count for `IOCTL_HID_SET_FEATURE` on the first `83` request. The previous
  count check stopped before the feature GET and before any erase. The GET count follows
  hidapi 2.6.7's Windows backend, which adds the leading zero byte to the raw count.
- The report ID is a Windows buffer byte. GG's captured control transfers carry **64 output**
  or **644 feature** payload bytes on USB. Generic input via hidapi strips ID zero. The
  exclusive flash sink validates the ID and host report size.
- Flash exchanges refuse queued, malformed or unrelated input. Output and chunk sends
  check the queue after the SteelSeries probe. Ordinary shared sessions continue to discard
  and record bounded stray input.

### Pacing and timeouts (from the descriptor's HIDCONFIG and the capture)
- 15 ms between feature reports during flash I/O (GG: 13 configured, ~16 observed).
- Erase reply: wait up to 5000 ms (observed 130 ms). Other replies: 500 ms.
- A quiet observation lasts at least 1 s before each erase, or 2 s for explicit recovery.
  Any input in that window refuses the erase. It is evidence of a quiet interface.
- Each exclusive output or feature operation has a 1 s completion deadline. Input uses
  the remaining reply or silence budget. Timeout requests `CancelIoEx` on the particular
  operation and joins completion with `GetOverlappedResult(bWait=TRUE)`. A completion that
  races timeout remains ambiguous. A confirmed canceled input poll supplies no input.
- There is no safe caller deadline for the cancellation join, native I/O submission if
  the kernel stalls, handle close, or pre-erase enumeration, open and caps query. Buffers
  remain owned until cancellation has settled. Shared hidapi feature operations retain
  their backend behavior without caller deadlines.
- 10 ms between ordinary commands. Live OLED frames: at most 10 per second.
- One thread owns the handle. No concurrent access, ever.

## 4. Profile (de)serialization

**Decision: the profile is its bytes.** `Profile` owns a `Box<[u8; 12324]>` and is never rebuilt
from fields. Reading a field decodes at a constant offset; writing a field patches those bytes.
Everything not understood (reserved padding, macro data, GUID, lighting fields, future firmware
additions inside known sizes) round-trips by construction, and "what will this write change" is
a byte diff.

Implementation: **`zerocopy` 0.8** over a `#[repr(C, packed)]` struct whose members are only
`u8`, `[u8; N]`, `zerocopy::little_endian::U32` and nested structs of the same kind, deriving
`FromBytes`, `IntoBytes`, `KnownLayout`, `Immutable`, `Unaligned`. `Profile::view(&self) ->
&ProfileV8` and `view_mut` are then safe casts with no copying.

- `const _: () = assert!(size_of::<ProfileV8>() == 12324);` plus `offset_of!` asserts for every
  field against the table in `REVIEW.md` (button_mappings 80, meta 580, device schema 1080,
  sensitivity 1084 / 1154, multi-actuation 1306, oled 2010, rapid_tap 2650, macros 2704, guid
  12304, crc 12320). A wrong array length fails the build, not the keyboard.
- Why not `binrw`: it parses into an owned value and writes it back; identity is a property to
  be tested instead of guaranteed, and it is a far larger dependency. Why not hand-rolled
  offsets: fine, and the fallback if a dependency is unwanted, but the compile-time size and
  offset checks are the point.
- On top of the raw view, a small typed API: `name()`, `set_name()` (printable ASCII 0x20..0x7E,
  24 bytes, zero padded, as GG does), `mapping(Layer, Key)`, `actuation(Key) -> Level`,
  `release_mode(Key)`, `rapid_tap()`, `oled()`, etc. Keys are addressed by a `Key` newtype that
  can only be made from the table, so an index >= 70 cannot reach an analog-only array.
- `Profile::parse(bytes)` validates before returning: length, CRC, `schema == 3`,
  `device_profile_schema == 8`, zero padding where the struct says padding, the six OLED-key
  mappings present. Failure is an error value carrying the raw bytes, so a damaged slot can
  still be backed up.
- `Profile::seal()` recomputes the CRC; the chunker appends the `0xFF` tail.
- Setters that touch derived fields keep them consistent, as GG's converter does: changing a
  meta-layer mapping updates `meta_keys_phys_hids_msk`; the last six `button_mappings` are
  read-only.
- Status: `set_name`, `set_remap` (normal layer only) and `set_actuation` exist and re-seal the
  CRC; `mdapex_proto::edit` names changes per field and key and runs the pre-flight check of
  section 5 step 6. The meta layer is refused until a capture shows how GG updates its mask;
  so are remapping Fn and the OLED keys, and names of 24 characters (no terminator left). The
  pre-flight check also refuses edits a setter would refuse and slot padding that is not FF.
  It also holds changed bytes to the setters' value rules (mapping `51 <key code> 00 00 00`,
  a threshold pair from the table, a zero-padded 1..23 character name), not only to their place.
  A fixture test checks the setters against GG's saves byte for byte (runs where the private
  dumps are).

## 5. Safety design

Layered so that no single bug reaches flash.

1. **Types.** `FileId` is `enum { Slot0 = 0x80, .., Slot4 = 0x84 }`. The filesystem byte is the
   constant `0x01` inside the builders. No public function takes a raw file id or a raw command
   byte. There is no `raw_send` in the library; the CLI's debugging aid is a log reader, not a
   sender. `fw_update`, `75` and anything addressed to PID `0x1629` are not implemented at all,
   and a unit test holds every builder to an allow-list of command bytes (since M3). The generic
   checked HID path refuses `02`, `03` and `B1`. A separate checked path accepts only the flash
   shapes in `mdapex_proto::flash_write` and requires a permit tied to the slot in the prepared
   flash operation.
2. **Identity gate at open.** Require one configuration collection with the supported VID/PID,
   usage page and interface number, then identify it via `90`. M4 flash requires firmware `1.19.7`.
3. **Exclusivity.** `Local\mdapex-keyboard` excludes other mdapex configuration sessions,
   including CLI and GUI readers. The flash configuration handle opens with
   `GENERIC_READ | GENERIC_WRITE`, `FILE_FLAG_OVERLAPPED` and share mode zero. A competing
   client with a report handle causes refusal. Close all other HID clients before testing.
   Every mutating report rechecks SteelSeries with a 500 ms caller deadline. Presence,
   timeout or an unavailable process list refuses the send, including during recovery.
4. **Write source.** Identity starts with the exact bytes read from the requested slot in
   the same session. The library also supports declared profile edits against the last
   verified bytes in the session. Explicit restore starts with that slot in an original
   verified backup pinned when the recovery session opens. A fresh device identification
   (`90`, `F2`, `F5`), unit identifier and four peer images must match the backup.
   The target read can fail. Recovery skips erase if all five current images already match.
5. **Backup before any flash write.** Read all five slots, store the blobs in
   `%APPDATA%\mdapex\backups\<UTC timestamp>\slot<n>.bin` and write `manifest.txt` last. Each
   file is created without overwriting existing files, synced and read back. The entire
   manifest and five full-file CRCs and images are verified again before each attempt. The
   snapshot preserves raw images that fail profile parsing. After a verified edit or
   restore, a later mutation checkpoints the last verified set of slot images when it
   differs from the current rollback backup. Explicit recovery can use the supplied
   verified backup when the damaged target is unreadable. New manifests record the USB serial
   or, when absent, the Windows configuration interface instance path. A missing or different
   unit identifier refuses identity and recovery. A path-backed identifier requires the same
   Windows host and USB port. The operator must confirm the physical keyboard because a
   replacement on that port can have the same identifier and peer images.
6. **Pre-flight on the intended blob.** Require CRC, schemas and FF padding. An identity or
   restore must reproduce all 12500 bytes of its source. Library edits pass the declared
   field ranges to the pre-flight change check. The CLI prints the exact command headers,
   report lengths, padding and per-chunk data CRCs before sending.
7. **Explicit consent.** `mdapex flash identity --slot N` reads the keyboard, verifies the backup
   and previews the write, recording the selected slot and absolute folder in a sidecar.
   The preview exposes report data only. Hardware identity execution requires the baseline,
   including when a caller submits an unchanged profile through the library edit API.
   Identity mutation requires
   `mdapex flash --write identity --slot N --baseline <dry-run-folder>`. All five fresh images
   must match the baseline byte for byte, and the preview sidecar must name that slot and
   folder. Explicit recovery requires
   `mdapex flash --write restore --slot N --from <backup-folder>`. The CLI prints and flushes
   the exact restore command before execution.
8. **The write itself.** Send `02 01 <file>` and allow 5 s for `02 00`, then send 25 chunks of
   500 bytes at least 15 ms apart. Send `B1 <index>`, require `B1 00` and record reply bytes
   2 and 3. Read the target back with `83`, then reread all five slots and compare every byte
   with the intended target and the four expected images. The sweep visits every slot even
   after a byte mismatch. Transport loss ends the sweep and retains observed failures.
   Verification checks interrupt input around each feature exchange and observes another
   50 ms of interrupt silence before accepting a result or retrying. Wrong feature reply
   opcodes and unexpected input stop the operation. For library edits,
   only a current active-slot assertion naming the
   written slot allows both `B2` and `34 00` after verification. A follow-up failure leaves
   the verified flash image in place. M4 CLI identity and restore end at verification.
9. **Recovery.** An ambiguous erase or `B1` outcome, an I/O deadline, uncertain delivery,
   unexpected input or evidence of a competing client after erase stops automatic mutation.
   The writer closes the exclusive handle after pending I/O settles. Operator-directed
   recovery uses a new session after reconnect and review, a successful `90` and matching
   device metadata, four exact peer images and 2 s of interface quiet before erase.
   A known-unsent chunk or failed target read-back after successful `B1` can trigger up to
   two retries of the intended image, then up to two attempts at restoring the last verified
   target image. Before any additional erase the writer reads **all four** peers and requires
   exact matches. A peer discrepancy or read failure stops the session and retains all
   earlier diagnostics. The session stays stopped after terminal failure or automatic
   restore. Explicit recovery allows up to two total attempts for unambiguous failures.
10. **Flash wear.** Tweaking uses live commands (volatile); saving is a separate, explicit act.
    The GUI never saves on a slider drag.

A power cut between erase and verification can leave the slot blank or incomplete. A recovery
write is tested on the mock. The firmware's behavior with a damaged slot is still open.

## 6. Session model

Two kinds of change, kept apart in the API:

- **Live** (`38 61/62/65/66/67`, `36`, `35`, `3C`, `1F 81`, `40`): take effect now, lost on
  profile reload or power cycle. `34 01` marks the active profile volatile first (as GG's
  `post_deploy_onboard` does for a non-slot deploy). `B2 <active>` is the universal undo.
- **Persistent**: the slot rewrite of section 5. A library operation with a current
  active-slot assertion can reload that slot and clear the volatile flag after verification.

The library holds a `Draft` (a `Profile` clone plus the base it came from). Front ends edit the
draft; `preview()` pushes the difference as live commands where one exists; `save(slot)` runs
the gated write. For v1 a feature whose live command is unverified is simply save-only.

## 7. GUI on markdown-shared-rs

Toolkit: https://github.com/Kaan88/markdown-shared-rs (MIT), pinned by commit in
`apex-gui/Cargo.toml` as its docs require (read at `c7c302a`):

```toml
mdshared-ui  = { git = "https://github.com/Kaan88/markdown-shared-rs", rev = "<commit>", features = ["host"] }
mdshared-app = { git = "https://github.com/Kaan88/markdown-shared-rs", rev = "<commit>" }
```

Only `apex-gui` names these. For work on both sides at once, a local `[patch]` to a checkout, as
AGENTS.md describes. No edits to the toolkit from this repository.

**Status (2026-12-12): skeleton exists: read-only, untested on a real window.** `crates/mdapex-gui`
(binary `mdapex-gui`) pins `mdshared-ui` (feature `host`) at `9d016e8`. It has the page selector,
"Read keyboard" (F5) with the device status, the Profiles page (five slots: name, CRC ok/bad,
active unknown) and the Actuation page as a text list of the stored level per analog key; the other
pages say "not yet". The state is a plain model (`model.rs`, `AppState::apply(DeviceResult)`); one
device thread (`device.rs`) holds the read-only `mdapex_device::Keyboard` behind a four-method
`ReadOnly` trait and answers through `Proxy::send`. The window and the HID side are `cfg(windows)`;
the model and device-thread tests run on Linux against a fake keyboard. Checked for
`x86_64-pc-windows-gnu` (`cargo check`, clippy `-D warnings`) only: never linked, run or seen on a
screen, never run against the keyboard.

### What the toolkit already provides, and where it is used

| Need | Toolkit piece |
|---|---|
| The window, loop, damage, timers | `mdshared_ui::host` (`host::run(Config, app)`, `trait App { type Message; start, event, draw, message, timer_fired }`); title row from `chrome` |
| Pages (Keys, Actuation, Rapid trigger, Rapid tap, Lighting, OLED, Profiles) | `segments::draw_selector` (tab strip) or `rail` |
| Per-page option forms | `settings::Form::inline` with `Row::toggle / choice / number / text / action`, `show_as_slider`, `show_as_segments`, `show_as_dropdown`, `set_disabled(id, reason)`, `set_status` |
| Actuation level 0.1..4.0 mm | `slider::Slider::new(1.0, 40.0, v).step()`; `controls::number::NumberField` beside it |
| Release mode, rapid-tap mode | `dropdown::Dropdown`, `toggle::Toggle`, `controls::checkbox` |
| Profile slots list (5 rows, name, active mark, actions) | `rows::Rows` + `select::Selection`, or a settings list row with `RowControls` |
| Key colour | `colour_picker::Picker` (with `confirmation_flyout`), swatches via `show_as_swatches` |
| Profile name | `controls::field::FramedField` / `textfield::FieldInput` |
| Write confirmation with a field diff | `overlay` dialog pieces + `propgrid` |
| Results and errors | `overlay` rich toasts (`Bubble::toast_with`), `infobar` for "GG is running" / "read-only" |
| Progress of a slot read or write | `slider::draw_progress`, `stepper` (erase, write, validate, verify) |
| HID thread | `mdshared_app::job::Job::start(wake, work)` for one-shot operations; a long-lived device thread with a channel in, and `host::Proxy::send` as the wake out, for the session |
| App settings (window place, last page, backup folder, start in tray) | `mdshared_app::settings` (`read`, `Writer`, `write_atomic`), `window_state` |
| One instance | `mdshared_app::single_mutex::acquire(app_id)` (Windows, no socket), `bring_forward` |
| Tray, later | `mdshared_ui::tray::Tray`, with the host's `Cx::hide_window` / `show_window` and `Config::release_when_hidden(true)` |
| OLED image file decoding | `mdshared_text::image::decode` (PNG, JPEG), `Image::scaled_to_fit` |
| Keyboard focus and Tab order | `focus::Focus` |
| Layout | `layout::Flex`, `splitter` |

Correction to the brief: a colour picker does **not** need to be written; `colour_picker` exists.
So do the tray, the toggle and the dropdown.

### Threading
The UI thread never touches HID. `apex-gui` owns one device thread holding the `Keyboard`.
Requests go in over an `mpsc` channel as an enum (`ReadAll`, `Preview(Draft)`, `Save { slot,
blob }`, `Activate(n)`, `OledFrame`, ...); results come back as `App::Message` through
`Proxy::send`. Live previews are coalesced on the device thread (latest wins) so a slider drag
sends at most one report per 30 ms. The device thread also owns the safety gate; the GUI cannot
bypass it because it has no other way to reach the handle.

### Widgets the toolkit lacks

| Widget | What it is | Where it belongs |
|---|---|---|
| **Key map** | Irregular key rectangles (1u, 1.25u, 2.25u, 6.25u ...), a label and a fill per key, hover, focus ring, single / Ctrl / Shift / rubber-band selection, arrow-key navigation by geometry. `grid::Grid` cannot do it: its cells are one size. | **Upstream candidate**, as a general "cells at given rectangles" model: `Cells::new(&[Rect])` with `hit`, `nav(cursor, Nav)` by nearest neighbour, `band(rect) -> ranges`, reusing `select::Selection`. That is a painter-free model another application could use (a seat map, a pad grid, a calendar), which is NEW-MODULE.md's test. The *keyboard* part (which HID code sits where, ISO/ANSI variants, legends) is application data and stays in `apex-proto::keys`. Build it in `apex-gui` first, in the toolkit's shape (model with pure questions and events that return outcomes, `draw_*` free functions, logical pixels, colours from `Palette`), and propose it upstream once it has settled; the owner decides. |
| **OLED preview / 1-bpp editor** | 128x40 shown at an integer zoom with crisp pixels, optional pencil / erase, threshold and dither controls. | **Application.** NEW-MODULE.md: "something an application needs and no other could use stays in the application". Drawing is `Painter::image` on an RGBA buffer the app has already scaled by an integer factor with nearest-neighbour (do not rely on the painter's scaler for sharp pixels; unverified which filter it uses). If a second app ever wants a zoomed pixel grid, the model (`PixelGrid`: cell at point, drag strokes) is the part to offer. |
| **GIF decoding** | Frames and delays for OLED animation. | Not in the toolkit (`mdshared_text::image` is PNG and JPEG). Use the `gif` crate in `apex-gui` (or behind a feature in `apex-cli`), outside the toolkit's dependency rules. Not an upstream item unless the owner wants animated pictures there. |
| **Range slider with two thumbs** | Dual actuation: first and second point on one travel bar. | Two `Slider`s stacked is enough for v1. A two-thumb slider is a plausible upstream addition ("add, do not change": a new `RangeSlider` beside `Slider`); low priority. |
| **Travel meter** | Live key depth, if the firmware ever exposes it. | Not needed; no such report is known. `meter` exists if it is. |
| **Global hotkey / start with Windows** | Tray-app conveniences. | Not found in the catalogue. Application code (a registry Run key, `RegisterHotKey`) unless upstream wants them in `mdshared-app`. |

Upstream work, if any, follows NEW-MODULE.md in full: catalogue entry, `//!` and `///` docs,
tests for every public function including empty and NaN input, pixel tests in both palettes,
no new dependency, no changed signature.

### Page sketch
- Title row: profile selector (5 slots, active marked), "Save to slot" (primary button, opens
  the diff sheet), "Revert" (`B2`), device status chip (firmware, read-only reason).
- Keys / Actuation / Rapid trigger / Lighting: key map on top, an inline `settings::Form` for
  the selection below. Fill colour of a key encodes the page's value (actuation depth as a
  ramp, release mode as categories, the RGB colour itself).
- Rapid tap: ten pair rows (two key pickers, mode dropdown, "report both" checkbox), one enable.
- OLED: preview, file picker, dither controls, "Show now" (`1F 81`), "Store in profile".
- Profiles: slots with name, GUID, CRC state; Backup now, Restore from backup, Export, Import.

## 8. Milestones

Each step is testable on its own and adds the least new risk. A step is done when its check
passes; nothing in a later step is attempted before.

| # | What | Sends to keyboard | Check |
|---|---|---|---|
| **M0** | `apex-proto`: profile view, CRC, key table, actuation table, OLED codec, command builders, chunker | nothing | All 5 captured blobs parse, CRC matches, re-seal is byte-identical; the diffs decode to "A -> B", "A -> C", "A 1.8 -> 2.0 -> 1.0"; chunking a blob reproduces the 25 captured `03` reports byte for byte; OLED bytes 2010..2650 render to the known picture; `38 61` builder reproduces batch2 frames 25 and 121. *Status: OLED codec (threshold, dither, fit, RGBA) done in `mdapex-proto::oled`* |
| **M0.5** | `MockTransport` + `apex-device` logic against it, including fault injection (failure after erase, corrupt chunk, stray reply) | nothing | Recovery path restores the backup in every injected recoverable failure. Failed restoration is reported and stops the session. |
| **C1** | Capture (user runs it, not the tool): start capture, **re-plug the keyboard**, launch GG, let it load, quit GG | n/a | Gives HID descriptors, `83` reply framing, all five slots as ground truth, `F2` / `F5` / `90` at init |
| **M1** | Open + identify: enumerate, select 0xFFC0, `90`, `F2`, `F5` | 3 output reports, all read-only queries GG itself sends | Prints `1.19.7`, layout id, region; reply framing as in C1; GG-running check works |
| **M2** | Read all five slots with `83`; `apexctl backup` | 125 feature set/get pairs, read-only | Every slot passes CRC and schema checks; slot 1 equals C1's blob (and `batch2 save1` if untouched since); two consecutive backups are identical |
| **M3** | Volatile, no flash: `B2 <active>` (reload), `34`, live actuation `38 61` layer 0 | commands GG was captured sending | Key A actuates at the new depth; `B2` restores it; a re-read of all slots is unchanged |
| **M3b** | Volatile OLED `1F 81` / `1F 82` and RGB `40` / `41` | intended RAM only (all five slots shown unchanged), under `live --write` | Correct OLED orientation, profile image restored, one key lit and cleared, and all five slots byte-identical to the backup after OLED and after replug. *Done 2026-12-13 on firmware 1.19.7. See the [hardware result](docs/m3b-test-plan.md#result-2026-12-13).* |
| **M4** | First flash write. **Identity rewrite** of one slot through the full gate. | erase + 25 chunks + `B1` | **Done 2026-12-13** on firmware 1.19.7, active slot 1. The target read-back matched all 12500 bytes and all five slots matched the baseline after replug. See the [hardware result](docs/m4-test-plan.md#result-2026-12-13). |
| **M5** | Persistent features one at a time through the same gate: remap, actuation, then meta layer, release mode + sensitivity, rapid tap, dual actuation, stored OLED image | slot writes | For each: read-back equals intent; behaviour confirmed on the keyboard; for the 📄 ones, compare against a GG capture of the same change (C2) first |
| **M6** | Live counterparts for preview (`38 62/65/66/67`, `36`, `35`, `3C`) | 📄 commands, RAM only | Behaviour changes at once, `B2` undoes, slots unchanged. *Status: builders for `38 61` layer 2 and `38 62/65/66/67` exist in `mdapex-proto::pending`, not sendable until verified* |
| **M7** | `apex-gui` on `mdshared-ui::host`: read-only first (shows what M2 reads), then editing with preview, then save with the diff sheet. *Read-only skeleton exists (`mdapex-gui`), untested on a real window; see section 7* | as the library | Same checks as the CLI; a pulled cable mid-operation is reported, not hung |
| **M8** | Tray, event collection 0xFFC1 (profile switched on the keyboard, on-keyboard actuation changes), GIF playback, RGB daemon | as above | GG stays closed for a week of normal use |

M4 uses one `FlashWriter` flow for real HID and mock tests. The M0.5 tests cover bounded retries,
automatic restoration and stopped sessions. The M4 tests also cover failure when SteelSeries
stays open, a change to another slot, and fallback restoration of a blank slot. An injectable
sink checks HID report lengths, flash allow-lists and the SteelSeries check at send time.

Choose the slot the operator cares about least. GG's captured save and the M4 identity rewrite
both used active slot 1. On mdapex, erase returned `02 00` after 131.8 ms and validation returned
`B1 00 01 01` after 26.6 ms. Reply bytes 2 and 3 are recorded without interpretation.
Inactive-slot behavior remains an open question.

## 9. Open questions

### Need a capture (zero hardware risk; do these first)
1. **C1, GG start-up with a re-plug**: `83` reply layout (expected `83 <err> <500 bytes>` after
   the report ID), whether GG reads with GET_REPORT(feature), the HID report descriptors,
   the meaning of `F2` / `F5` replies on this unit.
2. **C2, one setting per capture in GG**, each saved to the slot: release mode on one key,
   rapid-trigger sensitivity, rapid tap pair + enable, dual actuation on one key with a second
   binding, a meta-layer binding, a profile rename, an OLED image, switching to slots 0, 2, 3, 4,
   and saving to a non-active slot. Confirms the blob fields and shows whether GG sends the live
   commands (`36`, `38 62..67`) or only rewrites the slot, as it did for remaps.
3. **Lighting.** Set a static per-key colour in GG's Prism, apply, then quit GG and see what the
   keyboard does. Capture the apply. See 9.3.
4. Which GG version the decrypted descriptors came from (firmware is 1.19.7, descriptor says
   1.19.5).

### Need a hardware test (after the captures)
5. Behaviour of an invalid slot. Observe it only if a future operation encounters one.
6. Maximum key count the firmware accepts for `40` (91 keys × 4 + 2 = 366 bytes fits in 644).
   M3b verified a one-key write held until cleared over more than ten seconds without keep-alive.
7. Whether the remaining live commands require `34 01` first, and what `34` changes that is observable.
8. hidapi specifics: where the command echo lands in the read buffer with report ID 0.

### 9.3 Per-key RGB without GG: a real gap
The onboard profile struct has **no per-key colour field**. `lighting_profile` holds only the
lock-key and meta-key colours, a mask and a dimmer. `40` is a direct (host-driven) write, and
GG's converter writes fixed lighting defaults into every profile. M3b held A's direct colour
for more than ten seconds without streaming and restored onboard lighting with `41`. It left
all five slots unchanged. Whether Prism stores per-key colours elsewhere in firmware remains
open. The tray app (M8) can re-send `40` after resume, replug and profile switch and clear it
with `41` on exit.

### 9.4 Event collection
`(sync-interface 0xffc1 0x0001 4)`: the keyboard pushes events (byte 1: `02` profile switched,
`03` macro recorded, `0D` release mode, `0F` actuation, `11` rapid tap) on a second vendor
collection. Needed for the tray app to follow changes made with the OLED menu; without it the
GUI's draft can go stale. What the `4` means (interface number or report length) comes from
C1's descriptors. Read-only; safe to open at M1 and log.

### 9.5 Future idea (not a milestone): analog input like Wooting
No GG descriptor for any Apex Pro model has a command that reads key depth; every per-key
command only writes. But the OLED actuation screen in the onboard settings shows the level as
you press a key, so the firmware tracks depth live. It just doesn't send it over USB, as far as we know.
Options, cheapest first:
1. ~~**Probe (read-only, zero risk)**~~ **done 2026-12-06, negative:** the `0xFFC1` collection
   sends `0F` only when the actuation *setting* changes, as exact table pairs; nothing comes while a
   key moves (PROTOCOL "Events"). No live depth over USB.
2. **Three-level analog:** main and second actuation points (`second_actuation_thresholds`)
   send different key codes, and a tray app turns them into a virtual gamepad (ViGEmBus or
   vJoy). Gives off, half or full with no added latency.
3. **Threshold sweep:** binary-search every key's depth in parallel with volatile `38 61`
   writes. Gives about 0.1 mm resolution at roughly 10–20 Hz. Unknowns: does a newly set threshold
   fire for a key already held past it? The probe key events must be swallowed. Can the bus
   take the load? RAM only, but still a write, so it needs a pre-write review.
4. **Not recommended:** hunting for hidden debug opcodes next to the flash erase/write opcodes,
   or writing custom STM32 firmware. Both carry real brick risk.

## 10. Top decisions, in one place

1. Four crates: `apex-proto` (pure), `apex-device` (HID + safety), `apex-cli`, `apex-gui`. UI
   dependencies only in the last.
2. `hidapi` with `windows-native`, behind a `Transport` trait with mock and recording
   implementations. Select by usage page 0xFFC0 / usage 1, cross-check interface 1. 65- and
   645-byte buffers with a leading zero.
3. Every output report is a request/reply call; feature writes are paced at 15 ms.
4. The profile is its 12324 bytes, viewed through a `zerocopy` packed struct with compile-time
   size and offset asserts; edits patch bytes in place.
5. File ids are a closed enum of the five slots; no raw-send API; no firmware, bootloader or
   region code exists.
6. Writes: backup of all five slots, read-modify-write, diff confined to the operation's byte
   ranges, explicit slot flag, GG's exact sequence, full read-back, automatic restore.
7. Live commands for preview, slot write as a separate explicit save.
8. Order of work: offline against the captured blobs, then a start-up capture, then read-only
   on hardware, then volatile commands, then an identity rewrite, then features.
9. GUI on `mdshared-ui::host` + `mdshared-app`; one device thread; the key map is built in the
   app in the toolkit's model/draw shape and offered upstream as a generic rect-cells model; the
   OLED editor stays in the app.
