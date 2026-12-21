//! One short, owner-thread-only USB park exchange. The lifecycle thread
//! must never open the endpoints or issue a frame of its own.
use crate::{Deadline, Error};
use std::{
    io::{Read, Write},
    net::Shutdown,
    os::unix::net::UnixStream,
    path::Path,
    sync::{mpsc, Mutex},
    time::Duration,
};

pub(crate) struct Request {
    pub(crate) deadline: Deadline,
    pub(crate) reply: mpsc::Sender<bool>,
}

static REQUEST: Mutex<Option<Request>> = Mutex::new(None);

/// Called by the sole lifecycle thread before releasing a parked USB gadget.
pub fn approve() -> bool {
    let Ok(deadline) = Deadline::after(Duration::from_secs(2)) else {
        return false;
    };
    let (reply, result) = mpsc::channel();
    {
        let Ok(mut slot) = REQUEST.lock() else {
            return false;
        };
        if slot.is_some() {
            return false;
        }
        *slot = Some(Request { deadline, reply });
    }
    let ack = deadline
        .remaining()
        .is_ok_and(|left| result.recv_timeout(left) == Ok(true));
    // An idle worker may have been busy for the entire timeout.
    if let Ok(mut slot) = REQUEST.lock() {
        slot.take_if(|pending| pending.deadline.0 == deadline.0);
    }
    ack && deadline.remaining().is_ok()
}

pub(crate) fn take() -> Option<Request> {
    REQUEST.lock().ok()?.take()
}

pub(crate) fn hex_field<'a>(line: &'a str, prefix: &str) -> Result<&'a str, Error> {
    line.strip_prefix(prefix)
        .filter(|s| s.len() == 64 && s.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f')))
        .ok_or(Error::Contract("invalid USB park message"))
}

pub(crate) fn sign(challenge: &str, outer: Deadline) -> Result<String, Error> {
    let deadline = Deadline::after(outer.remaining()?.min(Duration::from_millis(400)))?;
    use rustix::net::{socket_with, AddressFamily, SocketAddrUnix, SocketFlags, SocketType};
    let socket = socket_with(
        AddressFamily::UNIX,
        SocketType::STREAM,
        SocketFlags::CLOEXEC | SocketFlags::NONBLOCK,
        None,
    )
    .map_err(std::io::Error::from)?;
    let address = SocketAddrUnix::new(Path::new("/dev/shm/ssikssik-sc7.sock"))
        .map_err(std::io::Error::from)?;
    rustix::net::connect(&socket, &address).map_err(std::io::Error::from)?;
    let stream = UnixStream::from(socket);
    #[cfg(target_os = "linux")]
    if rustix::net::sockopt::socket_peercred(&stream)
        .map_err(std::io::Error::from)?
        .uid
        != rustix::process::geteuid()
    {
        return Err(Error::Contract("USB park monitor owner mismatch"));
    }
    stream.set_nonblocking(false)?;
    exchange(stream, challenge, deadline)
}

fn exchange(mut stream: UnixStream, challenge: &str, deadline: Deadline) -> Result<String, Error> {
    let challenge = hex_field(challenge, "")?;
    stream.set_write_timeout(Some(deadline.remaining()?))?;
    stream.write_all(format!("sign {challenge}\n").as_bytes())?;
    stream.shutdown(Shutdown::Write)?;
    let mut buffer = [0u8; 72];
    let mut used = 0;
    loop {
        stream.set_read_timeout(Some(deadline.remaining()?))?;
        let n = stream.read(&mut buffer[used..])?;
        if n == 0 {
            return Err(Error::Closed);
        }
        used += n;
        if buffer[..used].contains(&b'\n') || used == buffer.len() {
            break;
        }
    }
    let proof = std::str::from_utf8(&buffer[..used])
        .ok()
        .and_then(|s| s.strip_suffix('\n'))
        .ok_or(Error::Contract("invalid park proof"))?;
    hex_field(proof, "proof ")?;
    deadline.remaining()?;
    Ok(proof.to_owned())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sc7_signing_is_line_bounded_and_strict() {
        for (payload, ok) in [
            (format!("proof {}\n", "f".repeat(64)), true),
            (format!("proof {}\n", "F".repeat(64)), false),
            (format!("proof {}\n", "f".repeat(65)), false),
            (format!("proof {}", "f".repeat(64)), false),
            ("no\n".into(), false),
        ] {
            let (client, mut server) = UnixStream::pair().unwrap();
            let thread = std::thread::spawn(move || {
                let mut text = String::new();
                server.read_to_string(&mut text).unwrap();
                assert_eq!(text, format!("sign {}\n", "1".repeat(64)));
                server.write_all(payload.as_bytes()).unwrap();
            });
            let deadline = Deadline::after(Duration::from_millis(400)).unwrap();
            assert_eq!(exchange(client, &"1".repeat(64), deadline).is_ok(), ok);
            thread.join().unwrap();
        }
    }
}
