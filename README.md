# mdapex

A small, open replacement for SteelSeries GG for the **Apex Pro TKL (2022)** keyboard
(USB `1038:1628`), written in Rust. The goal is to stop running GG in the background and still
configure the keyboard: key remaps, per-key actuation, rapid trigger, rapid tap, onboard profiles,
per-key RGB and the OLED.

**M3b and M4 passed on hardware on 2026-12-13 (firmware 1.19.7).** The CLI supports read-only
`info`, `dump`, `show`, and `verify-backup`. Hardware tests confirmed RAM-only actuation, OLED
direct write and restore, and single-key RGB under `mdapex live --write`. The M4 identity
rewrite of active slot 1 verified on its first attempt. All five onboard slots matched the
baseline byte for byte after the OLED phase, after the write and after replug. The CLI also
provides an explicit restore command for one onboard slot.
It talks to the keyboard on Windows only; on Linux the workspace builds and its tests run against the mock transport.

- [PROTOCOL.md](PROTOCOL.md): the USB protocol (what's confirmed by capture and what isn't yet)
- [DESIGN.md](DESIGN.md): crate layout, safety design, milestones
- [REVIEW.md](REVIEW.md): an independent review of the protocol notes
- [M3b hardware test plan](docs/m3b-test-plan.md)
- [M4 hardware test plan and result](docs/m4-test-plan.md#result-2026-12-13)

## Volatile CLI commands

Use `mdapex live --write <command>` to send a report. The write gate requires supported firmware
and checks that all SteelSeries processes have exited. Without `--write`, `live` previews the
operation. The OLED and RGB previews run without opening the keyboard.

| Command | Effect |
|---|---|
| `reload --active-slot N` | Reload the active profile slot. |
| `volatile-off` | Clear the profile's volatile flag. |
| `actuation --active-slot N --key KEY --mm DEPTH` | Change one key's actuation depth in RAM. |
| `oled-test [--lsb-first]` | Show the asymmetric OLED orientation pattern. |
| `oled-image <path> [--threshold N \| --dither] [--lsb-first]` | Fit a PNG to 128×40 and show it temporarily. |
| `oled-restore` | Return to the profile OLED image. |
| `rgb-key <KEY> <RRGGBB>` | Set one key's temporary colour, for example `rgb-key A FF0000`. |
| `rgb-clear` | Return to onboard lighting. |

## Profile flash commands

| Command | Effect |
|---|---|
| `mdapex flash identity --slot N` | Open the exclusive configuration transport, read and verify all five slots, and record the dry-run slot and folder. |
| `mdapex flash --write identity --slot N --baseline <dry-run-folder>` | Require the same previewed slot, unit identifier and five slot images, then rewrite and verify. |
| `mdapex flash --write restore --slot N --from <backup-folder>` | Pin the backup and verify the unit plus all four peers. Skip erase if all five slots already match. The target may be unreadable. |

Slots are indexed 0–4. There is no active-profile reload in the flash sequence. Use
`mdapex live --write reload --active-slot N` separately if you intend to reload it and know
which slot is active. The first run requires the capture, exclusive dry run and volatile
checks in the [M4 hardware test plan](docs/m4-test-plan.md) before erase.
Use `mdapex info --from <backup-folder>` to display the current and recorded unit IDs
before recovery.

## Next on the PC

What is left needs the keyboard, Windows or private dumps. To pick up:

1. Stay on the independently reviewed checkout and run `cargo test --workspace` (also what CI runs).
2. Put the private dumps in `fixtures/local/` (git-ignored): `slot_80.bin` .. `slot_84.bin`,
   `save_remap_a_to_b.bin`, `save_remap_a_to_c.bin`, `save_remap_a_to_a.bin`,
   `save_act_a_2_0.bin`, `save_act_a_1_0.bin`. Run `cargo test --workspace` again: the golden
   tests then run, including `setters_reproduce_gg_saves` (setters vs GG's saves) and
   `all_slots_parse_and_reimage_identically`, which also confirms that real slots are padded
   with `FF` (the flash writer refuses a slot that is not).
3. With GG closed: `cargo run -p mdapex-cli -- dump`, then
   `cargo run -p mdapex-cli -- verify-backup <folder it printed>`. Backups made before this
   version have no CRC manifest and will not load; make a fresh one.
4. `cargo run -p mdapex-gui` and check the read-only window: Read keyboard, a pulled cable is
   reported, no console window flashes.
5. M5 covers persistent edits through the same flash gate, one feature at a time. See the
   [milestones](DESIGN.md#8-milestones).
6. Open guesses to confirm by capture are listed in PROTOCOL.md "Still to verify on hardware".

## Safety

Flash writes require one supported keyboard on firmware 1.19.7, an exclusive configuration
handle, and a verified five-slot backup. Backups record the USB serial or the Windows
configuration interface instance path when serial is unavailable. Keep other HID clients
closed. Before erase the CLI flushes the recovery command. Ambiguous delivery, an I/O
deadline or a competing client after erase stops automatic writing. Only unambiguous
failures can trigger bounded retries or rollback after all four peers verify. Backups live
under `%APPDATA%\mdapex\backups`.

## Not affiliated

Not affiliated with or endorsed by SteelSeries. "SteelSeries", "Apex" and "GG" are their
trademarks, used here only to say which hardware this works with. No SteelSeries code or files
are included.

## Licence

MIT
