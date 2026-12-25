//! Rust implementation of the original `TfidfVectorizer()` + `cosine_similarity`
//! stage of Notebook-Flask's version mapping.
//!
//! The arithmetic follows scikit-learn step by step (sorted vocabulary,
//! `count * idf`, L2 normalisation in index order, a second normalisation in
//! `cosine_similarity`, sparse dot products summed in index order), so that
//! identical pages produce identical scores and ties in the alignment are
//! broken the same way as in the original application.
use crate::py_unicode;
use std::collections::{BTreeMap, BTreeSet, HashMap};

/// sklearn's default analyzer: `str.lower()` then `(?u)\b\w\w+\b`, i.e. every
/// maximal run of two or more Python word characters.
pub fn tokens(text: &str) -> Vec<String> {
    let lower = text.to_lowercase();
    let mut out = Vec::new();
    let mut current = String::new();
    let mut length = 0usize;
    for c in lower.chars() {
        if py_unicode::is_word(c) {
            current.push(c);
            length += 1;
        } else {
            if length >= 2 { out.push(std::mem::take(&mut current)); } else { current.clear(); }
            length = 0;
        }
    }
    if length >= 2 { out.push(current); }
    out
}

/// A row of the TF-IDF matrix: (vocabulary index, value) sorted by index.
pub type SparseRow = Vec<(usize, f64)>;

pub struct Vectorizer {
    vocabulary: HashMap<String, usize>,
    idf: Vec<f64>,
}

impl Vectorizer {
    /// `TfidfVectorizer().fit(documents)`.
    pub fn fit(documents: &[&str]) -> Self {
        let tokenised: Vec<Vec<String>> = documents.iter().map(|d| tokens(d)).collect();
        let terms: BTreeSet<&str> = tokenised.iter().flatten().map(String::as_str).collect();
        // sklearn sorts the vocabulary; Rust's `str` ordering is code point order like Python's.
        let vocabulary: HashMap<String, usize> = terms.iter().enumerate().map(|(i, t)| ((*t).to_owned(), i)).collect();
        let mut df = vec![0usize; vocabulary.len()];
        for doc in &tokenised {
            let distinct: BTreeSet<usize> = doc.iter().map(|t| vocabulary[t]).collect();
            for index in distinct { df[index] += 1; }
        }
        let n_samples = documents.len() as f64 + 1.0;
        let idf = df.iter().map(|&d| (n_samples / (d as f64 + 1.0)).ln() + 1.0).collect();
        Vectorizer { vocabulary, idf }
    }

    /// `transform([document])` for one document: L2-normalised TF-IDF row.
    pub fn transform(&self, document: &str) -> SparseRow {
        let mut counts: BTreeMap<usize, u64> = BTreeMap::new();
        for token in tokens(document) {
            if let Some(&index) = self.vocabulary.get(&token) { *counts.entry(index).or_default() += 1; }
        }
        let mut row: SparseRow = counts.into_iter().map(|(i, c)| (i, c as f64 * self.idf[i])).collect();
        normalize(&mut row);
        row
    }
}

/// scikit-learn's `inplace_csr_row_normalize_l2` for one row.
pub fn normalize(row: &mut SparseRow) {
    let mut sum = 0.0_f64;
    for (_, v) in row.iter() { sum += v * v; }
    if sum == 0.0 { return; }
    let norm = sum.sqrt();
    for (_, v) in row.iter_mut() { *v /= norm; }
}

/// Sparse dot product summed in vocabulary-index order (SciPy's csr matmul order).
pub fn dot(a: &SparseRow, b: &SparseRow) -> f64 {
    let (mut i, mut j, mut sum) = (0usize, 0usize, 0.0_f64);
    while i < a.len() && j < b.len() {
        match a[i].0.cmp(&b[j].0) {
            std::cmp::Ordering::Less => i += 1,
            std::cmp::Ordering::Greater => j += 1,
            std::cmp::Ordering::Equal => { sum += a[i].1 * b[j].1; i += 1; j += 1; }
        }
    }
    sum
}

/// `cosine_similarity(tfidf_old, tfidf_new)` exactly as the original computes it.
pub fn cosine_matrix(old: &[&str], new: &[&str]) -> Vec<Vec<f64>> {
    let all: Vec<&str> = new.iter().chain(old.iter()).copied().collect();
    cosine_matrix_fitted(&all, old, new)
}

/// Like [`cosine_matrix`] with the vectorizer fitted on `fit_docs`.
pub fn cosine_matrix_fitted(fit_docs: &[&str], old: &[&str], new: &[&str]) -> Vec<Vec<f64>> {
    let vectorizer = Vectorizer::fit(fit_docs);
    let prepare = |doc: &&str| { let mut row = vectorizer.transform(doc); normalize(&mut row); row };
    let old_rows: Vec<SparseRow> = old.iter().map(prepare).collect();
    let new_rows: Vec<SparseRow> = new.iter().map(prepare).collect();
    old_rows.iter().map(|a| new_rows.iter().map(|b| dot(a, b)).collect()).collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn tokenization_matches_sklearn_default_pattern() {
        assert_eq!(tokens("乳癌 A SSF_12，病理 報告！x²"), vec!["乳癌", "ssf_12", "病理", "報告", "x²"]);
    }
    #[test]
    fn matches_expected_sklearn_similarity() {
        let s = cosine_matrix(&["apple apple orange"], &["apple banana"]);
        assert!((s[0][0] - 0.474330706497194).abs() < 1e-12);
        let same = cosine_matrix(&["apple apple orange"], &["apple apple orange"]);
        assert!((same[0][0] - 1.0).abs() < 1e-12);
    }
}
