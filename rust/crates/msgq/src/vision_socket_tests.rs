use super::*;
use std::{
    fs::File,
    os::{
        fd::{AsFd, AsRawFd},
        unix::fs::FileExt,
    },
};

fn pair() -> (OwnedFd, OwnedFd) {
    rustix::net::socketpair(
        AddressFamily::UNIX,
        SocketType::SEQPACKET,
        SocketFlags::CLOEXEC,
        None,
    )
    .unwrap()
}

#[test]
fn transferred_descriptor_keeps_storage_alive_after_sender_closes() {
    let (sender, receiver) = pair();
    let file = tempfile::tempfile().unwrap();
    file.set_len(104).unwrap();
    file.write_all_at(b"camera", 0).unwrap();
    let descriptor = file.as_fd().try_clone_to_owned().unwrap();
    send(sender.as_fd(), b"header", &[descriptor]).unwrap();
    drop(file);

    let (payload, mut descriptors) = receive(receiver.as_fd(), 16).unwrap();

    assert_eq!(payload, b"header");
    assert_eq!(descriptors.len(), 1);
    let descriptor = descriptors.pop().unwrap();
    assert!(rustix::io::fcntl_getfd(&descriptor)
        .unwrap()
        .contains(rustix::io::FdFlags::CLOEXEC));
    let file = File::from(descriptor);
    let mut bytes = [0; 6];
    file.read_exact_at(&mut bytes, 0).unwrap();
    assert_eq!(&bytes, b"camera");
}

#[test]
fn truncated_payload_closes_every_transferred_descriptor() {
    let (sender, receiver) = pair();
    let file = tempfile::tempfile().unwrap();
    let target = std::fs::read_link(format!("/proc/self/fd/{}", file.as_raw_fd())).unwrap();
    let descriptors: Vec<_> = (0..MAX_FDS)
        .map(|_| file.as_fd().try_clone_to_owned().unwrap())
        .collect();
    send(sender.as_fd(), b"too long", &descriptors).unwrap();
    drop(descriptors);

    let result = receive(receiver.as_fd(), 2);

    assert!(matches!(result, Err(Error::Corrupt(_))));
    let matching = std::fs::read_dir("/proc/self/fd")
        .unwrap()
        .filter_map(Result::ok)
        .filter_map(|entry| std::fs::read_link(entry.path()).ok())
        .filter(|path| path == &target)
        .count();
    assert_eq!(matching, 1);
}

#[test]
fn maximum_descriptor_packet_roundtrips_without_losing_rights() {
    let (sender, receiver) = pair();
    let file = tempfile::tempfile().unwrap();
    let descriptors: Vec<_> = (0..MAX_FDS)
        .map(|_| file.as_fd().try_clone_to_owned().unwrap())
        .collect();
    let bytes = vec![0xa5; MAX_FDS * crate::vision_wire::BUFFER_BYTES];
    send(sender.as_fd(), &bytes, &descriptors).unwrap();

    let (payload, received) = receive(receiver.as_fd(), bytes.len()).unwrap();

    assert_eq!(payload, bytes);
    assert_eq!(received.len(), MAX_FDS);
}
#[test]
fn long_namespace_is_valid_when_complete_socket_path_fits() {
    let prefix = "xiaoge_live_0123456789abcdef0123456789abcdef";
    let path = super::path_with_prefix("camerad", Some(prefix)).unwrap();
    assert_eq!(
        path,
        std::path::PathBuf::from(format!("/tmp/{prefix}_visionipc_camerad"))
    );
    assert!(super::address(&path).is_ok());
}

#[test]
fn complete_path_capacity_and_queue_endpoint_boundaries_are_enforced() {
    assert!(super::path_with_prefix("camerad", Some(&"p".repeat(84))).is_ok());
    assert!(super::path_with_prefix("camerad", Some(&"p".repeat(85))).is_err());
    assert!(super::path_with_prefix(&"n".repeat(88), None).is_ok());
    assert!(super::path_with_prefix(&"n".repeat(89), None).is_err());
    for prefix in ["../namespace", "with/slash", "with\0nul"] {
        assert!(super::path_with_prefix("camerad", Some(prefix)).is_err());
    }
}
