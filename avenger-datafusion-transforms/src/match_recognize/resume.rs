//! A prioritized, resumable interpreter for one append-only partition.
//! An unfinished preferred path always outranks a later alternative. Reaching
//! the end of a delivery therefore suspends the interpreter, never settles it.
use super::{Match, Pattern, Program, pattern::Inst};
use std::{collections::VecDeque, sync::Arc};

pub fn validate(pattern: &Pattern) -> Result<(), String> {
    fn walk(p: &Pattern) -> Result<(), String> {
        match p {
            Pattern::Anchor(_) => Err("Stream patterns cannot use anchors".into()),
            Pattern::Repeat { body, .. } => {
                if body.matches_empty() {
                    return Err("A repeated stream pattern must consume a row".into());
                }
                walk(body)
            }
            Pattern::Concat(parts) | Pattern::Alternation(parts) => parts.iter().try_for_each(walk),
            _ => Ok(()),
        }
    }
    walk(pattern)?;
    if pattern.matches_empty() {
        return Err("A stream match must consume at least one row".into());
    }
    Ok(())
}

#[derive(Default)]
struct Row {
    flags: Vec<bool>,
    seen: Vec<u64>,
    label: usize,
}

/// A validated, compiled stream pattern shared across partitions.
#[derive(Clone)]
pub struct ResumeProgram(Arc<Program>);

impl ResumeProgram {
    pub fn compile(pattern: &Pattern) -> Result<Self, String> {
        validate(pattern)?;
        Ok(Self(Arc::new(Program::compile(pattern)?)))
    }
}

/// Offsets returned by this interpreter are absolute within the filtered
/// input. The caller owns payloads and may drop everything before `start`.
pub struct Resume {
    program: ResumeProgram,
    rows: VecDeque<Row>,
    start: usize,
    pc: usize,
    offset: usize,
    alternatives: Vec<(usize, usize)>,
    count: u64,
    words: usize,
}

impl Resume {
    pub fn new(pattern: &Pattern) -> Result<Self, String> {
        Ok(Self::from_program(ResumeProgram::compile(pattern)?))
    }

    pub fn from_program(program: ResumeProgram) -> Self {
        Self {
            program,
            rows: VecDeque::new(),
            start: 0,
            pc: 0,
            offset: 0,
            alternatives: vec![],
            count: 0,
            words: 0,
        }
    }

    pub fn is_idle(&self) -> bool {
        self.rows.len() <= 1
    }

    pub fn start(&self) -> usize {
        self.start
    }
    pub fn retained_bytes(&self) -> usize {
        self.words * 8
            + self.rows.capacity() * size_of::<Row>()
            + self.alternatives.capacity() * size_of::<(usize, usize)>()
    }
    fn advance(&mut self, n: usize) {
        debug_assert!(n > 0);
        for r in self.rows.drain(..n) {
            self.words -= r.seen.capacity() + r.flags.capacity().div_ceil(8)
        }
        self.start += n;
        self.offset = 0;
        self.pc = 0;
        self.alternatives.clear();
        // Give back exceptional allocations when a long gesture settles.
        // Keep the usual small buffers across matches.
        if self.rows.len() <= 1 {
            if self.rows.capacity() > 1024 {
                self.rows.shrink_to_fit();
            }
            if self.alternatives.capacity() > 1024 {
                self.alternatives.shrink_to_fit();
            }
        }
    }

    /// A single row can explore many alternatives before it settles. Stop
    /// inside that walk if the state outgrows the producer's budget. An
    /// error is terminal for this matcher.
    pub fn feed(
        &mut self,
        flags: Vec<bool>,
        out: &mut Vec<Match>,
        limit: usize,
    ) -> Result<(), &'static str> {
        if self.rows.is_empty() {
            self.rows.push_back(Row::default())
        }
        self.words += flags.capacity().div_ceil(8);
        self.rows.back_mut().unwrap().flags = flags;
        self.rows.push_back(Row::default());
        while self.rows.len() > 1 {
            if self.retained_bytes() > limit {
                return Err("Stream matcher exceeded its memory budget");
            }
            let inst = self.program.0.insts[self.pc];
            if matches!(inst, Inst::Label(_)) && self.offset + 1 == self.rows.len() {
                return Ok(());
            }
            let row = &mut self.rows[self.offset];
            let word = self.pc / 64;
            let bit = 1u64 << (self.pc % 64);
            if row.seen.len() <= word {
                let old = row.seen.capacity();
                row.seen.resize(word + 1, 0);
                self.words += row.seen.capacity() - old;
            }
            if row.seen[word] & bit == 0 {
                row.seen[word] |= bit;
                match inst {
                    Inst::Jump(next) => {
                        self.pc = next;
                        continue;
                    }
                    Inst::Split(first, second) => {
                        self.alternatives.push((second, self.offset));
                        self.pc = first;
                        continue;
                    }
                    Inst::Label(v) => {
                        if row.flags.get(v).copied().unwrap_or(false) {
                            row.label = v;
                            self.pc += 1;
                            self.offset += 1;
                            continue;
                        }
                    }
                    Inst::Match => {
                        self.count += 1;
                        out.push(Match {
                            number: self.count,
                            start: self.start,
                            variables: self
                                .rows
                                .iter()
                                .take(self.offset)
                                .map(|r| r.label)
                                .collect(),
                        });
                        self.rows[self.offset].seen.fill(0);
                        self.advance(self.offset);
                        continue;
                    }
                    Inst::Anchor(_) => unreachable!("anchors failed validation"),
                }
            }
            // A failed suffix remains dead when another start reaches it.
            if let Some((pc, offset)) = self.alternatives.pop() {
                self.pc = pc;
                self.offset = offset;
            } else {
                self.advance(1)
            }
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::match_recognize::{Skip, matches};
    #[test]
    fn compare_settled_prefixes() {
        use Pattern::*;
        for greedy in [true, false] {
            let many = Repeat {
                body: Box::new(Variable(0)),
                min: 1,
                max: None,
                greedy,
            };
            for pattern in [
                many.clone(),
                Alternation(vec![Concat(vec![many.clone(), Variable(1)]), Variable(0)]),
                Concat(vec![many.clone(), Variable(1)]),
            ] {
                let p = Program::compile(&pattern).unwrap();
                for bits in 0..4096u32 {
                    let mut machine = Resume::new(&pattern).unwrap();
                    let mut out = vec![];
                    let meets = |i: usize, v: usize| i < 6 && bits & (1 << (2 * i + v)) != 0;
                    for i in 0..7 {
                        machine
                            .feed(vec![meets(i, 0), meets(i, 1)], &mut out, usize::MAX)
                            .unwrap();
                        let reference = matches(&p, i + 1, meets, Skip::PastLastRow, false);
                        assert!(reference.starts_with(&out));
                        if i == 6 {
                            assert_eq!(reference, out)
                        }
                    }
                }
            }
        }
    }

    #[test]
    fn long_matches_release_their_buffers_and_respect_the_limit() {
        let pattern = Pattern::Repeat {
            body: Box::new(Pattern::Variable(0)),
            min: 1,
            max: None,
            greedy: true,
        };
        let mut machine = Resume::new(&pattern).unwrap();
        let mut out = vec![];
        for _ in 0..4096 {
            machine.feed(vec![true], &mut out, usize::MAX).unwrap();
        }
        machine.feed(vec![false], &mut out, usize::MAX).unwrap();
        assert_eq!(out[0].variables.len(), 4096);
        assert!(machine.retained_bytes() < 4096);

        let mut alternatives =
            Resume::new(&Pattern::Alternation(vec![Pattern::Variable(0); 4096])).unwrap();
        assert!(alternatives.feed(vec![false], &mut out, 1024).is_err());
    }

    #[test]
    fn no_word_limit() {
        let mut m =
            Resume::new(&Pattern::Concat((0..130).map(Pattern::Variable).collect())).unwrap();
        let mut out = vec![];
        for _ in 0..130 {
            m.feed(vec![true; 130], &mut out, usize::MAX).unwrap()
        }
        assert_eq!(out[0].variables, (0..130).collect::<Vec<_>>());
    }

    #[test]
    fn shared_program_and_idle_detection() {
        let pattern = Pattern::Concat(vec![Pattern::Variable(0), Pattern::Variable(1)]);
        let shared = ResumeProgram::compile(&pattern).unwrap();
        let mut a = Resume::from_program(shared.clone());
        let mut b = Resume::from_program(shared);
        assert!(a.is_idle());
        assert!(b.is_idle());

        let mut out_a = vec![];
        let mut out_b = vec![];
        // Unmatched row settles immediately -> stays idle.
        a.feed(vec![false, false], &mut out_a, usize::MAX).unwrap();
        assert!(a.is_idle());
        assert!(out_a.is_empty());

        // Start match in `a`, leaving `b` idle.
        a.feed(vec![true, false], &mut out_a, usize::MAX).unwrap();
        assert!(!a.is_idle());
        assert!(b.is_idle());

        // Close match in `a` -> back to idle.
        a.feed(vec![false, true], &mut out_a, usize::MAX).unwrap();
        assert!(a.is_idle());
        assert_eq!(out_a.len(), 1);
        assert_eq!(out_a[0].variables, vec![0, 1]);

        // Separate partition `b` stays independent.
        b.feed(vec![true, false], &mut out_b, usize::MAX).unwrap();
        assert!(!b.is_idle());
        assert!(out_b.is_empty());
        b.feed(vec![false, true], &mut out_b, usize::MAX).unwrap();
        assert!(b.is_idle());
        assert_eq!(out_b.len(), 1);
        assert_eq!(out_b[0].number, 1);
    }
}
