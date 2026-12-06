//! A small model of the keyboard, for tests without hardware.
//!
//! It answers `90`, `F2`, `F5` on the output/input path and `83` flash reads on the feature path;
//! of the volatile commands it models `B2 <0..=4>` (switches the active slot, drops live
//! changes), `34 <0|1>` and the `38 61` live actuation report. Every report first goes through
//! the same allow-list validators as the HID transport ([`command::validate_output`],
//! [`command::validate_feature`]); the mock **refuses everything else**, and records every report, so tests can
//! prove a session sent nothing but what it should. Fault injection: stale input queued before a
//! request, stray replies to other commands after it, an error status, a missing reply.

use std::collections::VecDeque;
use std::path::Path;
use std::time::Duration;

use mdapex_proto::command::{self, FEATURE_LEN, Feature, OUTPUT_LEN, Output};
use mdapex_proto::flash::{CHUNK_LEN, IMAGE_LEN, Slot};

use crate::transport::{ExchangeStats, RawIo, Transport, exchange_raw, input_payload};
use crate::{Error, Result};

/// Every report the mock received, in order.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Sent {
    Output(Output),
    SetFeature(Box<Feature>),
    GetFeature,
}

pub struct MockTransport {
    slots: [Vec<u8>; 5],
    pub firmware: String,
    pub layout: u8,
    pub region: u8,
    /// Send input reports with the report ID still in front (65 bytes) instead of stripped.
    pub report_id_in_reads: bool,
    /// Status byte to answer the next request with instead of 0.
    pub next_status: Option<u8>,
    /// `(command, status)`: answer the next output report with this command byte with `status`.
    pub fail_command: Option<(u8, u8)>,
    /// Swallow the next output request without replying.
    pub drop_next_reply: bool,
    /// Replies to other commands delivered after the next request, before its own reply.
    pub strays_after_next: Vec<Output>,
    /// Active profile index (`B2` sets it). Starts at 1, like the user's keyboard.
    pub active: u8,
    /// Volatile flag (`34` sets it).
    pub volatile: bool,
    /// The last live actuation report, until the next `B2` drops it.
    pub live_actuation: Option<Box<Feature>>,
    input: VecDeque<Output>,
    pending_read: Option<(Slot, usize)>,
    sent: Vec<Sent>,
    pub stats: ExchangeStats,
}

fn reply(bytes: &[u8]) -> Output {
    let mut r = [0u8; OUTPUT_LEN];
    r[..bytes.len()].copy_from_slice(bytes);
    r
}

impl MockTransport {
    /// A keyboard whose five slots hold the given 12500-byte images.
    pub fn new(slots: [Vec<u8>; 5]) -> MockTransport {
        for s in &slots {
            assert_eq!(s.len(), IMAGE_LEN, "slot images are {IMAGE_LEN} bytes");
        }
        MockTransport {
            slots,
            firmware: "1.19.7".into(),
            layout: 1,
            region: 1,
            report_id_in_reads: false,
            next_status: None,
            fail_command: None,
            drop_next_reply: false,
            strays_after_next: Vec::new(),
            active: 1,
            volatile: false,
            live_actuation: None,
            input: VecDeque::new(),
            pending_read: None,
            sent: Vec::new(),
            stats: ExchangeStats::default(),
        }
    }

    /// Slots filled with a recognisable pattern (not valid profiles).
    pub fn synthetic() -> MockTransport {
        MockTransport::new(std::array::from_fn(|s| {
            (0..IMAGE_LEN).map(|i| (i as u32).wrapping_mul(31).wrapping_add(s as u32 * 7) as u8).collect()
        }))
    }

    /// Five slots holding minimal **valid** profiles (schema 3 / 8, CRC correct), every analog
    /// key at 1.8 mm, named `mock 0` .. `mock 4`. For tests that need slots to parse without the
    /// private fixtures.
    pub fn valid_profiles() -> MockTransport {
        use mdapex_proto::profile::{CRC_OFFSET, PROFILE_LEN};
        MockTransport::new(std::array::from_fn(|n| {
            let mut p = vec![0u8; PROFILE_LEN];
            p[0..4].copy_from_slice(&3u32.to_le_bytes());
            p[4..10].copy_from_slice(format!("mock {n}").as_bytes());
            p[1080..1084].copy_from_slice(&8u32.to_le_bytes());
            p[1084..1154].fill(47); // sensitivity_h, 1.8 mm
            p[1154..1224].fill(42); // sensitivity_l
            let crc = mdapex_proto::crc::stm32_crc(&p[..CRC_OFFSET]).expect("whole words");
            p[CRC_OFFSET..].copy_from_slice(&crc.to_le_bytes());
            p.resize(IMAGE_LEN, 0xFF);
            p
        }))
    }

    /// Slots read from `dir/slot_80.bin` .. `slot_84.bin`; `None` if any is missing.
    pub fn from_fixtures(dir: &Path) -> Option<MockTransport> {
        let slots: Vec<Vec<u8>> = Slot::ALL
            .iter()
            .map(|s| std::fs::read(dir.join(format!("slot_{:02x}.bin", *s as u8))).ok())
            .collect::<Option<_>>()?;
        Some(MockTransport::new(slots.try_into().ok()?))
    }

    pub fn slot(&self, slot: Slot) -> &[u8] {
        &self.slots[slot.index() as usize]
    }

    /// Queue an input report that is waiting before the next request (a stale reply).
    pub fn queue_stale(&mut self, report: Output) {
        self.input.push_back(report);
    }

    pub fn sent(&self) -> &[Sent] {
        &self.sent
    }

    fn status(&mut self) -> u8 {
        self.next_status.take().unwrap_or(0)
    }

    fn answer(&mut self, request: &Output) -> Result<Option<Output>> {
        command::validate_output(request).map_err(Error::Refused)?;
        let status = match self.fail_command {
            Some((c, s)) if c == request[0] => {
                self.fail_command = None;
                s
            }
            _ => self.status(),
        };
        let r = match (request[0], request[1]) {
            (0x90, 0x00) => {
                let mut r = reply(&[0x90, status]);
                let fw = self.firmware.as_bytes();
                r[2..2 + fw.len()].copy_from_slice(fw);
                r
            }
            (0xF2, 0x00) => reply(&[0xF2, status, self.layout]),
            (0xF5, 0x00) => reply(&[0xF5, status, self.region]),
            (0xB2, idx) => {
                if status == 0 {
                    self.active = idx;
                    self.live_actuation = None;
                }
                reply(&[0xB2, status, idx])
            }
            (0x34, v) => {
                if status == 0 {
                    self.volatile = v == 1;
                }
                reply(&[0x34, status])
            }
            _ => {
                return Err(Error::Hid(format!("mock: refuses output report {:02x?}", &request[..4])));
            }
        };
        if std::mem::take(&mut self.drop_next_reply) {
            return Ok(None);
        }
        Ok(Some(r))
    }
}

struct Io<'a>(&'a mut MockTransport);

impl RawIo for Io<'_> {
    fn write_output(&mut self, report: &[u8; OUTPUT_LEN + 1]) -> Result<()> {
        if report[0] != 0 {
            return Err(Error::Hid("mock: report ID must be 0".into()));
        }
        let request: Output = report[1..].try_into().expect("65 - 1");
        self.0.sent.push(Sent::Output(request));
        let answer = self.0.answer(&request)?;
        let strays = std::mem::take(&mut self.0.strays_after_next);
        self.0.input.extend(strays);
        self.0.input.extend(answer);
        Ok(())
    }

    fn read_input(&mut self, buf: &mut [u8; OUTPUT_LEN + 1], _timeout_ms: i32) -> Result<usize> {
        let Some(r) = self.0.input.pop_front() else { return Ok(0) };
        if self.0.report_id_in_reads {
            buf[0] = 0;
            buf[1..].copy_from_slice(&r);
            Ok(OUTPUT_LEN + 1)
        } else {
            buf[..OUTPUT_LEN].copy_from_slice(&r);
            Ok(OUTPUT_LEN)
        }
    }
}

impl crate::transport::sealed::Sealed for MockTransport {}

impl Transport for MockTransport {
    fn exchange(&mut self, request: &Output) -> Result<Output> {
        let mut stats = ExchangeStats::default();
        let r = exchange_raw(&mut Io(self), request, Duration::from_millis(20), &mut stats);
        self.stats = stats;
        // Make sure the shared payload logic agrees with what the mock produced.
        if let Ok(reply) = &r {
            let mut buf = [0u8; OUTPUT_LEN + 1];
            buf[..OUTPUT_LEN].copy_from_slice(reply);
            debug_assert_eq!(input_payload(&buf, OUTPUT_LEN).ok().as_ref(), Some(reply));
        }
        r
    }

    fn set_feature(&mut self, report: &Feature) -> Result<()> {
        self.sent.push(Sent::SetFeature(Box::new(*report)));
        command::validate_feature(report).map_err(Error::Refused)?;
        if report[0] == 0x38 {
            self.live_actuation = Some(Box::new(*report));
            return Ok(());
        }
        let offset = u32::from_le_bytes([report[5], report[6], report[7], report[8]]) as usize;
        let slot = Slot::ALL.into_iter().find(|s| *s as u8 == report[2]).expect("validated");
        self.pending_read = Some((slot, offset));
        Ok(())
    }

    fn get_feature(&mut self) -> Result<Feature> {
        self.sent.push(Sent::GetFeature);
        let Some((slot, offset)) = self.pending_read.take() else {
            return Err(Error::Hid("mock: GET_REPORT without a read request".into()));
        };
        let mut r = [0u8; FEATURE_LEN];
        r[0] = 0x83;
        r[1] = self.status();
        r[2..2 + CHUNK_LEN].copy_from_slice(&self.slot(slot)[offset..offset + CHUNK_LEN]);
        Ok(r)
    }
}
