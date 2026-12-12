# mdapex

A small, open replacement for SteelSeries GG for the **Apex Pro TKL (2022)** keyboard
(USB `1038:1628`), written in Rust. The goal is to stop running GG in the background and still
configure the keyboard: key remaps, per-key actuation, rapid trigger, rapid tap, onboard profiles,
per-key RGB and the OLED.

**M3b passed on hardware on 2026-12-13 (firmware 1.19.7).** The CLI supports read-only `info`,
`dump`, `show`, and `verify-backup`. Hardware tests have confirmed RAM-only actuation, OLED
direct write and restore, and single-key RGB under `mdapex live --write`. All five onboard slots
were byte-identical after the OLED phase and after replug. The flash write path runs against a
mock keyboard in tests.
It talks to the keyboard on Windows only; on Linux the workspace builds and its tests run against the mock transport.

- [PROTOCOL.md](PROTOCOL.md): the USB protocol (what's confirmed by capture and what isn't yet)
- [DESIGN.md](DESIGN.md): crate layout, safety design, milestones
- [REVIEW.md](REVIEW.md): an independent review of the protocol notes
- [M3b hardware test plan](docs/m3b-test-plan.md)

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

## Next on the PC

What is left needs the keyboard, Windows or private dumps. To pick up:

1. `git checkout main && git pull`, then `cargo test --workspace` (also what CI runs).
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
5. The next hardware milestone in DESIGN.md section 8 is M4 (identity rewrite of the active slot: needs
   `02`, `03`, `B1` added to the HID allow-list and a HID constructor for `FlashWriter`, done
   together with a capture of the erase reply), then M5, M6.
6. Open guesses to confirm by capture are listed in PROTOCOL.md "Still to verify on hardware".

## Safety

Writing to the keyboard's flash goes through a gate: all five onboard profiles are backed up
first, and every write is followed by a read-back check. Firmware update, the bootloader and the
region-write command are deliberately not implemented. This is unofficial software: use it at
your own risk.

## Not affiliated

Not affiliated with or endorsed by SteelSeries. "SteelSeries", "Apex" and "GG" are their
trademarks, used here only to say which hardware this works with. No SteelSeries code or files
are included.

## Licence

MIT
