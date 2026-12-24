use crate::{queue, vision_wire::MAX_FDS, Error};
use rustix::{
    event::{PollFd, PollFlags, Timespec},
    net::{
        AddressFamily, RecvAncillaryBuffer, RecvAncillaryMessage, RecvFlags, SendAncillaryBuffer,
        SendAncillaryMessage, SendFlags, SocketAddrUnix, SocketFlags, SocketType,
    },
};
use std::{
    io::{IoSlice, IoSliceMut},
    mem::MaybeUninit,
    os::fd::{AsFd, BorrowedFd, OwnedFd},
    path::PathBuf,
    sync::atomic::{AtomicBool, Ordering},
};

/// Bytes in Linux `sockaddr_un::sun_path`, including the terminating NUL.
const SUN_PATH: usize = 108;

/// Room for the most descriptors one packet may carry.
const CONTROL_BYTES: usize = rustix::cmsg_space!(ScmRights(MAX_FDS));

fn io(operation: &'static str) -> impl FnOnce(rustix::io::Errno) -> Error {
    move |error| Error::Io(operation, error.into())
}

pub(crate) fn path(name: &str) -> Result<PathBuf, Error> {
    let prefix = queue::prefix()?;
    path_with_prefix(name, prefix.as_deref())
}

fn path_with_prefix(name: &str, prefix: Option<&str>) -> Result<PathBuf, Error> {
    if !queue::component(name, 88, false)
        || prefix.is_some_and(|prefix| !queue::component(prefix, 100, true))
    {
        return Err(Error::Invalid("invalid VisionIPC server name or namespace"));
    }
    let path = PathBuf::from(match prefix {
        Some(prefix) => format!("/tmp/{prefix}_visionipc_{name}"),
        None => format!("/tmp/visionipc_{name}"),
    });
    address(&path)?;
    Ok(path)
}

fn address(path: &std::path::Path) -> Result<SocketAddrUnix, Error> {
    // rustix also accepts a path that fills sun_path without its NUL terminator,
    // which the C++ and Python peers cannot address.
    if path.as_os_str().len() >= SUN_PATH {
        return Err(Error::Invalid("invalid VisionIPC socket path"));
    }
    SocketAddrUnix::new(path).map_err(|_| Error::Invalid("invalid VisionIPC socket path"))
}

fn socket() -> Result<OwnedFd, Error> {
    rustix::net::socket_with(
        AddressFamily::UNIX,
        SocketType::SEQPACKET,
        SocketFlags::CLOEXEC,
        None,
    )
    .map_err(io("create VisionIPC socket"))
}

pub(crate) fn connect(path: &std::path::Path) -> Result<Option<OwnedFd>, Error> {
    let address = address(path)?;
    let socket = socket()?;
    Ok(rustix::net::connect(&socket, &address)
        .is_ok()
        .then_some(socket))
}

pub(crate) fn bind(path: &std::path::Path) -> Result<OwnedFd, Error> {
    let address = address(path)?;
    match std::fs::remove_file(path) {
        Ok(()) => {}
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
        Err(error) => return Err(Error::Io("unlink VisionIPC socket", error)),
    }
    let socket = socket()?;
    rustix::net::bind(&socket, &address).map_err(io("bind VisionIPC socket"))?;
    if let Err(error) = rustix::net::listen(&socket, 3) {
        let _ = std::fs::remove_file(path);
        return Err(io("listen on VisionIPC socket")(error));
    }
    Ok(socket)
}

pub(crate) fn accept(socket: BorrowedFd<'_>) -> Result<OwnedFd, Error> {
    rustix::net::accept_with(socket, SocketFlags::CLOEXEC).map_err(io("accept VisionIPC client"))
}

pub(crate) fn wait(socket: BorrowedFd<'_>, stop: &AtomicBool) -> Result<bool, Error> {
    let timeout = Timespec {
        tv_sec: 0,
        tv_nsec: 100_000_000,
    };
    while !stop.load(Ordering::Acquire) {
        let mut descriptor = [PollFd::new(&socket, PollFlags::IN)];
        match rustix::event::poll(&mut descriptor, Some(&timeout)) {
            Ok(_) | Err(rustix::io::Errno::INTR | rustix::io::Errno::AGAIN) => {}
            Err(error) => return Err(io("poll VisionIPC socket")(error)),
        }
        if !descriptor[0].revents().is_empty() {
            return Ok(!stop.load(Ordering::Acquire));
        }
    }
    Ok(false)
}

pub(crate) fn send(
    socket: BorrowedFd<'_>,
    payload: &[u8],
    descriptors: &[OwnedFd],
) -> Result<(), Error> {
    if descriptors.len() > MAX_FDS {
        return Err(Error::Invalid("too many VisionIPC descriptors"));
    }
    let borrowed: Vec<_> = descriptors.iter().map(AsFd::as_fd).collect();
    let mut space = [MaybeUninit::uninit(); CONTROL_BYTES];
    let mut control = SendAncillaryBuffer::new(&mut space);
    if !borrowed.is_empty() && !control.push(SendAncillaryMessage::ScmRights(&borrowed)) {
        return Err(Error::Invalid(
            "VisionIPC control length exceeds socket ABI",
        ));
    }
    let sent = rustix::net::sendmsg(
        socket,
        &[IoSlice::new(payload)],
        &mut control,
        SendFlags::NOSIGNAL,
    )
    .map_err(io("send VisionIPC packet"))?;
    if sent != payload.len() {
        return Err(Error::Corrupt("short VisionIPC packet send"));
    }
    Ok(())
}

pub(crate) fn receive(
    socket: BorrowedFd<'_>,
    maximum: usize,
) -> Result<(Vec<u8>, Vec<OwnedFd>), Error> {
    let mut payload = vec![0; maximum];
    let mut space = [MaybeUninit::uninit(); CONTROL_BYTES];
    let mut control = RecvAncillaryBuffer::new(&mut space);
    let received = rustix::net::recvmsg(
        socket,
        &mut [IoSliceMut::new(&mut payload)],
        &mut control,
        RecvFlags::CMSG_CLOEXEC,
    )
    .map_err(io("receive VisionIPC packet"))?;
    let mut descriptors = Vec::new();
    let mut invalid = false;
    // Descriptors that are not returned are closed when their owners drop.
    for message in control.drain() {
        match message {
            RecvAncillaryMessage::ScmRights(rights) => descriptors.extend(rights),
            _ => invalid = true,
        }
    }
    if invalid || received.flags.bits() & !RecvFlags::CMSG_CLOEXEC.bits() != 0 {
        return Err(Error::Corrupt(
            "truncated or invalid VisionIPC ancillary data",
        ));
    }
    payload.truncate(received.bytes);
    Ok((payload, descriptors))
}

#[cfg(test)]
#[path = "vision_socket_tests.rs"]
mod tests;
