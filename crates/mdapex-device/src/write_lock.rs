//! Exclusive ownership of the mdapex configuration-session name within the Windows session.

use std::os::windows::io::{FromRawHandle, OwnedHandle};

use windows_sys::Win32::Foundation::{ERROR_ALREADY_EXISTS, GetLastError, SetLastError};
use windows_sys::Win32::System::Threading::CreateMutexW;

use crate::{Error, Result};

pub(crate) struct WriteLock {
    _handle: OwnedHandle,
}

impl WriteLock {
    pub(crate) fn open_session<T>(
        acquire: impl FnOnce() -> Result<Self>,
        open: impl FnOnce(Self) -> Result<T>,
    ) -> Result<T> {
        open(acquire()?)
    }

    pub(crate) fn acquire() -> Result<Self> {
        Self::named(r"Local\mdapex-keyboard")
    }

    fn named(name: &str) -> Result<Self> {
        let name: Vec<u16> = name.encode_utf16().chain([0]).collect();
        // SAFETY: the name is NUL terminated and lives across the call. Null security attributes
        // select the default DACL. We hold the object's lifetime, so no thread owns the mutex.
        let (handle, status) = unsafe {
            SetLastError(0);
            let handle = CreateMutexW(std::ptr::null(), 0, name.as_ptr());
            (handle, GetLastError())
        };
        if handle.is_null() {
            return Err(Error::WriteLockUnavailable(
                std::io::Error::from_raw_os_error(status as i32),
            ));
        }
        // SAFETY: CreateMutexW returned a valid handle and transfers it to us even if the name
        // already exists. OwnedHandle closes it exactly once.
        let handle = unsafe { OwnedHandle::from_raw_handle(handle) };
        if status == ERROR_ALREADY_EXISTS {
            return Err(Error::WriteSessionBusy);
        }
        Ok(Self { _handle: handle })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn another_session_cannot_take_the_lock_until_it_is_dropped() {
        let name = format!(r"Local\mdapex-keyboard-test-{}", std::process::id());
        let lock = WriteLock::named(&name).unwrap();
        assert!(matches!(
            WriteLock::named(&name),
            Err(Error::WriteSessionBusy)
        ));
        drop(lock);
        assert!(WriteLock::named(&name).is_ok());
    }

    #[test]
    fn reader_cannot_open_between_a_writers_set_and_get() {
        let name = format!(r"Local\mdapex-reader-test-{}", std::process::id());
        let acquire = || WriteLock::named(&name);
        let writer = WriteLock::open_session(acquire, Ok).unwrap();
        assert!(matches!(
            WriteLock::open_session(acquire, |_| -> Result<()> {
                panic!("reader reached the device")
            }),
            Err(Error::WriteSessionBusy)
        ));
        drop(writer);
        assert!(WriteLock::open_session(acquire, |_| Ok(())).is_ok());
    }
}
