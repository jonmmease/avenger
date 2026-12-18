wit_bindgen::generate!({path:"api.wit",world:"functions"});
use exports::avenger::neighbors::operations::*;
use std::collections::BTreeSet;
struct Functions;

impl Guest for Functions {
    fn knn(
        rows: u32,
        id: Vec<i64>,
        features: Vec<Vec<f64>>,
        neighbors: i64,
    ) -> Result<Edges, String> {
        let n = rows as usize;
        if n > 4096
            || n != id.len()
            || id.iter().collect::<BTreeSet<_>>().len() != n
            || features.is_empty()
            || features.len() > 64
            || features
                .iter()
                .any(|c| c.len() != n || !c.iter().all(|x| x.is_finite()))
        {
            return Err("invalid columns".into());
        }
        if neighbors < 1 || (n > 0 && neighbors >= i64::from(rows)) {
            return Err("invalid k".into());
        }
        let k = neighbors as usize;
        if n * k > 1_000_000 {
            return Err("too many edges".into());
        }
        let mut out = Edges {
            source_id: vec![],
            target_id: vec![],
            neighbor_rank: vec![],
            distance: vec![],
        };
        for i in 0..n {
            let mut best: Vec<(f64, i64)> = Vec::new();
            for j in 0..n {
                if i == j {
                    continue;
                }
                let d = features.iter().fold(0.0_f64, |a, f| a.hypot(f[i] - f[j]));
                if !d.is_finite() {
                    return Err("distance overflow".into());
                }
                let pos = best.partition_point(|p| *p < (d, id[j]));
                if pos < k {
                    best.insert(pos, (d, id[j]));
                    best.truncate(k)
                }
            }
            for (rank, (d, t)) in best.into_iter().enumerate() {
                out.source_id.push(id[i]);
                out.target_id.push(t);
                out.neighbor_rank.push(rank as i64 + 1);
                out.distance.push(d);
            }
        }
        Ok(out)
    }

    fn expand(rows: u32, copies: Vec<Option<i64>>) -> Result<Expansion, String> {
        if copies.len() != rows as usize {
            return Err("length".into());
        }
        let mut source_rows = vec![];
        let mut copy_number = vec![];
        for (i, count) in copies.into_iter().enumerate().rev() {
            let n = count.unwrap_or_default();
            if n < 0 || n > 1_000_000 - source_rows.len() as i64 {
                return Err("count".into());
            }
            for j in 1..=n {
                source_rows.push(i as u32);
                copy_number.push(j)
            }
        }
        Ok(Expansion {
            source_rows,
            columns: Added { copy_number },
        })
    }
    fn reverse(rows: u32) -> Result<Selection, String> {
        if rows > 1_000_000 {
            return Err("count".into());
        }
        Ok(Selection {
            source_rows: (0..rows).rev().collect(),
        })
    }
    fn series(count: i64) -> Result<Numbers, String> {
        if !(0..=1_000_000).contains(&count) {
            return Err("count".into());
        }
        Ok(Numbers {
            n: (0..count).collect(),
        })
    }
}
export!(Functions);
