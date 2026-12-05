"""Reassemble onboard profile reads (83 request -> GET_REPORT reply) from a USBPcap capture,
verify the STM32 CRC of each slot and write captures/slot_<fs>.bin. Read-only analysis."""
import subprocess, sys, struct

TSHARK = r"C:\Program Files\Wireshark\tshark.exe"
pcap, dev = sys.argv[1], sys.argv[2] if len(sys.argv) > 2 else "4"
CRC_OFF, CHUNK = 12320, 500

def stm32_crc(data, crc=0xFFFFFFFF):
    for (w,) in struct.iter_unpack("<I", data):
        crc ^= w
        for _ in range(32):
            crc = ((crc << 1) ^ 0x04C11DB7) & 0xFFFFFFFF if crc & 0x80000000 else (crc << 1) & 0xFFFFFFFF
    return crc

out = subprocess.run([TSHARK, "-r", pcap, "-Y",
    f"usb.device_address=={dev} && usb.transfer_type==2 && (usb.data_fragment || usbhid.data)",
    "-T", "fields", "-e", "usb.irp_info.direction", "-e", "usb.data_fragment", "-e", "usbhid.data"],
    capture_output=True, text=True).stdout

pending, slots, statuses = None, {}, {}
for line in out.splitlines():
    direction, frag, resp = (line.split("\t") + ["", "", ""])[:3]
    data = bytes.fromhex(frag or resp) if (frag or resp) else b""
    if direction == "0x00" and data[:2] == b"\x83\x01":       # read request
        fs = data[2]; size = int.from_bytes(data[3:5], "little"); off = int.from_bytes(data[5:9], "little")
        pending = (fs, size, off)
    elif direction == "0x01" and data[:1] == b"\x83" and pending:  # reply
        fs, size, off = pending
        statuses.setdefault(fs, set()).add(data[1])
        slots.setdefault(fs, {})[off] = data[2:2 + size]
        pending = None

for fs in sorted(slots):
    chunks = slots[fs]
    blob = bytearray()
    for off in sorted(chunks):
        blob[off:off + len(chunks[off])] = chunks[off]
    name = bytes(blob[4:28]).split(b"\0")[0].decode(errors="replace")
    ok = len(blob) >= CRC_OFF + 4 and stm32_crc(bytes(blob[:CRC_OFF])) == int.from_bytes(blob[CRC_OFF:CRC_OFF + 4], "little")
    print(f"fs 0x{fs:02x}: {len(chunks)} chunks, {len(blob)} bytes, schema={int.from_bytes(blob[0:4],'little')}, "
          f"name={name!r}, status bytes={sorted(statuses[fs])}, CRC {'OK' if ok else 'BAD'}")
    open(pcap.rsplit("\\", 1)[0] + f"\\slot_{fs:02x}.bin", "wb").write(blob)
