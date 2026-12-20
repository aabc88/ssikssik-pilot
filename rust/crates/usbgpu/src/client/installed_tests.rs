use super::*;
use std::{fs, os::unix::fs::symlink};

#[test]
fn installed_generation_uses_checkout_for_validation_and_frame_exchange() {
    let tmp = tempfile::tempdir().unwrap();
    let repo = tmp.path().canonicalize().unwrap().join("repo");
    let generation = repo.join("rust/.runtime-packages/gen-commit-hash-nonce");
    let binary = generation.join("rust/bin/openpilot-usbgpu-worker");
    fs::create_dir_all(binary.parent().unwrap()).unwrap();
    fs::write(&binary, "").unwrap();
    symlink(
        ".runtime-packages/gen-commit-hash-nonce",
        repo.join("rust/.runtime-active"),
    )
    .unwrap();
    symlink(".runtime-active/rust/bin", repo.join("rust/bin")).unwrap();
    let worker = repo
        .join("rust/bin/openpilot-usbgpu-worker")
        .canonicalize()
        .unwrap();
    assert_eq!(worker, binary);
    let dir = tmp.path().join("precompiled");
    fs::create_dir_all(dir.join("runtime-0123456789abcdef")).unwrap();
    let model = dir.join("model.pkl");
    fs::write(
        dir.join("installed.json"),
        r#"{"serialization":"persistent-buffer-v1","runtime_directory":"runtime-0123456789abcdef"}"#,
    )
    .unwrap();
    let script = repo.join("openpilot/selfdrive/modeld/precompiled_worker.py");
    fs::create_dir_all(script.parent().unwrap()).unwrap();
    let camera = [1344, 760];
    let info = Info::new(
        Metadata {
            model_sha256: String::new(),
            checkpoint: "fixture".into(),
            inputs: [
                ("desire", vec![8]),
                ("traffic_convention", vec![1, 2]),
                ("action_t", vec![1, 2]),
            ]
            .into_iter()
            .map(|(name, shape)| Input {
                name: name.into(),
                shape,
            })
            .collect(),
            output_count: 1,
            output_slices: [("outputs".into(), [Some(0), Some(1), None])].into(),
        },
        camera,
    )
    .unwrap();
    fs::write(
        &script,
        r#"import os, sys, json, struct
from pathlib import Path
repo = Path(__file__).parents[3]
assert Path.cwd() == repo
assert os.environ['PYTHONPATH'].split(':')[:2] == [str(repo / 'pydeps'), str(repo)]
info = json.loads(Path(sys.argv[1]).read_text())
with open(sys.argv[2], 'r+b', buffering=0) as shared:
    shared.truncate(info['size'])
    print(json.dumps(info), flush=True)
    while (command := sys.stdin.buffer.read(1)) not in (b'', b'q'):
        if command == b'z':
            print('Z', flush=True)
        else:
            assert command == b'r'
            shared.seek(info['input_bytes'])
            shared.write(struct.pack('<f', 1.25))
            print('1', flush=True)
"#,
    )
    .unwrap();
    fs::write(&model, serde_json::to_vec(&info).unwrap()).unwrap();
    assert!(python_worker_available(&worker, &model));
    assert_eq!(
        resolved_worker_path(&worker, &model, true).unwrap(),
        (script.clone(), "python-precompiled")
    );
    let (command, python) = worker_command_with_fallback(&worker, &model, true, true).unwrap();
    assert!(python);
    let mut client = Client::from_command(
        command,
        Launch {
            worker: &worker,
            model: &model,
            camera,
            timeout: Duration::from_secs(5),
            cancelled: Arc::new(AtomicBool::new(false)),
        },
        python,
        true,
    )
    .unwrap();
    let image = vec![0; info.frame_size];
    for _ in 0..5 {
        assert_eq!(
            client
                .run(Frame {
                    main: &image,
                    extra: &image,
                    transforms: [[0.; 9]; 2],
                    inputs: &[0.; 12]
                })
                .unwrap(),
            &[1.25]
        );
    }
    client.reset().unwrap();
    drop(client);
    fs::remove_file(&script).unwrap();
    assert!(!python_worker_available(&worker, &model));
    assert!(worker_command_with_fallback(&worker, &model, true, true).is_err());
}
