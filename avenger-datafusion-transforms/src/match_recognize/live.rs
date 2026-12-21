//! Prefix-closed `ALL ROWS PER MATCH`. Every accepted prefix can end now,
//! so no event needs a correction if the next row closes the gesture.
use super::{Pattern, Program, pattern::Inst, resume};
use std::fmt;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LiveError {
    Invalid(String),
    NotPrefixClosed(usize),
}

impl fmt::Display for LiveError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            LiveError::Invalid(message) => f.write_str(message),
            LiveError::NotPrefixClosed(variable) => write!(
                f,
                "ALL ROWS PER MATCH pattern is not prefix-closed after variable #{variable}"
            ),
        }
    }
}

impl std::error::Error for LiveError {}

pub struct Live {
    program: Program,
    place: Option<usize>,
    seen: Vec<u32>,
    epoch: u32,
    stack: Vec<usize>,
}

impl Live {
    pub fn new(pattern: &Pattern) -> Result<Self, LiveError> {
        resume::validate(pattern).map_err(LiveError::Invalid)?;
        let program = Program::compile(pattern).map_err(LiveError::Invalid)?;
        let n = program.insts.len();
        let mut preds = vec![vec![]; n];
        let mut reaches_match = vec![false; n];
        let mut worklist = Vec::new();
        for (pc, inst) in program.insts.iter().enumerate() {
            match *inst {
                Inst::Jump(target) => preds[target].push(pc),
                Inst::Split(first, second) => {
                    preds[first].push(pc);
                    preds[second].push(pc);
                }
                Inst::Match => {
                    reaches_match[pc] = true;
                    worklist.push(pc);
                }
                Inst::Label(_) | Inst::Anchor(_) => {}
            }
        }
        while let Some(u) = worklist.pop() {
            for &p in &preds[u] {
                if !reaches_match[p] {
                    reaches_match[p] = true;
                    worklist.push(p);
                }
            }
        }
        if reaches_match[0] {
            return Err(LiveError::Invalid(
                "A stream match must consume at least one row".into(),
            ));
        }
        for (pc, inst) in program.insts.iter().enumerate() {
            if let Inst::Label(v) = *inst
                && !reaches_match[pc + 1]
            {
                return Err(LiveError::NotPrefixClosed(v));
            }
        }
        Ok(Self {
            program,
            place: None,
            seen: vec![0; n],
            epoch: 0,
            stack: Vec::new(),
        })
    }

    fn step(&mut self, start_pc: usize, met: &impl Fn(usize) -> bool) -> Option<(usize, usize)> {
        self.epoch = self.epoch.wrapping_add(1);
        if self.epoch == 0 {
            self.seen.fill(0);
            self.epoch = 1;
        }
        self.stack.clear();
        self.stack.push(start_pc);
        while let Some(pc) = self.stack.pop() {
            if self.seen[pc] == self.epoch {
                continue;
            }
            self.seen[pc] = self.epoch;
            match self.program.insts[pc] {
                Inst::Jump(target) => self.stack.push(target),
                Inst::Split(first, second) => {
                    self.stack.push(second);
                    self.stack.push(first);
                }
                Inst::Match => return None,
                Inst::Label(v) => {
                    if met(v) {
                        return Some((v, pc + 1));
                    }
                }
                Inst::Anchor(_) => unreachable!("anchors failed validation"),
            }
        }
        None
    }

    /// Feeds one row and returns `(variable, started_new_match)` when kept.
    pub fn feed(&mut self, met: impl Fn(usize) -> bool) -> Option<(usize, bool)> {
        if let Some(pc) = self.place {
            if let Some((v, next_pc)) = self.step(pc, &met) {
                self.place = Some(next_pc);
                return Some((v, false));
            }
            self.place = None;
        }
        if let Some((v, next_pc)) = self.step(0, &met) {
            self.place = Some(next_pc);
            return Some((v, true));
        }
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::match_recognize::{Program, Skip, matches};

    fn opt(p: Pattern) -> Pattern {
        Pattern::Repeat {
            body: Box::new(p),
            min: 0,
            max: Some(1),
            greedy: true,
        }
    }

    fn star(p: Pattern) -> Pattern {
        Pattern::Repeat {
            body: Box::new(p),
            min: 0,
            max: None,
            greedy: true,
        }
    }

    fn check_all_prefixes(pattern: &Pattern, vars: usize, rows: usize) {
        let program = Program::compile(pattern).unwrap();
        let total = 1u32 << (vars * rows);
        for mask in 0..total {
            let mut live = Live::new(pattern).unwrap();
            let mut emitted = vec![];
            let meets = |i: usize, v: usize| mask & (1 << (vars * i + v)) != 0;
            for i in 0..rows {
                if let Some((v, started)) = live.feed(|v| meets(i, v)) {
                    emitted.push((i, v, started));
                }
                let expected = matches(&program, i + 1, meets, Skip::PastLastRow, false)
                    .into_iter()
                    .flat_map(|m| {
                        m.variables
                            .into_iter()
                            .enumerate()
                            .map(move |(j, v)| (m.start + j, v, j == 0))
                    })
                    .collect::<Vec<_>>();
                assert_eq!(emitted, expected, "mask={mask:#b} prefix={}", i + 1);
            }
        }
    }

    #[test]
    fn label_priority_agrees_with_all_batch_prefixes() {
        use Pattern::*;
        // Current shape: a b* (c | d)?
        check_all_prefixes(
            &Concat(vec![
                Variable(0),
                star(Variable(1)),
                opt(Alternation(vec![Variable(2), Variable(3)])),
            ]),
            4,
            4,
        );
        // a (b | c)* d?
        check_all_prefixes(
            &Concat(vec![
                Variable(0),
                star(Alternation(vec![Variable(1), Variable(2)])),
                opt(Variable(3)),
            ]),
            4,
            4,
        );
        // (a | b) c* d?
        check_all_prefixes(
            &Concat(vec![
                Alternation(vec![Variable(0), Variable(1)]),
                star(Variable(2)),
                opt(Variable(3)),
            ]),
            4,
            4,
        );
        // a b* c? b* d?
        check_all_prefixes(
            &Concat(vec![
                Variable(0),
                star(Variable(1)),
                opt(Variable(2)),
                star(Variable(1)),
                opt(Variable(3)),
            ]),
            4,
            4,
        );
        // a b{0,3} c?
        check_all_prefixes(
            &Concat(vec![
                Variable(0),
                Repeat {
                    body: Box::new(Variable(1)),
                    min: 0,
                    max: Some(3),
                    greedy: true,
                },
                opt(Variable(2)),
            ]),
            3,
            5,
        );
        // a b*? c?
        check_all_prefixes(
            &Concat(vec![
                Variable(0),
                Repeat {
                    body: Box::new(Variable(1)),
                    min: 0,
                    max: None,
                    greedy: false,
                },
                opt(Variable(2)),
            ]),
            3,
            5,
        );
        // Split DAG: a b? c? d?
        check_all_prefixes(
            &Concat(vec![
                Variable(0),
                opt(Variable(1)),
                opt(Variable(2)),
                opt(Variable(3)),
            ]),
            4,
            4,
        );
        // Single-row-only patterns: a and (a | b)
        check_all_prefixes(&Variable(0), 1, 6);
        check_all_prefixes(&Alternation(vec![Variable(0), Variable(1)]), 2, 5);
        // Multi-branch patterns exercising single-place vs multi-thread equivalence:
        // (a b?)+ and (a b?)+?
        check_all_prefixes(
            &Repeat {
                body: Box::new(Concat(vec![Variable(0), opt(Variable(1))])),
                min: 1,
                max: None,
                greedy: true,
            },
            2,
            6,
        );
        check_all_prefixes(
            &Repeat {
                body: Box::new(Concat(vec![Variable(0), opt(Variable(1))])),
                min: 1,
                max: None,
                greedy: false,
            },
            2,
            6,
        );
        // a (b c?)*
        check_all_prefixes(
            &Concat(vec![
                Variable(0),
                star(Concat(vec![Variable(1), opt(Variable(2))])),
            ]),
            3,
            5,
        );
        // (a b? | c d?)
        check_all_prefixes(
            &Alternation(vec![
                Concat(vec![Variable(0), opt(Variable(1))]),
                Concat(vec![Variable(2), opt(Variable(3))]),
            ]),
            4,
            4,
        );
    }

    #[test]
    fn invalid_and_large_split_dag_patterns() {
        use crate::match_recognize::Anchor;
        use Pattern::*;
        // Invalid patterns rejected with LiveError::Invalid
        for pattern in [
            Empty,
            Alternation(vec![]),
            Alternation(vec![Alternation(vec![]), Variable(0)]),
            Concat(vec![Anchor(Anchor::Start), Variable(0)]),
            Concat(vec![Variable(0), star(opt(Variable(1)))]),
        ] {
            assert!(
                matches!(Live::new(&pattern), Err(LiveError::Invalid(_))),
                "expected Invalid for {pattern:?}"
            );
        }

        // 40 consecutive optionals form a 2^40 Split DAG; seen dedup keeps feed O(|P|).
        let mut parts = vec![Variable(0)];
        parts.extend((0..40).map(|_| opt(Variable(1))));
        let mut live = Live::new(&Concat(parts)).unwrap();
        assert_eq!(live.feed(|v| v == 0), Some((0, true)));
        // Fails all 40 optional b branches and hits Match in O(|P|) steps.
        assert_eq!(live.feed(|_| false), None);
    }

    #[test]
    fn non_prefix_closed_patterns_report_the_blocking_label() {
        use Pattern::*;
        // a b+ c -> cannot end after a (needs b)
        let p = Concat(vec![
            Variable(0),
            Repeat {
                body: Box::new(Variable(1)),
                min: 1,
                max: None,
                greedy: true,
            },
            Variable(2),
        ]);
        assert_eq!(Live::new(&p).err(), Some(LiveError::NotPrefixClosed(0)));

        // a a -> cannot end after first a
        let p = Concat(vec![Variable(0), Variable(0)]);
        assert_eq!(Live::new(&p).err(), Some(LiveError::NotPrefixClosed(0)));

        // a b{3,} c? -> cannot end after a (needs b)
        let p = Concat(vec![
            Variable(0),
            Repeat {
                body: Box::new(Variable(1)),
                min: 3,
                max: None,
                greedy: true,
            },
            opt(Variable(2)),
        ]);
        assert_eq!(Live::new(&p).err(), Some(LiveError::NotPrefixClosed(0)));

        // (a | a b) c? -> second alternative has a followed by required b
        let p = Concat(vec![
            Alternation(vec![Variable(0), Concat(vec![Variable(0), Variable(1)])]),
            opt(Variable(2)),
        ]);
        assert_eq!(Live::new(&p).err(), Some(LiveError::NotPrefixClosed(0)));

        // a (b c)? -> cannot end after b (needs c)
        let p = Concat(vec![
            Variable(0),
            opt(Concat(vec![Variable(1), Variable(2)])),
        ]);
        assert_eq!(Live::new(&p).err(), Some(LiveError::NotPrefixClosed(1)));
    }
}
