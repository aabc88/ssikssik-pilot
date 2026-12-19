use super::{super::selectors, plan::Plan};
use crate::http::RoutedBody;
use bytes::Bytes;
use http_body_util::{BodyExt, Either, StreamBody};
use hyper::body::Frame;
use serde_json::json;
use std::{
    io::{self, BufWriter, Read, Write},
    os::unix::fs::MetadataExt,
    path::Path,
};
use tokio::sync::mpsc;

const CHUNK: usize = 256 * 1024;

struct Sender(mpsc::Sender<io::Result<Frame<Bytes>>>);
impl Write for Sender {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        let data = &bytes[..bytes.len().min(CHUNK)];
        self.0
            .blocking_send(Ok(Frame::data(Bytes::copy_from_slice(data))))
            .map_err(|_| io::ErrorKind::BrokenPipe)?;
        Ok(data.len())
    }
    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

// One queued chunk bounds the memory used by a slow reader. Dropping the body
// wakes the blocking writer with BrokenPipe, releasing the current recording.
pub(super) fn body(
    write: impl FnOnce(&mut dyn Write) -> io::Result<()> + Send + 'static,
) -> RoutedBody {
    let (tx, mut rx) = mpsc::channel(1);
    tokio::task::spawn_blocking(move || {
        let mut out = BufWriter::with_capacity(CHUNK, Sender(tx));
        if let Err(error) = write(&mut out).and_then(|_| out.flush()) {
            let _ = out.get_ref().0.blocking_send(Err(error));
        }
    });
    Either::Right(
        StreamBody::new(futures_util::stream::poll_fn(move |cx| rx.poll_recv(cx))).boxed_unsync(),
    )
}

fn member<W: Write>(
    tar: &mut tar::Builder<W>,
    path: &str,
    size: u64,
    modified: u64,
    data: impl Read,
) -> io::Result<()> {
    let mut header = tar::Header::new_gnu();
    header.set_mode(0o644);
    header.set_size(size);
    header.set_mtime(modified);
    let mut payload = data.take(size);
    tar.append_data(&mut header, path, &mut payload)?;
    if payload.limit() != 0 {
        return Err(io::ErrorKind::UnexpectedEof.into());
    }
    Ok(())
}

pub(super) fn archive(out: &mut dyn Write, root: &Path, mut plan: Plan) -> io::Result<()> {
    let mut tar = tar::Builder::new(out);
    let mut omitted = Vec::new();
    for segment in &mut plan.segments {
        let directory = root.join(&segment.name);
        for mut item in std::mem::take(&mut segment.files) {
            let Ok((file, metadata)) = selectors::open_recording(&directory, item.name) else {
                omitted
                    .push(json!({"segment": segment.name, "kind": item.kind, "file": item.name}));
                continue;
            };
            item.size = metadata.len();
            let path = format!("{}/{}", segment.name, item.name);
            member(
                &mut tar,
                &path,
                item.size,
                metadata.mtime().try_into().unwrap_or(0),
                file,
            )?;
            segment.files.push(item);
        }
    }
    let mut manifest = plan.summary();
    manifest["omittedWhileStreaming"] = omitted.into();
    let bytes = serde_json::to_vec_pretty(&manifest)?;
    member(
        &mut tar,
        "manifest.json",
        bytes.len() as u64,
        0,
        bytes.as_slice(),
    )?;
    tar.finish()
}
