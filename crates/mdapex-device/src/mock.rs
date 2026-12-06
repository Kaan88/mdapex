//! A small model of the keyboard's read-only side, for tests without hardware.
//!
//! It answers `90`, `F2`, `F5` on the output/input path and `83` flash reads on the feature path,
//! and **refuses everything else**, so a test that drives [`crate::Keyboard`] through it also
//! proves the session sent nothing but read-only reports. Fault injection: stale input queued
//! before a request, stray replies to other commands after it, an error status, a missing reply.

use std::collections::VecDeque;
use std::path::Path;
use std::time::Duration;

use mdapex_proto::command::{FEATURE_LEN, Feature, OUTPUT_LEN, Output};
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
    /// Swallow the next output request without replying.
    pub drop_next_reply: bool,
    /// Replies to other commands delivered after the next request, before its own reply.
    pub strays_after_next: Vec<Output>,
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
            drop_next_reply: false,
            strays_after_next: Vec::new(),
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
        let status = self.status();
        let r = match (request[0], request[1]) {
            (0x90, 0x00) => {
                let mut r = reply(&[0x90, status]);
                let fw = self.firmware.as_bytes();
                r[2..2 + fw.len()].copy_from_slice(fw);
                r
            }
            (0xF2, 0x00) => reply(&[0xF2, status, self.layout]),
            (0xF5, 0x00) => reply(&[0xF5, status, self.region]),
            (c, _) => return Err(Error::Hid(format!("mock: refuses output command {c:02x}"))),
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
        let size = u16::from_le_bytes([report[3], report[4]]) as usize;
        let offset = u32::from_le_bytes([report[5], report[6], report[7], report[8]]) as usize;
        let slot = Slot::ALL.into_iter().find(|s| *s as u8 == report[2]);
        match (report[0], report[1], slot) {
            (0x83, 0x01, Some(slot))
                if size == CHUNK_LEN && offset.is_multiple_of(CHUNK_LEN) && offset + size <= IMAGE_LEN =>
            {
                self.pending_read = Some((slot, offset));
                Ok(())
            }
            _ => Err(Error::Hid(format!("mock: refuses feature report {:02x?}", &report[..9]))),
        }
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
