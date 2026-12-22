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

#[derive(Clone)]
pub struct LiveProgram {
    program: Program,
    can_continue: Vec<bool>,
}

pub struct LiveScratch {
    seen: Vec<u32>,
    epoch: u32,
    stack: Vec<usize>,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct LiveState {
    place: Option<usize>,
}

impl LiveState {
    pub fn is_idle(&self) -> bool {
        self.place.is_none()
    }

    pub fn reset(&mut self) {
        self.place = None;
    }
}

impl LiveProgram {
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
        let can_continue = compute_can_continue(&program);
        Ok(Self {
            program,
            can_continue,
        })
    }

    pub fn scratch(&self) -> LiveScratch {
        LiveScratch {
            seen: vec![0; self.program.insts.len()],
            epoch: 0,
            stack: Vec::new(),
        }
    }

    fn step(
        &self,
        scratch: &mut LiveScratch,
        start_pc: usize,
        met: &impl Fn(usize) -> bool,
    ) -> Option<(usize, usize)> {
        step_program(&self.program, scratch, start_pc, met)
    }

    /// Feeds one row for `state` and returns `(variable, started_new_match)` when kept.
    pub fn feed(
        &self,
        state: &mut LiveState,
        scratch: &mut LiveScratch,
        met: impl Fn(usize) -> bool,
    ) -> Option<(usize, bool)> {
        if let Some(pc) = state.place {
            if let Some((v, next_pc)) = self.step(scratch, pc, &met) {
                state.place = self.can_continue[next_pc].then_some(next_pc);
                return Some((v, false));
            }
            state.place = None;
        }
        if let Some((v, next_pc)) = self.step(scratch, 0, &met) {
            state.place = self.can_continue[next_pc].then_some(next_pc);
            return Some((v, true));
        }
        None
    }
}

fn step_program(
    program: &Program,
    scratch: &mut LiveScratch,
    start_pc: usize,
    met: &impl Fn(usize) -> bool,
) -> Option<(usize, usize)> {
    scratch.epoch = scratch.epoch.wrapping_add(1);
    if scratch.epoch == 0 {
        scratch.seen.fill(0);
        scratch.epoch = 1;
    }
    scratch.stack.clear();
    scratch.stack.push(start_pc);
    while let Some(pc) = scratch.stack.pop() {
        if scratch.seen[pc] == scratch.epoch {
            continue;
        }
        scratch.seen[pc] = scratch.epoch;
        match program.insts[pc] {
            Inst::Jump(target) => scratch.stack.push(target),
            Inst::Split(first, second) => {
                scratch.stack.push(second);
                scratch.stack.push(first);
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

fn compute_can_continue(program: &Program) -> Vec<bool> {
    #[derive(Clone, Copy, PartialEq, Eq)]
    enum Memo {
        Unvisited,
        OnPath,
        Cycle,
        Done(bool),
    }

    let n = program.insts.len();
    let mut memo = vec![Memo::Unvisited; n];
    let mut can_continue = vec![false; n];
    let mut path = Vec::new();
    let mut scratch = LiveScratch {
        seen: vec![0; n],
        epoch: 0,
        stack: Vec::new(),
    };

    for start in 0..n {
        if let Memo::Done(res) = memo[start] {
            can_continue[start] = res;
            continue;
        }
        path.clear();
        let mut cur = start;
        let resolved = loop {
            match memo[cur] {
                Memo::Done(res) => break Some(res),
                Memo::OnPath | Memo::Cycle => break None,
                Memo::Unvisited => {
                    memo[cur] = Memo::OnPath;
                    path.push(cur);
                    match program.insts[cur] {
                        Inst::Jump(target) => cur = target,
                        Inst::Split(first, _) => cur = first,
                        Inst::Label(_) => break Some(true),
                        Inst::Match => break Some(false),
                        Inst::Anchor(_) => unreachable!("anchors failed validation"),
                    }
                }
            }
        };
        if let Some(res) = resolved {
            for &pc in &path {
                memo[pc] = Memo::Done(res);
                can_continue[pc] = res;
            }
        } else {
            for &pc in &path {
                memo[pc] = Memo::Cycle;
            }
            can_continue[start] = step_program(program, &mut scratch, start, &|_| true).is_some();
        }
    }
    can_continue
}

pub struct Live {
    program: LiveProgram,
    scratch: LiveScratch,
    state: LiveState,
}

impl Live {
    pub fn new(pattern: &Pattern) -> Result<Self, LiveError> {
        let program = LiveProgram::new(pattern)?;
        let scratch = program.scratch();
        Ok(Self {
            program,
            scratch,
            state: LiveState::default(),
        })
    }

    pub fn is_idle(&self) -> bool {
        self.state.is_idle()
    }

    /// Feeds one row and returns `(variable, started_new_match)` when kept.
    pub fn feed(&mut self, met: impl Fn(usize) -> bool) -> Option<(usize, bool)> {
        self.program.feed(&mut self.state, &mut self.scratch, met)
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

    #[test]
    fn shared_program_eager_idle_and_large_reluctant_chain() {
        use Pattern::*;

        // press repeat* release?: active after press/repeat, immediately idle after release.
        let hold = Concat(vec![Variable(0), star(Variable(1)), opt(Variable(2))]);
        let prog = LiveProgram::new(&hold).unwrap();
        let mut scratch = prog.scratch();
        let mut a = LiveState::default();
        let b = LiveState::default();
        assert!(a.is_idle() && b.is_idle());
        assert_eq!(prog.feed(&mut a, &mut scratch, |v| v == 0), Some((0, true)));
        assert!(!a.is_idle());
        assert!(b.is_idle());
        assert_eq!(
            prog.feed(&mut a, &mut scratch, |v| v == 1),
            Some((1, false))
        );
        assert!(!a.is_idle());
        assert_eq!(
            prog.feed(&mut a, &mut scratch, |v| v == 2),
            Some((2, false))
        );
        assert!(a.is_idle());

        // Single-row pattern `a`: idle immediately after every match.
        let single = LiveProgram::new(&Variable(0)).unwrap();
        let mut s_scratch = single.scratch();
        let mut s_state = LiveState::default();
        assert_eq!(
            single.feed(&mut s_state, &mut s_scratch, |v| v == 0),
            Some((0, true))
        );
        assert!(s_state.is_idle());

        // Reluctant `a b*?`: Match wins immediately over b, so idle right after `a`.
        let reluctant = Concat(vec![
            Variable(0),
            Repeat {
                body: Box::new(Variable(1)),
                min: 0,
                max: None,
                greedy: false,
            },
        ]);
        let r_prog = LiveProgram::new(&reluctant).unwrap();
        let mut r_scratch = r_prog.scratch();
        let mut r_state = LiveState::default();
        assert_eq!(
            r_prog.feed(&mut r_state, &mut r_scratch, |v| v == 0),
            Some((0, true))
        );
        assert!(r_state.is_idle());

        // Greedy `a b*`: stays active after `a` until a non-`b` arrives.
        let greedy = Concat(vec![Variable(0), star(Variable(1))]);
        let g_prog = LiveProgram::new(&greedy).unwrap();
        let mut g_scratch = g_prog.scratch();
        let mut g_state = LiveState::default();
        assert_eq!(
            g_prog.feed(&mut g_state, &mut g_scratch, |v| v == 0),
            Some((0, true))
        );
        assert!(!g_state.is_idle());
        assert_eq!(g_prog.feed(&mut g_state, &mut g_scratch, |_| false), None);
        assert!(g_state.is_idle());

        // Large chain of 10,000 reluctant optionals compiles in O(n) without stack overflow.
        let mut parts = vec![Variable(0)];
        parts.extend((0..10_000).map(|_| Repeat {
            body: Box::new(Variable(1)),
            min: 0,
            max: Some(1),
            greedy: false,
        }));
        let big = LiveProgram::new(&Concat(parts)).unwrap();
        let mut big_scratch = big.scratch();
        let mut big_state = LiveState::default();
        assert_eq!(
            big.feed(&mut big_state, &mut big_scratch, |v| v == 0),
            Some((0, true))
        );
        assert!(big_state.is_idle());
    }
}
