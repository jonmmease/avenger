//! Prefix-stable ALL ROWS PER MATCH. Every accepted prefix can end now,
//! so no event needs a correction if the next row closes the gesture.
use super::Pattern;

#[derive(Clone)]
pub struct Live {
    start: usize,
    motion: Option<usize>,
    endings: Vec<usize>,
    open: bool,
}
impl Live {
    pub fn new(pattern: &Pattern) -> Result<Self, String> {
        use Pattern::*;
        let invalid = || {
            "ALL ROWS PER MATCH needs a start label, optionally motion* and an optional ending such as (release | cancel)?".to_string()
        };
        let parts = match pattern {
            Concat(parts) => parts.as_slice(),
            p => std::slice::from_ref(p),
        };
        let [Variable(start), tail @ ..] = parts else {
            return Err(invalid());
        };
        let mut rest = tail;
        let mut motion = None;
        if let [
            Repeat {
                body,
                min: 0,
                max: None,
                greedy: true,
            },
            tail @ ..,
        ] = rest
        {
            let Variable(v) = body.as_ref() else {
                return Err(invalid());
            };
            motion = Some(*v);
            rest = tail;
        }
        let mut endings = vec![];
        if !rest.is_empty() {
            let [
                Repeat {
                    body,
                    min: 0,
                    max: Some(1),
                    greedy: true,
                },
            ] = rest
            else {
                return Err(invalid());
            };
            let choices = match body.as_ref() {
                Alternation(ps) => ps.as_slice(),
                p => std::slice::from_ref(p),
            };
            for p in choices {
                let Variable(v) = p else {
                    return Err(invalid());
                };
                endings.push(*v);
            }
        }
        Ok(Self {
            start: *start,
            motion,
            endings,
            open: false,
        })
    }

    pub fn feed(&mut self, met: impl Fn(usize) -> bool) -> Option<usize> {
        if self.open {
            if let Some(motion) = self.motion.filter(|&v| met(v)) {
                return Some(motion);
            }
            self.open = false;
            if let Some(end) = self.endings.iter().copied().find(|&v| met(v)) {
                return Some(end);
            }
        }
        if !met(self.start) {
            return None;
        }
        self.open = self.motion.is_some() || !self.endings.is_empty();
        Some(self.start)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::match_recognize::{Program, Skip, matches};
    #[test]
    fn label_priority_agrees_with_all_batch_prefixes() {
        use Pattern::*;
        let p = Concat(vec![
            Variable(0),
            Repeat {
                body: Box::new(Variable(1)),
                min: 0,
                max: None,
                greedy: true,
            },
            Repeat {
                body: Box::new(Alternation(vec![Variable(2), Variable(3)])),
                min: 0,
                max: Some(1),
                greedy: true,
            },
        ]);
        let program = Program::compile(&p).unwrap();
        for mask in 0..65536u32 {
            let mut live = Live::new(&p).unwrap();
            let mut emitted = vec![];
            let meets = |i: usize, v: usize| mask & (1 << (4 * i + v)) != 0;
            for i in 0..4 {
                if let Some(v) = live.feed(|v| meets(i, v)) {
                    emitted.push((i, v))
                }
                let expected = matches(&program, i + 1, meets, Skip::PastLastRow, false)
                    .into_iter()
                    .flat_map(|m| {
                        m.variables
                            .into_iter()
                            .enumerate()
                            .map(move |(j, v)| (m.start + j, v))
                    })
                    .collect::<Vec<_>>();
                assert_eq!(emitted, expected);
            }
        }
    }
}
