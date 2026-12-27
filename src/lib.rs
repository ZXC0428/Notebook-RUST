//! Portions of the PDF migration logic. The application is not complete.
pub mod legacy_tfidf;
pub mod legacy_align;
pub mod py_unicode;
pub mod pyset;
pub mod py_strtables;
pub mod pymu;
pub mod pyalgo;
pub mod migrate;
pub mod diff;
pub mod note_transfer;

/// Match original blank pages to blank pages in an annotated copy.
/// Inputs use the original application's sorted, one-based page numbers.
pub fn compare_shifted_pages(old: &[i64], new: &[i64]) -> (Vec<(i64, i64)>, Vec<i64>) {
    let (mut i, mut j, mut offset) = (0, 0, 0);
    let (mut matched, mut inserted) = (Vec::new(), Vec::new());
    while i < old.len() && j < new.len() {
        let expected = old[i] + offset;
        if new[j] == expected {
            matched.push((old[i], new[j]));
            i += 1;
            j += 1;
        } else if new[j] < expected {
            inserted.push(new[j]);
            offset += 1;
            j += 1;
        } else {
            offset -= 1;
            i += 1;
        }
    }
    inserted.extend_from_slice(&new[j..]);
    (matched, inserted)
}

/// Match section labels as in the original annotation migration algorithm.
pub fn sections_match(a: Option<&str>, b: Option<&str>) -> bool {
    let (a, b) = match (a.filter(|s| !s.is_empty()), b.filter(|s| !s.is_empty())) {
        (Some(a), Some(b)) => (a, b),
        _ => return a == b,
    };
    let normalize = |s: &str| s.to_lowercase().replace([' ', '/', '-'], "");
    let (a, b) = (normalize(a), normalize(b));
    a.contains(&b) || b.contains(&a)
}

/// Plan blank-page matches and insertions exactly like `handle_blank_pages` in
/// Notebook-Flask. Page numbers are one-based; `new_blanks` are the blank pages
/// of the new PDF, whose CPython set order decides ties between candidates.
/// PDF insertion itself is deliberately outside this function.
pub fn plan_blank_pages(old_blanks: &[i64], new_blanks: &[i64], mapping: &[(i64, i64)], original_total: i64)
    -> (Vec<(i64, i64)>, Vec<(i64, i64)>, Vec<(i64, i64)>) {
    use std::collections::{BTreeMap, HashSet};
    let map: BTreeMap<_, _> = mapping.iter().copied().collect();
    let blank_set: HashSet<i64> = new_blanks.iter().copied().collect();
    let content: HashSet<i64> = (1..=original_total).filter(|p| !blank_set.contains(p)).collect();
    // `available = set(new_blanks)` where new_blanks = set(range(1, total + 1)) - new_content
    let mut available = pyset::PySet::copy_of(&pyset::range_minus(original_total, &content));
    for extra in new_blanks.iter().filter(|p| **p < 1 || **p > original_total) { available.add(*extra); }
    let mut old = old_blanks.to_vec();
    old.sort_unstable();
    let (mut matched, mut insertions) = (Vec::new(), Vec::new());
    for bp in old {
        let prev = map.range(..bp).next_back().map(|(_, v)| *v).filter(|v| *v != 0);
        let next = map.range((std::ops::Bound::Excluded(bp), std::ops::Bound::Unbounded)).next().map(|(_, v)| *v).filter(|v| *v != 0);
        let lo = prev.unwrap_or(1);
        let hi = next.unwrap_or(lo + 5);
        let target = prev.map_or(lo, |v| v + 1);
        // min(..., key=abs(nb - target)) keeps the first minimum in set order.
        let mut best: Option<i64> = None;
        for nb in available.iter().filter(|p| lo <= *p && *p <= hi) {
            if best.is_none_or(|b| (nb - target).abs() < (b - target).abs()) { best = Some(nb); }
        }
        if let Some(page) = best {
            matched.push((bp, page));
            available.discard(page);
        } else {
            let after = prev.unwrap_or_else(|| next.map_or(1, |p| p - 1));
            insertions.push((bp, after));
        }
    }
    let shifts = (1..=original_total).map(|p| {
        (p, p + insertions.iter().filter(|(_, after)| *after < p).count() as i64)
    }).collect();
    (matched, insertions, shifts)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn blank_pages_cover_insertions_and_deletions() {
        assert_eq!(compare_shifted_pages(&[2, 5, 9], &[1, 3, 9, 11]), (vec![(2, 3), (9, 9)], vec![1, 11]));
        assert_eq!(compare_shifted_pages(&[], &[1, 3]), (vec![], vec![1, 3]));
        assert_eq!(compare_shifted_pages(&[2, 4], &[]), (vec![], vec![]));
    }

    #[test]
    fn section_normalization_and_missing_values() {
        assert!(sections_match(Some("Appendix B / Lung"), Some("appendix-b lung")));
        assert!(sections_match(None, None));
        assert!(!sections_match(Some("lung"), None));
        assert!(!sections_match(Some("lung"), Some("colon")));
        assert!(!sections_match(None, Some("")));
    }

    #[test]
    fn blank_page_plan_tracks_existing_and_inserted_pages() {
        let (matched, inserted, shifts) = plan_blank_pages(&[2, 6], &[2], &[(1, 1), (3, 3), (5, 5), (7, 7)], 7);
        assert_eq!(matched, vec![(2, 2)]);
        assert_eq!(inserted, vec![(6, 5)]);
        assert_eq!(shifts[4], (5, 5));
        assert_eq!(shifts[5], (6, 7));
    }

    #[test]
    fn insertions_follow_the_previous_content_page_like_the_original() {
        let (matched, inserted, shifts) = plan_blank_pages(&[2,4,6], &[2], &[(1,1),(7,3)], 3);
        assert_eq!(matched, vec![(2,2)]);
        assert_eq!(inserted, vec![(4,1),(6,1)]);
        assert_eq!(shifts,vec![(1,1),(2,4),(3,5)]);
    }
}

pub mod password;
pub mod paths;

pub mod mapping;


pub mod annotation_transfer;
pub mod editor_pages;
pub mod note_export;
