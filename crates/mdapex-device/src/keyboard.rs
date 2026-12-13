//! A read-only session with the keyboard. Commands that change state live in
//! [`crate::live::LiveKeyboard`], a separate type that wraps this one behind the write gate.

use std::time::{Duration, Instant};

use mdapex_proto::command;
use mdapex_proto::flash::{CHUNK_LEN, IMAGE_LEN, Slot, chunk_offsets};

#[cfg(windows)]
use crate::HidTransport;
use crate::guard::ProcessProbe;
use crate::transport::ExchangeOptions;
use crate::write::FlashPermit;
#[cfg(windows)]
use crate::write_lock::WriteLock;
use crate::{Result, Transport};

/// Minimum gaps between reports. GG's HIDCONFIG asks for 13 ms between flash feature reports
/// (15 ms observed at start-up) and 10 ms between ordinary commands.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Pacing {
    pub feature_gap: Duration,
    pub command_gap: Duration,
}

impl Pacing {
    pub const HARDWARE: Pacing = Pacing {
        feature_gap: Duration::from_millis(15),
        command_gap: Duration::from_millis(10),
    };
    /// For mocks.
    pub const NONE: Pacing = Pacing {
        feature_gap: Duration::ZERO,
        command_gap: Duration::ZERO,
    };
}

/// The keyboard, through some [`Transport`]. One owner, no concurrent access.
pub struct Keyboard<T: Transport> {
    transport: T,
    pacing: Pacing,
    last_feature: Option<Instant>,
    last_command: Option<Instant>,
}

#[cfg(windows)]
impl Keyboard<HidTransport> {
    /// Open the real keyboard with hardware pacing.
    pub fn open() -> Result<Self> {
        WriteLock::open_session(WriteLock::acquire, |lock| {
            Ok(Keyboard::new(
                HidTransport::open(lock, false)?,
                Pacing::HARDWARE,
            ))
        })
    }
}

fn wait_since(last: Option<Instant>, gap: Duration) {
    if let Some(t) = last {
        let left = gap.saturating_sub(t.elapsed());
        if !left.is_zero() {
            std::thread::sleep(left);
        }
    }
}

impl Keyboard<crate::MockTransport> {
    /// The mock, for fault injection in tests. Only on the mock: on real hardware every report
    /// goes through the session methods.
    pub fn transport_mut(&mut self) -> &mut crate::MockTransport {
        &mut self.transport
    }

    /// Give up the session and keep the mock (to inspect what it received). Mock only: the HID
    /// transport is never handed out, so nothing can bypass the session methods and the gate.
    pub fn into_transport(self) -> crate::MockTransport {
        self.transport
    }
}

impl<T: Transport> Keyboard<T> {
    /// Unit serial when available, otherwise the configuration device instance path.
    pub fn unit_id(&self) -> Option<&str> {
        self.transport.unit_id()
    }

    pub(crate) fn close_flash(&mut self) {
        self.transport.close_flash();
    }

    pub(crate) fn require_flash_quiet(&mut self, duration: Duration) -> Result<()> {
        self.transport.require_flash_quiet(duration)
    }

    pub(crate) fn require_verification_quiet(&mut self, duration: Duration) -> Result<()> {
        self.transport.require_verification_quiet(duration)
    }

    pub fn new(transport: T, pacing: Pacing) -> Self {
        Keyboard {
            transport,
            pacing,
            last_feature: None,
            last_command: None,
        }
    }

    pub fn transport(&self) -> &T {
        &self.transport
    }

    /// Output report and its reply. Crate-private: the read-only methods below and
    /// [`crate::LiveKeyboard`] are the only callers, each with a fixed builder.
    pub(crate) fn exchange(&mut self, request: &command::Output) -> Result<command::Output> {
        self.exchange_checked(request, ExchangeOptions::default())
    }

    pub(crate) fn exchange_checked(
        &mut self,
        request: &command::Output,
        options: ExchangeOptions,
    ) -> Result<command::Output> {
        self.wait_to_send(self.pacing.command_gap);
        let r = self.transport.exchange_checked(request, options);
        self.last_command = Some(Instant::now());
        r
    }

    pub(crate) fn exchange_flash(
        &mut self,
        permit: &FlashPermit,
        request: &command::Output,
        timeout: Option<Duration>,
    ) -> Result<command::Output> {
        self.wait_to_send(self.pacing.command_gap);
        let result = self.transport.exchange_flash(permit, request, timeout);
        self.last_command = Some(Instant::now());
        result
    }

    pub(crate) fn set_flash_feature(
        &mut self,
        permit: &FlashPermit,
        report: &command::Feature,
    ) -> Result<()> {
        // Also pace the first chunk after the erase reply.
        self.wait_to_send(self.pacing.feature_gap);
        let result = self.transport.set_flash_feature(permit, report);
        self.last_feature = Some(Instant::now());
        result
    }

    fn wait_to_send(&self, command_gap: Duration) {
        wait_since(self.last_command, command_gap);
        wait_since(self.last_feature, self.pacing.feature_gap);
    }

    /// Feature SET. Crate-private, like [`Keyboard::exchange`].
    pub(crate) fn set_feature(&mut self, report: &command::Feature) -> Result<()> {
        self.set_feature_checked(report, None)
    }

    pub(crate) fn set_feature_checked(
        &mut self,
        report: &command::Feature,
        probe: Option<ProcessProbe>,
    ) -> Result<()> {
        self.wait_to_send(self.pacing.command_gap);
        let r = self.transport.set_feature_checked(report, probe);
        self.last_feature = Some(Instant::now());
        r
    }

    fn get_feature(&mut self) -> Result<command::Feature> {
        wait_since(self.last_feature, self.pacing.feature_gap);
        let r = self.transport.get_feature();
        self.last_feature = Some(Instant::now());
        r
    }

    /// Firmware version string, e.g. `1.19.7` (`90 00`).
    pub fn firmware_version(&mut self) -> Result<String> {
        self.firmware_version_observed(false)
    }

    pub(crate) fn firmware_version_observed(&mut self, observe_trailing: bool) -> Result<String> {
        let reply = self.exchange_checked(
            &command::fw_version(),
            ExchangeOptions {
                observe_trailing,
                ..Default::default()
            },
        )?;
        Ok(command::parse_fw_version(&reply)?)
    }

    /// Layout id (`F2 00`).
    pub fn layout(&mut self) -> Result<u8> {
        let reply = self.exchange(&command::read_layout())?;
        Ok(command::parse_layout(&reply)?)
    }

    /// Region id (`F5 00`).
    pub fn region(&mut self) -> Result<u8> {
        let reply = self.exchange(&command::read_region())?;
        Ok(command::parse_region(&reply)?)
    }

    /// Read one profile slot: 25 × (feature SET `83 01 <slot> f401 <offset>`, feature GET).
    /// Returns the 12500-byte slot image as stored, unvalidated, so a damaged slot can still be
    /// backed up. Parse it with [`mdapex_proto::profile::Profile::parse`].
    pub fn read_slot(&mut self, slot: Slot) -> Result<Vec<u8>> {
        self.read_slot_impl(slot, false)
    }

    pub(crate) fn verify_flash_slot(&mut self, slot: Slot) -> Result<Vec<u8>> {
        self.read_slot_impl(slot, true)
    }

    pub(crate) fn finish_flash_verification(&mut self) -> Result<()> {
        self.require_verification_quiet(Duration::from_millis(50))
    }

    fn read_slot_impl(&mut self, slot: Slot, flash_verification: bool) -> Result<Vec<u8>> {
        let mut image = Vec::with_capacity(IMAGE_LEN);
        for offset in chunk_offsets() {
            if flash_verification {
                self.require_verification_quiet(Duration::ZERO)?;
            }
            self.set_feature(&command::flash_read(slot, offset))?;
            let reply = self.get_feature()?;
            if flash_verification {
                self.require_verification_quiet(Duration::ZERO)?;
            }
            image.extend_from_slice(command::parse_flash_read(&reply)?);
        }
        debug_assert_eq!(image.len(), IMAGE_LEN);
        debug_assert_eq!(IMAGE_LEN % CHUNK_LEN, 0);
        Ok(image)
    }
}
