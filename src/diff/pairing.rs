//! Ordered one-to-one page pairs, with gaps for added and removed pages.

use super::{characters, levenshtein::{ratio_ids, Encoder}, parallel, Char};
use crate::mapping::py_round4;

const GAP: f64 = -0.3;

/// Pair the pages whose text is alike, as zero-based (old page, new page,
/// similarity). Pages without text are left out.
pub fn align_pages(old: &[Vec<Char>], new: &[Vec<Char>]) -> Vec<(usize, usize, f64)> {
    let mut encoder = Encoder::new();
    let mut encode = |pages: &[Vec<Char>]| pages.iter().enumerate().filter(|(_, chars)| !chars.is_empty())
        .map(|(page, chars)| (page, encoder.encode(&characters(chars)))).collect::<Vec<_>>();
    let (old, new) = (encode(old), encode(new));
    let size = encoder.len();
    let scores = parallel(old.len(), |i| {
        let mut table = vec![0; size];
        new.iter().map(|(_, text)| ratio_ids(&old[i].1, text, &mut table)).collect::<Vec<_>>()
    });
    align(&scores, new.len()).into_iter().map(|(i, j)| (old[i].0, new[j].0, scores[i][j])).collect()
}

fn align(scores: &[Vec<f64>], columns: usize) -> Vec<(usize, usize)> {
    #[derive(Clone, Copy)]
    enum Move { Pair, Old, New }
    let mut above: Vec<f64> = (0..=columns).map(|j| GAP * j as f64).collect();
    let mut moves = Vec::with_capacity(scores.len());
    for (i, row) in scores.iter().enumerate() {
        let mut current = vec![GAP * (i + 1) as f64];
        let mut chosen = Vec::with_capacity(columns);
        for j in 0..columns {
            // Weak pairs score lower than leaving both pages unmatched.
            let mut best = (above[j] + 2.0 * row[j] - 1.3, Move::Pair);
            if above[j + 1] + GAP > best.0 { best = (above[j + 1] + GAP, Move::Old); }
            if current[j] + GAP > best.0 { best = (current[j] + GAP, Move::New); }
            current.push(best.0);
            chosen.push(best.1);
        }
        above = current;
        moves.push(chosen);
    }
    let (mut i, mut j, mut pairs) = (scores.len(), columns, Vec::new());
    while i > 0 && j > 0 {
        match moves[i - 1][j - 1] {
            Move::Pair => {
                i -= 1;
                j -= 1;
                if py_round4(scores[i][j]) >= 0.5 { pairs.push((i, j)); }
            }
            Move::Old => i -= 1,
            Move::New => j -= 1,
        }
    }
    pairs.reverse();
    pairs
}

#[cfg(test)]
mod tests {
    use super::{super::row, *};

    #[test]
    fn inserted_pages_do_not_shift_the_pairs() {
        let page = |text: &str| row(text, 0.0, 0.0);
        let old = [page("甲乙丙丁戊己"), vec![], page("子丑寅卯辰巳")];
        let new = [page("甲乙丙丁戊己"), page("ABCDEFGH"), page("子丑寅卯辰午")];
        let pairs = align_pages(&old, &new);
        assert_eq!(pairs.iter().map(|p| (p.0, p.1)).collect::<Vec<_>>(), vec![(0, 0), (2, 2)]);
        assert!(pairs[0].2 == 1.0 && (pairs[1].2 - 10.0 / 12.0).abs() < 1e-9);
        assert!(align_pages(&old, &[]).is_empty());
    }
}
