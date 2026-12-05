"""Extract Apex Pro TKL profile-save transfers (report 0x03) from a USBPcap capture,
reassemble each save into one blob, and diff consecutive saves."""
import subprocess, sys
from collections import OrderedDict

TSHARK = r"C:\Program Files\Wireshark\tshark.exe"
pcap, dev = sys.argv[1], sys.argv[2] if len(sys.argv) > 2 else "4"

out = subprocess.run([TSHARK, "-r", pcap, "-Y",
    f"usb.device_address=={dev} && usb.transfer_type==2 && usb.irp_info.direction==0 && usb.setup.bRequest==9",
    "-T", "fields", "-e", "frame.time_epoch", "-e", "usb.setup.wValue", "-e", "usb.data_fragment"],
    capture_output=True, text=True).stdout

reports = []
for line in out.splitlines():
    t, wv, data = (line.split("\t") + ["", "", ""])[:3]
    if data:
        reports.append((float(t), wv, bytes.fromhex(data)))

# Group 0x03 chunks into saves: a chunk at offset 0 starts a new save.
saves, other = [], []
for t, wv, d in reports:
    if d[0] == 0x03:
        total = int.from_bytes(d[1:3], "little")  # unknown, kept for inspection
        chunk = int.from_bytes(d[3:5], "little")
        off = int.from_bytes(d[5:9], "little")
        payload = d[9:9 + chunk]
        if off == 0:
            saves.append({"t": t, "chunks": OrderedDict(), "hdr": d[:5].hex()})
        saves[-1]["chunks"][off] = payload
    else:
        other.append((t, d))

def blob(s):
    b = bytearray()
    for off, p in sorted(s["chunks"].items()):
        b[off:off + len(p)] = p
    return bytes(b)

print(f"{len(saves)} saves, {len(other)} other reports")
for t, d in other:
    print(f"  other t={t:.3f} {d[:24].hex()}")
blobs = [blob(s) for s in saves]
for i, s in enumerate(saves):
    print(f"save {i}: t={s['t']:.3f} hdr={s['hdr']} len={len(blobs[i])}")
for i in range(1, len(blobs)):
    a, b = blobs[i - 1], blobs[i]
    diffs = [j for j in range(max(len(a), len(b))) if (a[j:j+1] != b[j:j+1])]
    print(f"diff save {i-1} -> {i}: {len(diffs)} bytes")
    for j in diffs[:40]:
        print(f"   off {j:5d} (0x{j:04x}): {a[j:j+1].hex() or '--'} -> {b[j:j+1].hex() or '--'}")
for i, b in enumerate(blobs):
    open(pcap + f".save{i}.bin", "wb").write(b)
