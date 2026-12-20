use crate::{connection::Connection, Error, Log, Session};
use std::{
    ffi::CStr,
    sync::{atomic::Ordering, MutexGuard},
};

const IO: i32 = -1;
const NO_DEVICE: i32 = -4;
const TIMEOUT: i32 = -7;
const OVERFLOW: i32 = -8;
const PIPE: i32 = -9;
const INTERRUPTED: i32 = -10;
const MAX_RETRIES: u32 = 5;

fn is_retryable(code: i32) -> bool {
    matches!(code, IO | TIMEOUT | PIPE | INTERRUPTED)
}

fn control_with(
    connected: &dyn Fn() -> bool,
    mut call: impl FnMut() -> i32,
    mut on_issue: impl FnMut(i32),
) -> i32 {
    let mut retries = 0u32;
    loop {
        let result = call();
        if result < 0 {
            on_issue(result);
        }
        if result >= 0 || !connected() || !is_retryable(result) || retries >= MAX_RETRIES {
            return result;
        }
        retries += 1;
    }
}

fn bulk_with(
    data: &mut [u8],
    read: bool,
    connected: &dyn Fn() -> bool,
    mut call: impl FnMut(&mut [u8]) -> (i32, i32),
    mut on_issue: impl FnMut(i32),
    mut on_transmit_full: impl FnMut(),
    mut on_overflow: impl FnMut(i32),
) -> Result<i32, Error> {
    let mut offset = 0usize;
    let mut retries = 0u32;
    loop {
        let _ = i32::try_from(data.len() - offset)
            .map_err(|_| Error::Contract("bulk buffer exceeds int length"))?;
        let (result, chunk_transferred) = call(&mut data[offset..]);
        let advanced = if chunk_transferred > 0 {
            usize::try_from(chunk_transferred)
                .unwrap_or(0)
                .min(data.len() - offset)
        } else {
            0
        };
        offset += advanced;
        if result == TIMEOUT {
            if !read {
                on_transmit_full();
            }
            return Ok(i32::try_from(offset).unwrap_or(i32::MAX));
        }
        if read && result == OVERFLOW {
            on_overflow(i32::try_from(offset).unwrap_or(i32::MAX));
            return Ok(OVERFLOW);
        }
        if result == 0 && (read || offset == data.len()) {
            return Ok(i32::try_from(offset).unwrap_or(i32::MAX));
        }
        if result != 0 || (!read && offset < data.len()) {
            on_issue(result);
        }
        if !connected() {
            return Ok(i32::try_from(offset).unwrap_or(i32::MAX));
        }
        if result == 0 && !read && advanced > 0 {
            retries = 0;
            continue;
        }
        if (result != 0 && !is_retryable(result)) || retries >= MAX_RETRIES {
            return Ok(if result != 0 {
                result
            } else {
                i32::try_from(offset).unwrap_or(i32::MAX)
            });
        }
        retries += 1;
    }
}

impl Session {
    pub fn connected(&self) -> bool {
        self.connected.load(Ordering::SeqCst)
    }
    pub fn healthy(&self) -> bool {
        self.healthy.load(Ordering::SeqCst)
    }
    pub fn disconnect(&self) {
        self.connected.store(false, Ordering::SeqCst);
    }

    fn lock(&self) -> Result<MutexGuard<'_, Connection>, Error> {
        self.connection.lock().map_err(|_| Error::Poisoned)
    }

    fn issue(&self, connection: &Connection, code: i32, operation: &'static str) {
        // SAFETY: libusb returns a static nul-terminated description for every code.
        let description = unsafe { CStr::from_ptr((connection.api.strerror)(code)) }
            .to_string_lossy()
            .into_owned();
        (self.log)(Log::Issue {
            code,
            description,
            operation,
        });
        if code == NO_DEVICE {
            (self.log)(Log::Disconnected);
            self.disconnect();
        }
    }

    pub fn control_write(
        &self,
        request: u8,
        value: u16,
        index: u16,
        timeout: u32,
    ) -> Result<i32, Error> {
        self.control(request, value, index, &mut [], timeout, false)
    }

    pub fn control_read(
        &self,
        request: u8,
        value: u16,
        index: u16,
        data: &mut [u8],
        timeout: u32,
    ) -> Result<i32, Error> {
        self.control(request, value, index, data, timeout, true)
    }

    fn control(
        &self,
        request: u8,
        value: u16,
        index: u16,
        data: &mut [u8],
        timeout: u32,
        read: bool,
    ) -> Result<i32, Error> {
        if !self.connected() {
            return Ok(NO_DEVICE);
        }
        let length = u16::try_from(data.len())
            .map_err(|_| Error::Contract("control buffer exceeds uint16 length"))?;
        let connection = self.lock()?;
        let op = if read {
            "control_read"
        } else {
            "control_write"
        };
        let connected = || self.connected();
        Ok(control_with(
            &connected,
            || {
                // SAFETY: the mutex owns the live handle. The mutable buffer is exclusive
                // through the synchronous call; zero-length output uses the source's null.
                unsafe {
                    (connection.api.control)(
                        connection.handle,
                        if read { 0xc0 } else { 0x40 },
                        request,
                        value,
                        index,
                        if read {
                            data.as_mut_ptr()
                        } else {
                            std::ptr::null_mut()
                        },
                        length,
                        timeout,
                    )
                }
            },
            |code| self.issue(&connection, code, op),
        ))
    }

    pub fn bulk_write(&self, endpoint: u8, data: &mut [u8], timeout: u32) -> Result<i32, Error> {
        self.bulk(endpoint, data, timeout, false)
    }

    pub fn bulk_read(&self, endpoint: u8, data: &mut [u8], timeout: u32) -> Result<i32, Error> {
        self.bulk(endpoint, data, timeout, true)
    }

    fn bulk(&self, endpoint: u8, data: &mut [u8], timeout: u32, read: bool) -> Result<i32, Error> {
        if !self.connected() {
            return Ok(0);
        }
        let _ = i32::try_from(data.len())
            .map_err(|_| Error::Contract("bulk buffer exceeds int length"))?;
        let connection = self.lock()?;
        let op = if read { "bulk_read" } else { "bulk_write" };
        let connected = || self.connected();
        bulk_with(
            data,
            read,
            &connected,
            |slice| {
                let remaining = i32::try_from(slice.len()).expect("checked bulk buffer length");
                let mut chunk_transferred = 0i32;
                // SAFETY: synchronous libusb accepts this exclusive remaining slice for the
                // checked length; chunk_transferred is a live out-parameter for this call.
                let result = unsafe {
                    (connection.api.bulk)(
                        connection.handle,
                        endpoint,
                        slice.as_mut_ptr(),
                        remaining,
                        &mut chunk_transferred,
                        timeout,
                    )
                };
                (result, chunk_transferred)
            },
            |code| self.issue(&connection, code, op),
            || (self.log)(Log::TransmitFull),
            |bytes| {
                self.healthy.store(false, Ordering::SeqCst);
                (self.log)(Log::Overflow(bytes));
            },
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn control_and_bulk_bound_retries_propagate_overflow_and_advance_partial_writes() {
        let mut calls = 0usize;
        assert_eq!(
            control_with(
                &|| true,
                || {
                    calls += 1;
                    PIPE
                },
                |_| {}
            ),
            PIPE
        );
        assert_eq!(calls, (MAX_RETRIES + 1) as usize);

        let mut calls = 0usize;
        assert_eq!(
            control_with(
                &|| true,
                || {
                    calls += 1;
                    -2
                },
                |_| {}
            ),
            -2
        );
        assert_eq!(calls, 1);

        let mut rx = [0u8; 8];
        let mut overflowed = false;
        assert_eq!(
            bulk_with(
                &mut rx,
                true,
                &|| true,
                |_| (OVERFLOW, 4),
                |_| {},
                || {},
                |_| overflowed = true
            )
            .unwrap(),
            OVERFLOW
        );
        assert!(overflowed);

        let mut tx = [1u8, 2, 3, 4, 5];
        let mut seen = Vec::new();
        let mut plan = vec![(0, 2), (0, 3)].into_iter();
        assert_eq!(
            bulk_with(
                &mut tx,
                false,
                &|| true,
                |slice| {
                    seen.push(slice.to_vec());
                    plan.next().unwrap_or((0, slice.len() as i32))
                },
                |_| {},
                || {},
                |_| {}
            )
            .unwrap(),
            5
        );
        assert_eq!(seen, vec![vec![1, 2, 3, 4, 5], vec![3, 4, 5]]);

        let mut tx2 = [9u8; 4];
        let mut attempts = 0usize;
        assert_eq!(
            bulk_with(
                &mut tx2,
                false,
                &|| true,
                |_| {
                    attempts += 1;
                    (IO, 0)
                },
                |_| {},
                || {},
                |_| {}
            )
            .unwrap(),
            IO
        );
        assert_eq!(attempts, (MAX_RETRIES + 1) as usize);
    }
}
