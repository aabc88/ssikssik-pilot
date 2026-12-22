use super::*;
use std::time::{Duration, Instant};

#[derive(Default)]
struct Graph {
    state: u32,
    saved: u32,
    restores: usize,
    corrupt: bool,
}
impl Runtime for Graph {
    fn checkpoint(&mut self, restore: bool) -> Result<(), Error> {
        if restore {
            if self.corrupt {
                return Err(Error::Contract("bad state"));
            }
            self.state = self.saved;
            self.restores += 1;
        } else {
            self.saved = self.state;
        }
        Ok(())
    }
    fn reset(&mut self) -> Result<(), Error> {
        self.state = 0;
        Ok(())
    }
    fn run(&mut self, _: &[u8], _: &Info, out: &mut [u8]) -> Result<(), Error> {
        self.state += 1;
        let value = if self.state == 1 { 1.0f32 } else { f32::NAN };
        out.copy_from_slice(&value.to_le_bytes());
        Ok(())
    }
}
#[test]
fn rollback_skips_publication_for_one_frame_only() {
    let mut graph = Graph::default();
    let info = Info {
        size: 8,
        input_bytes: 4,
        output_count: 1,
        layout: Default::default(),
        input_shapes: Default::default(),
        output_slices: Default::default(),
        checkpoint: "test".into(),
        frame_size: 0,
    };
    let file = tempfile::tempfile().unwrap();
    let mut replies = vec![];
    assert!(serve(&mut graph, &file, &info, &mut &b"rpr"[..], &mut replies).is_err());
    assert!(replies.ends_with(b"\n1\nh\n"));
    assert_eq!(graph.restores, 1);
    assert_eq!(graph.saved, 1);
    let mut bytes = [0; 4];
    file.read_exact_at(&mut bytes, 4).unwrap();
    assert_eq!(f32::from_le_bytes(bytes), 1.);
}
#[test]
fn never_hold_first_late_or_unrestorable_output() {
    let mut graph = Graph::default();
    let bad = f32::INFINITY.to_le_bytes();
    let mut last = None;
    assert!(accept_output(&mut graph, &mut last, &bad).is_err());
    last = Some(Instant::now() - Duration::from_millis(101));
    assert!(accept_output(&mut graph, &mut last, &bad).is_err());
    graph.corrupt = true;
    last = Some(Instant::now());
    assert!(accept_output(&mut graph, &mut last, &bad).is_err());
    assert_eq!(graph.restores, 0);
}
#[test]
fn valid_result_renews_checkpoint_after_a_hold() {
    let mut graph = Graph::default();
    let mut last = None;
    for n in [1, 2] {
        graph.state = n;
        assert!(accept_output(&mut graph, &mut last, &1f32.to_le_bytes()).unwrap());
        graph.state = 99;
        assert!(!accept_output(&mut graph, &mut last, &f32::NAN.to_le_bytes()).unwrap());
        assert_eq!(graph.state, n);
    }
}
