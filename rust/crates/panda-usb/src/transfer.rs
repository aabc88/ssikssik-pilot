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
        let mut retries = 0u32;
        loop {
            // SAFETY: the mutex owns the live handle. The mutable buffer is exclusive
            // through the synchronous call; zero-length output uses the source's null.
            let result = unsafe {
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
            };
            if result < 0 {
                self.issue(
                    &connection,
                    result,
                    if read {
                        "control_read"
                    } else {
                        "control_write"
                    },
                );
            }
            if result >= 0 || !self.connected() || !is_retryable(result) || retries >= MAX_RETRIES {
                return Ok(result);
            }
            retries += 1;
        }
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
        let mut offset = 0usize;
        let mut retries = 0u32;
        loop {
            let remaining = i32::try_from(data.len() - offset)
                .map_err(|_| Error::Contract("bulk buffer exceeds int length"))?;
            let mut chunk_transferred = 0i32;
            // SAFETY: synchronous libusb accepts this exclusive remaining slice for the
            // checked length; chunk_transferred is a live out-parameter for this call.
            let result = unsafe {
                (connection.api.bulk)(
                    connection.handle,
                    endpoint,
                    data[offset..].as_mut_ptr(),
                    remaining,
                    &mut chunk_transferred,
                    timeout,
                )
            };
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
                    (self.log)(Log::TransmitFull);
                }
                return Ok(i32::try_from(offset).unwrap_or(i32::MAX));
            }
            if read && result == OVERFLOW {
                self.healthy.store(false, Ordering::SeqCst);
                (self.log)(Log::Overflow(i32::try_from(offset).unwrap_or(i32::MAX)));
                return Ok(OVERFLOW);
            }
            if result == 0 && (read || offset == data.len()) {
                return Ok(i32::try_from(offset).unwrap_or(i32::MAX));
            }
            if result != 0 || (!read && offset < data.len()) {
                self.issue(
                    &connection,
                    result,
                    if read { "bulk_read" } else { "bulk_write" },
                );
            }
            if !self.connected() {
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
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use crate::api::{Api, Descriptor, Pointer};
    use std::{
        ffi::{c_char, c_int},
        sync::{atomic::AtomicBool, Arc, Mutex},
    };

    static CONTROL_RESULT: Mutex<(i32, usize)> = Mutex::new((0, 0));
    static BULK_PLAN: Mutex<(Vec<(i32, Vec<u8>, i32)>, Vec<Vec<u8>>)> =
        Mutex::new((Vec::new(), Vec::new()));

    unsafe extern "C" fn noop_ptr(_: Pointer) {}
    unsafe extern "C" fn noop_init(_: *mut Pointer) -> c_int {
        0
    }
    unsafe extern "C" fn noop_opt(_: Pointer, _: c_int, ...) -> c_int {
        0
    }
    unsafe extern "C" fn noop_list(_: Pointer, _: *mut *mut Pointer) -> isize {
        0
    }
    unsafe extern "C" fn noop_free(_: *mut Pointer, _: c_int) {}
    unsafe extern "C" fn noop_desc(_: Pointer, _: *mut Descriptor) -> c_int {
        0
    }
    unsafe extern "C" fn noop_open(_: Pointer, _: *mut Pointer) -> c_int {
        0
    }
    unsafe extern "C" fn noop_serial(_: Pointer, _: u8, _: *mut u8, _: c_int) -> c_int {
        0
    }
    unsafe extern "C" fn noop_iface(_: Pointer, _: c_int) -> c_int {
        0
    }
    unsafe extern "C" fn mock_strerror(_: c_int) -> *const c_char {
        c"mock".as_ptr()
    }
    unsafe extern "C" fn mock_control(
        _: Pointer,
        _: u8,
        _: u8,
        _: u16,
        _: u16,
        _: *mut u8,
        _: u16,
        _: u32,
    ) -> c_int {
        let mut guard = CONTROL_RESULT.lock().unwrap();
        guard.1 += 1;
        guard.0
    }
    unsafe extern "C" fn mock_bulk(
        _: Pointer,
        _: u8,
        buf: *mut u8,
        len: c_int,
        transferred: *mut c_int,
        _: u32,
    ) -> c_int {
        let mut guard = BULK_PLAN.lock().unwrap();
        let slice = std::slice::from_raw_parts(buf, len as usize);
        guard.1.push(slice.to_vec());
        if guard.0.is_empty() {
            *transferred = len;
            return 0;
        }
        let (code, _payload, sent) = guard.0.remove(0);
        *transferred = sent;
        code
    }

    fn mock_session() -> Session {
        // Load a dummy handle without opening libusb by constructing Api in this crate.
        // SAFETY: tests only call mock function pointers and never drop a real Library.
        let lib = unsafe {
            let api = Api {
                _library: libloading::os::unix::Library::this().into(),
                initialize: noop_init,
                option: noop_opt,
                exit: noop_ptr,
                list: noop_list,
                free_list: noop_free,
                descriptor: noop_desc,
                open: noop_open,
                close: noop_ptr,
                serial: noop_serial,
                active: noop_iface,
                detach: noop_iface,
                configure: noop_iface,
                claim: noop_iface,
                release: noop_iface,
                control: mock_control,
                bulk: mock_bulk,
                strerror: mock_strerror,
            };
            Arc::new(api)
        };
        Session {
            connection: Mutex::new(Connection {
                api: lib,
                context: std::ptr::null_mut(),
                handle: std::ptr::null_mut(),
            }),
            connected: AtomicBool::new(true),
            healthy: AtomicBool::new(true),
            log: Arc::new(|_| {}),
            serial: Vec::new(),
        }
    }

    #[test]
    fn control_and_bulk_bound_retries_propagate_overflow_and_advance_partial_writes() {
        let session = mock_session();

        *CONTROL_RESULT.lock().unwrap() = (PIPE, 0);
        assert_eq!(session.control_write(0xa1, 0, 0, 10).unwrap(), PIPE);
        assert_eq!(CONTROL_RESULT.lock().unwrap().1, (MAX_RETRIES + 1) as usize);

        *CONTROL_RESULT.lock().unwrap() = (-2, 0);
        assert_eq!(session.control_write(0xa1, 0, 0, 10).unwrap(), -2);
        assert_eq!(CONTROL_RESULT.lock().unwrap().1, 1);

        *BULK_PLAN.lock().unwrap() = (vec![(OVERFLOW, Vec::new(), 4)], Vec::new());
        let mut rx = [0u8; 8];
        assert_eq!(session.bulk_read(0x81, &mut rx, 10).unwrap(), OVERFLOW);
        assert!(!session.healthy());

        *BULK_PLAN.lock().unwrap() = (
            vec![(0, Vec::new(), 2), (0, Vec::new(), 3)],
            Vec::new(),
        );
        let mut tx = [1u8, 2, 3, 4, 5];
        assert_eq!(session.bulk_write(3, &mut tx, 10).unwrap(), 5);
        assert_eq!(
            BULK_PLAN.lock().unwrap().1,
            vec![vec![1, 2, 3, 4, 5], vec![3, 4, 5]]
        );

        *BULK_PLAN.lock().unwrap() = (vec![(IO, Vec::new(), 0); 10], Vec::new());
        let mut tx2 = [9u8; 4];
        assert_eq!(session.bulk_write(3, &mut tx2, 10).unwrap(), IO);
        assert_eq!(BULK_PLAN.lock().unwrap().1.len(), (MAX_RETRIES + 1) as usize);
    }
}
