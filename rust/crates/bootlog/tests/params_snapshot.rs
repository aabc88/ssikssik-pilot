use openpilot_bootlog::snapshot::Snapshot;
use openpilot_cereal::log_capnp::event;
use openpilot_params::Params;
use std::{fs, process::Command};

#[test]
fn bootlog_uses_snapshot_and_saves_launch_log() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path();
    let params = root.join("params");
    let logs = root.join("logs");
    let live = Params::open(&params, "d").unwrap();
    let branch = live.directory().join("GitBranch");
    fs::write(&branch, b"before").unwrap();
    let snapshot = Snapshot::capture(live.directory(), root).unwrap();
    fs::write(branch, b"after").unwrap();
    fs::create_dir(root.join("pstore")).unwrap();
    fs::write(root.join("launch"), b"verify_ms=123").unwrap();
    let status = Command::new(env!("CARGO_BIN_EXE_openpilot-bootlog"))
        .env("PARAMS_ROOT", &params)
        .env("PARAMS_COPY_PATH", snapshot.path())
        .env("OPENPILOT_PREFIX", "d")
        .env("LOG_ROOT", &logs)
        .current_dir(root)
        .args(["--pstore", "pstore", "--launch-log", "launch"])
        .status()
        .unwrap();
    assert!(status.success());
    let id = fs::read_to_string(live.directory().join("CurrentBootlog")).unwrap();
    let path = logs.join("boot").join(format!("{id}.zst"));
    let bytes = zstd::decode_all(fs::File::open(path).unwrap()).unwrap();
    let mut input = bytes.as_slice();
    let mut read =
        || capnp::serialize::read_message_from_flat_slice(&mut input, Default::default()).unwrap();
    let first = read();
    let event::InitData(init) = first.get_root::<event::Reader>().unwrap().which().unwrap() else {
        panic!()
    };
    assert_eq!(
        init.unwrap().get_git_branch().unwrap().to_str().unwrap(),
        "before"
    );
    let second = read();
    let event::Boot(boot) = second.get_root::<event::Reader>().unwrap().which().unwrap() else {
        panic!()
    };
    assert_eq!(boot.unwrap().get_launch_log().unwrap().0, b"verify_ms=123");
}
