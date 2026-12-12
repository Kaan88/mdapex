//! Read-only listener: prints every input report the keyboard's vendor collections send.
//!
//! It never writes. No output, feature-set or feature-get report is sent; it only calls
//! `read_timeout` on each vendor collection (usage page >= 0xFF00) of 1038:1628.
//!
//!     cargo run -p mdapex-device --example listen -- [seconds]   (default 60)
//!
//! Used for DESIGN §9.5: does the 0xFFC1 event collection stream anything while the OLED
//! actuation screen is open and a key moves?

#[cfg(windows)]
use std::time::{Duration, Instant};

#[cfg(windows)]
use hidapi::HidApi;

#[cfg(windows)]
const VID: u16 = 0x1038;
#[cfg(windows)]
const PID: u16 = 0x1628;

#[cfg(windows)]
fn hex(b: &[u8]) -> String {
    b.iter()
        .map(|x| format!("{x:02x}"))
        .collect::<Vec<_>>()
        .join(" ")
}

#[cfg(not(windows))]
fn main() {
    eprintln!("error: the keyboard is only supported on Windows");
    std::process::exit(1);
}

#[cfg(windows)]
fn main() {
    let secs: u64 = std::env::args()
        .nth(1)
        .and_then(|s| s.parse().ok())
        .unwrap_or(60);
    let api = HidApi::new().expect("hidapi init");

    println!("collections of {VID:04x}:{PID:04x}:");
    for d in api
        .device_list()
        .filter(|d| d.vendor_id() == VID && d.product_id() == PID)
    {
        println!(
            "  if {} page {:04x} usage {:04x}",
            d.interface_number(),
            d.usage_page(),
            d.usage()
        );
    }

    let start = Instant::now();
    let deadline = start + Duration::from_secs(secs);
    let mut threads = Vec::new();
    for d in api
        .device_list()
        .filter(|d| d.vendor_id() == VID && d.product_id() == PID && d.usage_page() >= 0xFF00)
    {
        let label = format!("{:04x}/{:04x}", d.usage_page(), d.usage());
        let dev = match api.open_path(d.path()) {
            Ok(dev) => dev,
            Err(e) => {
                println!("  cannot open {label}: {e}");
                continue;
            }
        };
        println!("listening on {label}");
        threads.push(std::thread::spawn(move || {
            let mut buf = [0u8; 1024];
            let mut last: Vec<u8> = Vec::new();
            let mut repeats = 0u32;
            while Instant::now() < deadline {
                match dev.read_timeout(&mut buf, 100) {
                    Ok(0) => {}
                    Ok(n) => {
                        let r = &buf[..n];
                        // Trim trailing zeros for readability; keep the length.
                        let end = r.iter().rposition(|&b| b != 0).map_or(1, |i| i + 1);
                        if r == last.as_slice() {
                            repeats += 1;
                            continue;
                        }
                        if repeats > 0 {
                            println!("{label}   (previous repeated {repeats}x)");
                            repeats = 0;
                        }
                        println!(
                            "{:>8.3}s {label} n={n}: {}",
                            start.elapsed().as_secs_f64(),
                            hex(&r[..end])
                        );
                        last = r.to_vec();
                    }
                    Err(e) => {
                        println!("{label} read error: {e}");
                        break;
                    }
                }
            }
        }));
    }
    println!("listening for {secs} s. Open the OLED actuation screen and press a key slowly.\n");
    for t in threads {
        let _ = t.join();
    }
    println!("done");
}
