use super::*;
use std::fs::{File, FileTimes};

const ROUTE: &str = "00000001--abcdefabcd";

struct Disk {
    folder: tempfile::TempDir,
    service: Arc<Service>,
    files: Paths,
}
impl Disk {
    fn new(segments: usize) -> Self {
        let folder = tempfile::tempdir().unwrap();
        let root = folder.path().join("realdata");
        for i in 0..segments {
            let directory = root.join(format!("{ROUTE}--{i}"));
            fs::create_dir_all(&directory).unwrap();
            fs::write(directory.join("qlog.zst"), b"not a log").unwrap();
        }
        let disk = Self {
            service: Service::for_test(root.clone(), folder.path().join("state.json"), None, None),
            files: Paths::new(root, folder.path().join("cache")),
            folder,
        };
        disk.car(false);
        disk
    }
    fn car(&self, on: bool) {
        for (name, value) in [("IsOffroad", !on), ("IsOnroad", on)] {
            fs::write(self.folder.path().join(name), if value { "1" } else { "0" }).unwrap();
        }
    }
    fn segment(&self, i: usize) -> PathBuf {
        self.files.root.join(format!("{ROUTE}--{i}"))
    }
    fn cache(&self, kind: &str, segment: &str, extension: &str) -> PathBuf {
        self.files
            .cache_path(kind, &Value::text(segment), extension)
            .unwrap()
    }
    fn ready(&self, i: usize, data: Json) {
        write(&self.cache(KIND, &format!("{ROUTE}--{i}"), ".json"), &data).unwrap();
    }
    fn get(&self) -> Json {
        build(&self.service, &self.files, Some(self.folder.path()), ROUTE)
            .unwrap()
            .unwrap()
    }
    fn finish(&self) {
        let mut running = self.service.timeline.0.lock().unwrap();
        while running.busy() {
            std::thread::sleep(Duration::from_millis(2));
        }
    }
}
fn minute(duration: f64) -> Json {
    json!({"v":1, "duration":duration, "spans":[[0., duration, 2]], "events":[]})
}
fn file(path: &Path, size: usize, age: u64) {
    fs::write(path, vec![b'v'; size]).unwrap();
    aged(path, age);
}
fn aged(path: &Path, age: u64) {
    let at = SystemTime::now() - Duration::from_secs(age);
    let times = FileTimes::new().set_accessed(at).set_modified(at);
    File::options()
        .write(true)
        .open(path)
        .unwrap()
        .set_times(times)
        .unwrap();
}

#[test]
fn reads_what_is_missing_and_serves_what_is_ready() {
    let disk = Disk::new(4);
    disk.ready(0, minute(60.));
    fs::remove_file(disk.segment(2).join("qlog.zst")).unwrap(); // finished without one
    let first = disk.get();
    assert_eq!(first["pending"], 2);
    assert!(first.get("waiting").is_none());
    assert_eq!(first["segments"][0]["spans"], json!([[0., 60., 2]]));
    assert_eq!(first["segments"][1]["pending"], true);
    assert_eq!(first["segments"][2]["error"], true);
    disk.finish();
    // A log that does not read is an error of its own minute, not of the whole run.
    let second = disk.get();
    assert_eq!(second["pending"], 0);
    assert_eq!(second["segments"][1]["error"], true);
    assert_eq!(second["segments"][3]["index"], 3);
    // It is tried again much later.
    aged(
        &disk.cache(KIND, &format!("{ROUTE}--1"), ".json"),
        6 * 3600 + 5,
    );
    assert_eq!(disk.get()["pending"], 1);
    assert!(build(&disk.service, &disk.files, None, "nowhere")
        .unwrap()
        .is_none());
}

#[test]
fn nothing_is_read_with_the_car_on_and_a_failed_run_rests() {
    let disk = Disk::new(1);
    disk.car(true);
    assert_eq!(disk.get()["waiting"], "driving");
    disk.finish();
    assert!(!disk.cache(KIND, &format!("{ROUTE}--0"), ".json").exists());
    disk.car(false);
    // The result cannot be written.
    let output = disk.cache(KIND, &format!("{ROUTE}--0"), ".json");
    fs::create_dir(&output).unwrap();
    disk.get();
    disk.finish();
    assert_eq!(disk.get()["waiting"], "failed");
    // A flag that is missing counts as on.
    fs::remove_file(disk.folder.path().join("IsOnroad")).unwrap();
    assert_eq!(disk.get()["waiting"], "driving");
}

#[test]
fn a_recording_segment_is_neither_pending_nor_broken() {
    let disk = Disk::new(2);
    fs::write(disk.segment(0).join("rlog.lock"), b"").unwrap();
    disk.ready(1, minute(60.));
    let payload = disk.get();
    assert_eq!(payload["pending"], 0);
    assert_eq!(payload["recording"], 1);
    assert_eq!(
        payload["segments"][0],
        json!({"segment":format!("{ROUTE}--0"), "index":0})
    );
}

#[test]
fn a_short_first_segment_starts_its_own_length_before_its_end() {
    let disk = Disk::new(3);
    for i in 0..3 {
        let video = disk.segment(i).join("qcamera.ts");
        fs::write(&video, b"v").unwrap();
        let at = SystemTime::UNIX_EPOCH + Duration::from_secs(1000 + i as u64 * 60);
        File::options()
            .write(true)
            .open(&video)
            .unwrap()
            .set_times(FileTimes::new().set_modified(at))
            .unwrap();
        disk.ready(i, minute(if i == 0 { 12. } else { 60. }));
    }
    let payload = disk.get();
    let starts: Vec<_> = (0..3)
        .map(|i| payload["segments"][i]["startEpoch"].as_f64())
        .collect();
    assert_eq!(starts, [Some(988.), Some(1000.), Some(1060.)]);
}

#[test]
fn prune_drops_gone_segments_and_the_oldest_videos() {
    let disk = Disk::new(0);
    let video = |name: &str| disk.cache("video", name, ".mp4");
    for (i, name) in ["a--0", "a--1", "a--2"].iter().enumerate() {
        file(&video(name), 100, 90_000 - i as u64 * 1000);
    }
    file(&video("gone--1"), 1, 90_000);
    file(&video("gone--2"), 1, 5); // played a moment ago
    let picture = disk.cache("placeholder", "gone--1", ".svg");
    file(&picture, 1, 90_000);
    let keep = ["a--0", "a--1", "a--2"]
        .map(|name| crate::screenrecord::catalog::token(&Value::text(name)))
        .into_iter()
        .collect();
    let root = disk.files.cache.clone();
    prune_cache(&root, &keep, 0, &|| false);
    assert!(picture.exists()); // not with the car on
                               // An old copy that plays again is marked, and keeps the modification time players compare.
    let before = fs::metadata(video("a--0")).unwrap().modified().unwrap();
    assert!(paths::take_from_cache(&video("a--0")));
    assert_eq!(
        fs::metadata(video("a--0")).unwrap().modified().unwrap(),
        before
    );
    prune_cache(&root, &keep, 250, &|| true);
    let left = ["a--0", "a--1", "a--2", "gone--1", "gone--2"].map(|name| video(name).exists());
    assert_eq!(left, [true, false, true, false, true]);
    assert!(!picture.exists());
}

#[test]
fn only_the_timeline_path_is_taken() {
    assert!(matches("/api/dashcam/timeline/00000001--abcdefabcd"));
    for path in [
        "/api/dashcam/timeline",
        "/api/dashcam/timeline/",
        "/api/dashcam/timeline/a/b",
    ] {
        assert!(!matches(path));
    }
}

/// `TIMELINE_LOGS=<folder of segments>` prints what they give, to compare with drive_timeline.py.
#[test]
#[ignore = "needs recorded logs"]
fn print_recorded_logs() {
    let mut folders: Vec<_> = fs::read_dir(std::env::var("TIMELINE_LOGS").unwrap())
        .unwrap()
        .map(|entry| entry.unwrap().path())
        .collect();
    folders.sort();
    for folder in folders {
        let name = folder.file_name().unwrap().to_string_lossy().into_owned();
        let result = drive_timeline::segment(&folder, || true).unwrap();
        println!("LOG {}", json!([name, result]));
    }
}
