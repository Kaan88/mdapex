//! A small model of the keyboard, for tests without hardware.
//!
//! It answers `90`, `F2`, `F5` on the output/input path and `83` flash reads on the feature path;
//! of the volatile commands it models `B2 <0..=4>` (switches the active slot, drops live
//! changes), `34 <0|1>` and the `38 61` live actuation report. It records OLED and RGB direct
//! reports and answers their output commands. Every report first goes through
//! the same allow-list validators as the HID transport ([`command::validate_output`],
//! [`command::validate_feature`]); the mock **refuses everything else**, and records every report, so tests can
//! prove a session sent nothing but what it should. Fault injection: stale input queued before a
//! request, stray replies to other commands after it, an error status, a missing reply.
//!
//! The mock also models the profile-slot flash write (`02` erase, `03` chunk, `B1` validate),
//! through the same separate allow-list as checked HID. [`WriteFault`]s inject failures into
//! that path. The model is an assumption where
//! the hardware was not observed: an erased slot reads as `0xFF`, and `B1` answers a non-zero
//! status for a slot that does not parse.

use std::collections::VecDeque;
use std::path::Path;
use std::time::Duration;

use mdapex_proto::command::{self, FEATURE_LEN, Feature, OUTPUT_LEN, Output};
use mdapex_proto::flash::{CHUNK_LEN, IMAGE_LEN, Slot};
use mdapex_proto::profile::Profile;

use crate::guard::{self, ProcessProbe};
use crate::transport::{
    ExchangeOptions, ExchangeStats, RawIo, ReplyPolicy, Transport, exchange_raw, exchange_raw_with,
    input_payload, reject_pending_flash_input, require_quiet_raw, require_verification_quiet_raw,
};
use crate::write::FlashPermit;
use crate::{Error, Result};

/// Every report the mock received, in order.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Sent {
    Output(Output),
    SetFeature(Box<Feature>),
    GetFeature,
}

/// A failure injected into one flash write, from its erase to its `B1`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum WriteFault {
    /// This write goes through.
    None,
    /// The erase answers with this status (and erases nothing).
    EraseStatus(u8),
    /// The erase happens but its reply never comes.
    DropEraseReply,
    /// The acknowledgement would arrive after a subsequent erase's input drain.
    LateEraseReply,
    EraseSendError,
    /// The `n`th chunk (0..25) fails in the HID layer and is not stored.
    FailChunk(usize),
    /// The `n`th chunk is stored with one byte flipped.
    CorruptChunk(usize),
    /// The `n`th chunk is stored with one byte flipped and `B1` does not notice (answers OK):
    /// what `B1` really checks is unknown, so only the read-back can be relied on to catch it.
    CorruptChunkUnnoticed(usize),
    /// `B1` answers with this status.
    ValidateStatus(u8),
    DropValidateReply,
    ValidateSendError,
    ReadBackDeadline,
    WrongReadBackOpcode,
    InterruptDuringVerification,
    InterruptAtVerificationEnd,
    /// The `n`th chunk is refused before it is sent (as an allow-list would), after the erase.
    RefuseChunk(usize),
    RefuseChunkAndChangePeer {
        chunk: usize,
        peer: Slot,
    },
    /// An unrelated slot changes just before B1 answers.
    ChangeOtherSlot(Slot),
    /// B1 reports success despite corruption of the target and a peer.
    ChangeTargetAndPeer(Slot),
    /// A failed target read-back is accompanied by a peer read error.
    ChangeTargetAndFailPeerRead(Slot),
}

/// A read-only 83 transaction failure for one slot.
#[derive(Clone, Copy, Debug)]
pub enum ReadFault {
    Set,
    Get,
    Status(u8),
    Deadline,
    WrongOpcode(u8),
    WrongReportId { got: u8, after_chunks: usize },
}

/// Fail the selected verification input poll, counted from one.
pub enum VerificationFault {
    Interrupt(Output),
    Deadline,
}

pub struct MockTransport {
    slots: [Vec<u8>; 5],
    pub firmware: String,
    pub unit_id: String,
    pub require_identity_baseline: bool,
    pub flash_closed: bool,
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
    /// Input delivered after the next output's reply.
    pub trailing_after_next: Vec<Output>,
    /// Input delivered when the next valid direct OLED or RGB feature report is sent.
    pub input_after_live_feature: Vec<Output>,
    /// Active profile index (`B2` sets it). Starts at 1, like the user's keyboard.
    pub active: u8,
    /// Volatile flag (`34` sets it).
    pub volatile: bool,
    /// The last live actuation report, until the next `B2` drops it.
    pub live_actuation: Option<Box<Feature>>,
    /// Faults for the next flash writes, one per erase, in order; an empty queue means no fault.
    pub write_faults: VecDeque<WriteFault>,
    /// The reply timeout the last erase (`02`) was sent with.
    pub erase_timeout: Option<Duration>,
    /// Read faults by slot, active until cleared or the mock finishes writing that slot.
    pub read_faults: [Option<ReadFault>; 5],
    pub input_during_quiet: Option<Output>,
    pub quiet_periods: Vec<Duration>,
    pub verification_polls: Vec<Duration>,
    pub verification_fault: Option<(usize, VerificationFault)>,
    /// The fault of the write in progress.
    fault: WriteFault,
    chunks_seen: usize,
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
    fn slot_of_file(file: u8) -> Slot {
        Slot::ALL
            .into_iter()
            .find(|s| *s as u8 == file)
            .expect("validated")
    }

    /// `02` erase and `B1` validate. Returns `None` when the reply is to be swallowed.
    fn answer_write(&mut self, request: &Output) -> Option<Output> {
        match request[0] {
            0x02 => {
                self.fault = self.write_faults.pop_front().unwrap_or(WriteFault::None);
                self.chunks_seen = 0;
                if let WriteFault::EraseStatus(s) = self.fault {
                    return Some(reply(&[0x02, s]));
                }
                let slot = Self::slot_of_file(request[2]);
                self.slots[slot.index() as usize] = vec![0xFF; IMAGE_LEN];
                if matches!(
                    self.fault,
                    WriteFault::DropEraseReply | WriteFault::LateEraseReply
                ) {
                    return None;
                }
                Some(reply(&[0x02, 0]))
            }
            _ => {
                if let WriteFault::ValidateStatus(s) = self.fault {
                    return Some(reply(&[0xB1, s, 0xA5, 0x5A]));
                }
                if self.fault == WriteFault::DropValidateReply {
                    return None;
                }
                let slot = Slot::from_index(request[1]).expect("validated");
                if self.fault == WriteFault::ReadBackDeadline {
                    self.read_faults[slot.index() as usize] = Some(ReadFault::Deadline);
                }
                if self.fault == WriteFault::WrongReadBackOpcode {
                    self.read_faults[slot.index() as usize] = Some(ReadFault::WrongOpcode(0x90));
                }
                let blind = matches!(self.fault, WriteFault::CorruptChunkUnnoticed(_));
                if let WriteFault::ChangeOtherSlot(other) = self.fault {
                    self.slots[other.index() as usize][0] ^= 1;
                }
                match self.fault {
                    WriteFault::ChangeTargetAndPeer(other) => {
                        self.slots[other.index() as usize][0] ^= 1
                    }
                    WriteFault::ChangeTargetAndFailPeerRead(other) => {
                        self.read_faults[other.index() as usize] = Some(ReadFault::Get);
                    }
                    _ => {}
                }
                if matches!(
                    self.fault,
                    WriteFault::ChangeTargetAndPeer(_) | WriteFault::ChangeTargetAndFailPeerRead(_)
                ) {
                    self.slots[slot.index() as usize][0] ^= 1;
                    return Some(reply(&[0xB1, 0, 1, 1]));
                }
                match Profile::parse(self.slot(slot)) {
                    Err(_) if !blind => Some(reply(&[0xB1, 0x01])),
                    _ => Some(reply(&[0xB1, 0, 1, 1])),
                }
            }
        }
    }

    /// A keyboard whose five slots hold the given 12500-byte images.
    pub fn new(slots: [Vec<u8>; 5]) -> MockTransport {
        for s in &slots {
            assert_eq!(s.len(), IMAGE_LEN, "slot images are {IMAGE_LEN} bytes");
        }
        MockTransport {
            slots,
            firmware: "1.19.7".into(),
            unit_id: "serial:mock-unit".into(),
            require_identity_baseline: false,
            flash_closed: false,
            layout: 1,
            region: 1,
            report_id_in_reads: false,
            next_status: None,
            fail_command: None,
            drop_next_reply: false,
            strays_after_next: Vec::new(),
            trailing_after_next: Vec::new(),
            input_after_live_feature: Vec::new(),
            active: 1,
            volatile: false,
            live_actuation: None,
            write_faults: VecDeque::new(),
            erase_timeout: None,
            read_faults: [None; 5],
            input_during_quiet: None,
            quiet_periods: Vec::new(),
            verification_polls: Vec::new(),
            verification_fault: None,
            fault: WriteFault::None,
            chunks_seen: 0,
            input: VecDeque::new(),
            pending_read: None,
            sent: Vec::new(),
            stats: ExchangeStats::default(),
        }
    }

    /// Slots filled with a recognisable pattern (not valid profiles).
    pub fn synthetic() -> MockTransport {
        MockTransport::new(std::array::from_fn(|s| {
            (0..IMAGE_LEN)
                .map(|i| (i as u32).wrapping_mul(31).wrapping_add(s as u32 * 7) as u8)
                .collect()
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

    /// Replace a slot's image directly, as if other software (GG) had saved to it.
    pub fn set_slot(&mut self, slot: Slot, image: Vec<u8>) {
        assert_eq!(image.len(), IMAGE_LEN, "slot images are {IMAGE_LEN} bytes");
        self.slots[slot.index() as usize] = image;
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

    /// Number of erases received so far (one per write attempt).
    pub fn erases(&self) -> usize {
        self.sent
            .iter()
            .filter(|s| matches!(s, Sent::Output(r) if r[0] == 0x02))
            .count()
    }

    fn answer(&mut self, request: &Output) -> Result<Option<Output>> {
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
            (0x1F, 0x82) => reply(&[0x1F, status, 0x82]),
            (0x41, 0x00) => reply(&[0x41, status]),
            _ => {
                return Err(Error::Hid(format!(
                    "mock: refuses output report {:02x?}",
                    &request[..4]
                )));
            }
        };
        if std::mem::take(&mut self.drop_next_reply) {
            return Ok(None);
        }
        Ok(Some(r))
    }
}

struct Io<'a>(&'a mut MockTransport, Option<ProcessProbe>);

impl Io<'_> {
    fn send(&mut self, request: &Output, flash: bool) -> Result<()> {
        if let Some(probe) = self.1 {
            guard::require_no_steelseries(probe)?;
        }
        if flash {
            reject_pending_flash_input(self, request[0])?;
        }
        self.0.sent.push(Sent::Output(*request));
        let answer = if flash {
            let late_erase = request[0] == 0x02 && self.0.fault == WriteFault::LateEraseReply;
            let answer = self.0.answer_write(request);
            if matches!(
                (request[0], self.0.fault),
                (0x02, WriteFault::EraseSendError) | (0xB1, WriteFault::ValidateSendError)
            ) {
                return Err(Error::Hid("mock: flash output completion unknown".into()));
            }
            if late_erase {
                self.0.input.push_back(reply(&[0x02, 0]));
            }
            answer
        } else {
            self.0.answer(request)?
        };
        let strays = std::mem::take(&mut self.0.strays_after_next);
        self.0.input.extend(strays);
        self.0.input.extend(answer);
        self.0.input.extend(self.0.trailing_after_next.drain(..));
        Ok(())
    }
}

impl RawIo for Io<'_> {
    fn write_output(&mut self, request: &Output) -> Result<()> {
        command::validate_output(request).map_err(Error::Refused)?;
        self.send(request, false)
    }

    fn read_input(&mut self, buf: &mut [u8; OUTPUT_LEN + 1], _timeout_ms: i32) -> Result<usize> {
        let Some(r) = self.0.input.pop_front() else {
            return Ok(0);
        };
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

impl crate::transport::sealed::Sealed for MockTransport {
    fn unit_id(&self) -> Option<&str> {
        Some(&self.unit_id)
    }

    fn close_flash(&mut self) {
        self.flash_closed = true;
    }

    fn requires_identity_baseline(&self) -> bool {
        self.require_identity_baseline
    }

    fn require_verification_quiet(&mut self, duration: Duration) -> Result<()> {
        self.verification_polls.push(duration);
        if self
            .verification_fault
            .as_ref()
            .is_some_and(|(poll, _)| *poll == self.verification_polls.len())
        {
            match self.verification_fault.take().unwrap().1 {
                VerificationFault::Interrupt(packet) => self.input.push_back(packet),
                VerificationFault::Deadline => {
                    return Err(Error::HidDeadline {
                        operation: "input ReadFile",
                        completion: "mock: ambiguous input cancellation".into(),
                        completed_bytes: None,
                    });
                }
            }
        }
        if !duration.is_zero() && self.fault == WriteFault::InterruptAtVerificationEnd {
            self.input.push_back(reply(&[0xB1, 0, 0xAB, 0xCD]));
        }
        require_verification_quiet_raw(&mut Io(self, None), Duration::ZERO)
    }

    fn require_flash_quiet(&mut self, duration: Duration) -> Result<()> {
        self.quiet_periods.push(duration);
        self.input.extend(self.input_during_quiet.take());
        require_quiet_raw(&mut Io(self, None), Duration::ZERO)
    }

    fn exchange_flash(
        &mut self,
        permit: &FlashPermit,
        request: &Output,
        timeout: Option<Duration>,
    ) -> Result<Output> {
        self.stats = ExchangeStats::default();
        permit.validate_output(request)?;
        if request[0] == 0x02 {
            self.erase_timeout = timeout;
        }
        let mut stats = ExchangeStats::default();
        // Cap the timeout for dropped replies so mock tests stay fast.
        let result = exchange_raw_with(
            &mut Io(self, Some(permit.mock_probe())),
            request,
            Duration::from_millis(20),
            ReplyPolicy::Flash,
            &mut stats,
            |io, request| io.send(request, true),
        );
        self.stats = stats;
        result
    }

    fn set_flash_feature(&mut self, permit: &FlashPermit, report: &Feature) -> Result<()> {
        self.stats = ExchangeStats::default();
        permit.validate_feature(report)?;
        guard::require_no_steelseries(permit.mock_probe())?;
        reject_pending_flash_input(&mut Io(self, None), report[0])?;
        let n = self.chunks_seen;
        if let WriteFault::RefuseChunkAndChangePeer { chunk, peer } = self.fault
            && chunk == n
        {
            self.slots[peer.index() as usize][0] ^= 1;
            return Err(Error::Refused(format!("mock: chunk {n} refused")));
        }
        if self.fault == WriteFault::RefuseChunk(n) {
            return Err(Error::Refused(format!("mock: chunk {n} refused")));
        }
        self.sent.push(Sent::SetFeature(Box::new(*report)));
        self.chunks_seen += 1;
        if self.fault == WriteFault::FailChunk(n) {
            return Err(Error::Hid(format!("mock: chunk {n} failed")));
        }
        let offset = u32::from_le_bytes([report[5], report[6], report[7], report[8]]) as usize;
        let slot = Self::slot_of_file(report[2]);
        let dst = &mut self.slots[slot.index() as usize][offset..offset + CHUNK_LEN];
        dst.copy_from_slice(&report[9..9 + CHUNK_LEN]);
        if offset + CHUNK_LEN == IMAGE_LEN {
            self.read_faults[slot.index() as usize] = None;
        }
        if self.fault == WriteFault::CorruptChunk(n)
            || self.fault == WriteFault::CorruptChunkUnnoticed(n)
        {
            dst[17] ^= 0x40;
        }
        Ok(())
    }
}

impl Transport for MockTransport {
    /// The mock answers at once, so the timeout only bounds a dropped reply.
    fn exchange_checked(&mut self, request: &Output, options: ExchangeOptions) -> Result<Output> {
        let timeout = options.timeout.unwrap_or(Duration::from_millis(20));
        let mut stats = ExchangeStats::default();
        // A dropped reply costs the real timeout on hardware; cap it so tests stay fast.
        let r = exchange_raw(
            &mut Io(self, options.probe),
            request,
            timeout.min(Duration::from_millis(20)),
            options.observe_trailing,
            &mut stats,
        );
        self.stats = stats;
        // Make sure the shared payload logic agrees with what the mock produced.
        if let Ok(reply) = &r {
            let mut buf = [0u8; OUTPUT_LEN + 1];
            buf[..OUTPUT_LEN].copy_from_slice(reply);
            debug_assert_eq!(input_payload(&buf, OUTPUT_LEN).ok().as_ref(), Some(reply));
        }
        r
    }

    fn set_feature_checked(&mut self, report: &Feature, probe: Option<ProcessProbe>) -> Result<()> {
        self.stats = ExchangeStats::default();
        command::validate_feature(report).map_err(Error::Refused)?;
        if let Some(probe) = probe {
            guard::require_no_steelseries(probe)?;
        }
        self.sent.push(Sent::SetFeature(Box::new(*report)));
        match report[0] {
            0x38 => self.live_actuation = Some(Box::new(*report)),
            0x1F | 0x40 => self.input.extend(self.input_after_live_feature.drain(..)),
            0x83 => {
                let offset =
                    u32::from_le_bytes([report[5], report[6], report[7], report[8]]) as usize;
                let slot = Self::slot_of_file(report[2]);
                if matches!(
                    self.read_faults[slot.index() as usize],
                    Some(ReadFault::Set)
                ) {
                    return Err(Error::Hid("mock: slot SET_REPORT failed".into()));
                }
                self.pending_read = Some((slot, offset));
            }
            _ => unreachable!("validated feature report"),
        }
        Ok(())
    }

    fn get_feature(&mut self) -> Result<Feature> {
        self.sent.push(Sent::GetFeature);
        let Some((slot, offset)) = self.pending_read.take() else {
            return Err(Error::Hid("mock: GET_REPORT without a read request".into()));
        };
        let mut r = [0u8; FEATURE_LEN];
        r[0] = 0x83;
        let fault = &mut self.read_faults[slot.index() as usize];
        r[1] = match *fault {
            Some(ReadFault::Get) => return Err(Error::Hid("mock: slot GET_REPORT failed".into())),
            Some(ReadFault::Status(status)) => status,
            Some(ReadFault::WrongOpcode(opcode)) => {
                r[0] = opcode;
                0
            }
            Some(ReadFault::WrongReportId {
                got,
                after_chunks: 0,
            }) => {
                return Err(Error::UnexpectedFeatureReportId { got });
            }
            Some(ReadFault::WrongReportId { got, after_chunks }) => {
                *fault = Some(ReadFault::WrongReportId {
                    got,
                    after_chunks: after_chunks - 1,
                });
                self.status()
            }
            Some(ReadFault::Deadline) => {
                return Err(Error::HidDeadline {
                    operation: "feature GET",
                    completion: "mock cancellation completed".into(),
                    completed_bytes: None,
                });
            }
            _ => self.status(),
        };
        r[2..2 + CHUNK_LEN].copy_from_slice(&self.slot(slot)[offset..offset + CHUNK_LEN]);
        if self.fault == WriteFault::InterruptDuringVerification {
            self.input.push_back(reply(&[0x90, 0, 0xAB, 0xCD]));
        }
        Ok(r)
    }

    fn last_exchange(&self) -> &ExchangeStats {
        &self.stats
    }
}
