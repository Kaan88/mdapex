# mdapex

A small, open replacement for SteelSeries GG for the **Apex Pro TKL (2022)** keyboard
(USB `1038:1628`), written in Rust. The goal is to stop running GG in the background and still
configure the keyboard: key remaps, per-key actuation, rapid trigger, rapid tap, onboard profiles,
per-key RGB and the OLED.

**Status: early.** The protocol is documented. A read-only library and CLI (`mdapex info`, `mdapex dump`, `mdapex show`, `mdapex verify-backup`) work on the keyboard,
and so do volatile, RAM-only commands behind an explicit flag (`mdapex live --write reload | volatile-off | actuation`):
live per-key actuation and reloading the active profile. Nothing in this repository writes the keyboard's flash yet:
the flash write path exists, but only against a mock keyboard in the tests.
It talks to the keyboard on Windows only; on Linux the workspace builds and its tests run against the mock transport.

- [PROTOCOL.md](PROTOCOL.md): the USB protocol (what's confirmed by capture and what isn't yet)
- [DESIGN.md](DESIGN.md): crate layout, safety design, milestones
- [REVIEW.md](REVIEW.md): an independent review of the protocol notes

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
