use super::{
    context::Context,
    runner::{Completed, Failure},
};
use crate::{json_fields::set, Value};
use std::{fs::File, io::Read, path::Path, time::Duration};

fn read(path: &Path) -> Option<Value> {
    let mut text = String::new();
    File::open(path)
        .ok()?
        .take(128)
        .read_to_string(&mut text)
        .ok()?;
    let mut fields = text.split_ascii_whitespace();
    let value = match fields.next()? {
        "download" => {
            let received = fields.next()?.parse::<u64>().ok()?;
            let total = fields.next()?.parse::<u64>().ok()?;
            if total == 0 || received > total || total > (1_u64 << 53) - 1 {
                return None;
            }
            Value::object([
                ("phase", Value::text("download")),
                ("received", Value::integer(received)),
                ("total", Value::integer(total)),
            ])
        }
        "applying" => Value::object([("phase", Value::text("applying"))]),
        _ => return None,
    };
    fields.next().is_none().then_some(value)
}

impl Context {
    pub(super) async fn download_runtime_stage(
        &self,
        argv: &[String],
        allow_onroad: bool,
    ) -> Result<Completed, Failure> {
        let launch = async |args: &[String]| {
            if allow_onroad {
                self.download_manual_pull(args, 900).await
            } else {
                self.download(args, 900).await
            }
        };
        let Some(id) = &self.id else {
            return launch(argv).await;
        };
        let Ok(directory) = tempfile::tempdir() else {
            return launch(argv).await;
        };
        let path = directory.path().join("transfer");
        let mut args = vec![
            "env".to_owned(),
            format!("SSIKSSIK_WEB_UPDATE_STATUS={}", path.display()),
        ];
        args.extend_from_slice(argv);
        let job = launch(&args);
        tokio::pin!(job);
        let mut previous = None;
        let mut ticker = tokio::time::interval(Duration::from_millis(250));
        loop {
            tokio::select! {
                result = &mut job => return result,
                _ = ticker.tick() => {
                    let Some(progress) = read(&path) else { continue };
                    if previous.as_ref() == Some(&progress) {
                        continue;
                    }
                    previous = Some(progress.clone());
                    // Telemetry is optional and must not gate or interrupt installation.
                    if let Err(error) = self.jobs.change(id, |job| set(job, "runtime_transfer", progress)) {
                        eprintln!("Tools runtime progress: {error}");
                    }
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn accepts_exact_bytes_and_application_but_rejects_invalid_samples() {
        let temp = tempfile::tempdir().unwrap();
        let path = temp.path().join("transfer");
        for invalid in [
            "",
            "download 12 11\n",
            "download 0 0\n",
            "download 12 24 extra\n",
        ] {
            std::fs::write(&path, invalid).unwrap();
            assert!(read(&path).is_none());
        }
        std::fs::write(&path, "download 12 24\n").unwrap();
        let sample = read(&path).unwrap();
        assert!(sample.get("received").number_eq(12));
        assert!(sample.get("total").number_eq(24));
        std::fs::write(&path, "applying\n").unwrap();
        assert!(read(&path).unwrap().get("phase").text_eq("applying"));
    }
}
