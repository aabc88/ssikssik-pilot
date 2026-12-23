use super::{Host, Memory, Op, Program};
use crate::Error;

pub struct Execution {
    pub(super) program: Program,
    pub(super) initial: Vec<u64>,
    pub(super) values: Vec<u64>,
}
impl Execution {
    pub fn run(&mut self, memory: &mut Memory, host: &mut impl Host) -> Result<(), Error> {
        self.values.copy_from_slice(&self.initial);
        let mut pc = 0;
        while let Some(node) = self.program.nodes.get(pc) {
            host.poll()?;
            let get = |i: usize| self.values[node.src[i]];
            let a = node.src.first().map_or(0, |&s| self.values[s]);
            let value = match node.op {
                Op::Argument { .. } | Op::Local { .. } | Op::Data { .. } => self.values[pc],
                Op::Constant { value } => value,
                Op::Index { stride } => a
                    .checked_add(
                        get(1)
                            .checked_mul(stride)
                            .ok_or(Error::Contract("HCQ pointer multiplication overflow"))?,
                    )
                    .ok_or(Error::Contract("HCQ pointer addition overflow"))?,
                Op::Cast | Op::Bitcast | Op::After => a,
                Op::Load => memory.scalar(a, node.bits)?,
                Op::Store => {
                    memory.write(
                        a,
                        &get(1).to_le_bytes()[..usize::from(node.bits.div_ceil(8))],
                    )?;
                    0
                }
                Op::Add => a.wrapping_add(get(1)),
                Op::Sub => a.wrapping_sub(get(1)),
                Op::Mul => a.wrapping_mul(get(1)),
                Op::Neg => a.wrapping_neg(),
                Op::Cdiv => if node.signed {
                    (a as i64)
                        .checked_div(get(1) as i64)
                        .map(|value| value as u64)
                } else {
                    a.checked_div(get(1))
                }
                .ok_or(Error::Contract("HCQ integer division undefined"))?,
                Op::And => a & get(1),
                Op::Or => a | get(1),
                Op::Xor => a ^ get(1),
                Op::Shl | Op::Shr => {
                    let shift =
                        u32::try_from(get(1)).map_err(|_| Error::Contract("HCQ shift overflow"))?;
                    if shift >= u32::from(node.bits) {
                        return Err(Error::Contract("HCQ shift outside scalar width"));
                    }
                    match node.op {
                        Op::Shl => a << shift,
                        Op::Shr if node.signed => ((a as i64) >> shift) as u64,
                        Op::Shr => a >> shift,
                        _ => unreachable!(),
                    }
                }
                Op::Less => u64::from(if self.program.nodes[node.src[0]].signed {
                    (a as i64) < (get(1) as i64)
                } else {
                    a < get(1)
                }),
                Op::NotEqual => u64::from(a != get(1)),
                Op::Equal => u64::from(a == get(1)),
                Op::Where => {
                    if a != 0 {
                        get(1)
                    } else {
                        get(2)
                    }
                }
                Op::Function { function } => {
                    if a != function.token() {
                        return Err(Error::Contract("HCQ external function binding mismatch"));
                    }
                    a
                }
                Op::Call => {
                    let Op::Function { function } = self.program.nodes[node.src[0]].op else {
                        return Err(Error::Contract("HCQ call target is not a function"));
                    };
                    let mut args = [0; 8];
                    for (out, &source) in args.iter_mut().zip(&node.src[1..]) {
                        *out = self.values[source];
                    }
                    host.call(function, &args[..node.src.len() - 1], memory)?
                }
                Op::Range => {
                    if !node.conditional_loop() && a == 0 {
                        pc = self.program.ends[pc] + 1;
                        continue;
                    }
                    0
                }
                Op::End => {
                    let begin = node.src[1];
                    let range = &self.program.nodes[begin];
                    let again = if range.conditional_loop() {
                        node.src.get(2).is_none_or(|&s| self.values[s] != 0)
                    } else {
                        self.values[begin] = self.values[begin]
                            .checked_add(1)
                            .ok_or(Error::Contract("HCQ loop counter overflow"))?;
                        self.values[begin] < self.values[range.src[0]]
                    };
                    if again {
                        pc = begin + 1;
                        continue;
                    }
                    0
                }
                Op::ClockGettime => {
                    // HCQ's fence clock is CLOCK_MONOTONIC. Arbitrary host clocks
                    // are not part of the imported dispatcher contract.
                    if a != 1 {
                        return Err(Error::Contract("HCQ fence clock is not monotonic"));
                    }
                    let time = rustix::time::clock_gettime(rustix::time::ClockId::Monotonic);
                    let mut bytes = [0; 16];
                    bytes[..8].copy_from_slice(&(time.tv_sec as i64).to_le_bytes());
                    bytes[8..].copy_from_slice(&(time.tv_nsec as i64).to_le_bytes());
                    memory.write(get(1), &bytes)?;
                    0
                }
                Op::If => {
                    if a == 0 {
                        pc = self.program.ends[pc] + 1;
                        continue;
                    }
                    0
                }
                Op::Endif | Op::Noop => 0,
            };
            self.values[pc] = node.normalize(value);
            pc += 1;
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::hcq_vm::Function;

    struct Idle;
    impl Host for Idle {
        fn poll(&mut self) -> Result<(), Error> {
            Ok(())
        }
        fn call(&mut self, _: Function, _: &[u64], _: &mut Memory) -> Result<u64, Error> {
            unreachable!()
        }
    }
    /// Counts loop passes in a caller-owned word and stops below `limit`.
    fn passes(ordering: serde_json::Value, bits: u8, limit: u64) -> u64 {
        let mut nodes = vec![
            serde_json::json!({"op":{"kind":"argument","slot":0},"src":[],"bits":64,"pointer":true}),
            serde_json::json!({"op":{"kind":"constant","value":1},"src":[],"bits":64}),
            serde_json::json!({"op":{"kind":"constant","value":limit},"src":[],"bits":64}),
        ];
        nodes.extend(ordering.as_array().unwrap().iter().cloned());
        let begin = nodes.len();
        nodes.extend([
            serde_json::json!({"op":{"kind":"range"},"src":[begin - 1],"bits":bits}),
            serde_json::json!({"op":{"kind":"load"},"src":[0],"bits":64}),
            serde_json::json!({"op":{"kind":"add"},"src":[begin + 1, 1],"bits":64}),
            serde_json::json!({"op":{"kind":"store"},"src":[0, begin + 2],"bits":64}),
            serde_json::json!({"op":{"kind":"less"},"src":[begin + 2, 2],"bits":1}),
        ]);
        let end = if bits == 0 {
            vec![begin + 3, begin, begin + 4]
        } else {
            vec![begin + 3, begin]
        };
        nodes.push(serde_json::json!({"op":{"kind":"end"},"src":end}));
        let mut memory = Memory::default();
        let word = memory.allocate(vec![0; 8]).unwrap();
        Program::parse(&serde_json::to_vec(&nodes).unwrap())
            .unwrap()
            .bind(&mut memory, &[word])
            .unwrap()
            .run(&mut memory, &mut Idle)
            .unwrap();
        memory.scalar(word, 64).unwrap()
    }
    #[test]
    fn conditional_loop_runs_until_its_condition_clears() {
        let noop = serde_json::json!({"op":{"kind":"noop"},"src":[]});
        let after = |source: usize| serde_json::json!({"op":{"kind":"after"},"src":[source, 1]});
        for ordering in [
            serde_json::json!([noop]),
            serde_json::json!([noop, after(3)]),
            serde_json::json!([noop, after(3), after(4)]),
        ] {
            assert_eq!(passes(ordering.clone(), 0, 3), 3);
            // The body runs once before its condition is first checked.
            assert_eq!(passes(ordering, 0, 0), 1);
        }
    }
    #[test]
    fn counted_loop_uses_its_trip_count_through_ordering() {
        for count in [0, 1, 4] {
            let trips = serde_json::json!({"op":{"kind":"constant","value":count},"src":[],"bits":32,"signed":true});
            let after =
                serde_json::json!({"op":{"kind":"after"},"src":[3, 1],"bits":32,"signed":true});
            assert_eq!(passes(serde_json::json!([trips]), 32, 0), count);
            assert_eq!(passes(serde_json::json!([trips, after]), 32, 0), count);
        }
    }
}
