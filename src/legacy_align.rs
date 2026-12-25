//! Monotone dynamic-programming alignment used by version mapping, a line-by-line
//! port of `dp_align` in Notebook-Flask (including its search pruning).

/// Returns zero-based target indices. Pages may stay on the same target page,
/// advance by one, or skip forward with the original distance penalty.
pub fn align(scores: &[Vec<f64>]) -> Result<Vec<usize>, &'static str> {
    if scores.is_empty() || scores[0].is_empty() { return Err("empty score matrix"); }
    let rows = scores.len();
    let cols = scores[0].len();
    if scores.iter().any(|r| r.len() != cols || r.iter().any(|v| v.is_nan())) {
        return Err("matrix must be rectangular and contain numbers");
    }
    let mut dp = vec![vec![f64::NEG_INFINITY; cols]; rows];
    let mut parent = vec![vec![0usize; cols]; rows];
    dp[0].clone_from_slice(&scores[0]);
    for i in 1..rows {
        let mut running_max = f64::NEG_INFINITY;
        for j in 0..cols {
            let mut best_val = dp[i - 1][j] - 0.05;
            let mut best_k = j;
            if j >= 1 && dp[i - 1][j - 1] > best_val {
                best_val = dp[i - 1][j - 1];
                best_k = j - 1;
            }
            if j >= 2 {
                let val_k = dp[i - 1][j - 2] + 0.2 * (j - 2) as f64;
                if val_k > running_max { running_max = val_k; }
                if running_max - 0.2 * j as f64 + 0.2 > best_val {
                    let (mut best_jump, mut best_jump_k) = (f64::NEG_INFINITY, j - 2);
                    for k in (0..=j - 2).rev() {
                        let score = dp[i - 1][k] - 0.2 * (j - k - 1) as f64;
                        if score > best_jump {
                            best_jump = score;
                            best_jump_k = k;
                        }
                        if score < best_jump - 2.0 { break; }
                    }
                    if best_jump > best_val {
                        best_val = best_jump;
                        best_k = best_jump_k;
                    }
                }
            }
            dp[i][j] = scores[i][j] + best_val;
            parent[i][j] = best_k;
        }
    }
    // np.argmax: first maximum.
    let mut current = 0;
    for j in 1..cols {
        if dp[rows - 1][j] > dp[rows - 1][current] { current = j; }
    }
    let mut out = vec![0; rows];
    for i in (0..rows).rev() {
        out[i] = current;
        current = parent[i][current];
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::align;
    #[test]
    fn simple_sequential_alignment() {
        assert_eq!(align(&[vec![1.,0.,0.],vec![0.,1.,0.],vec![0.,0.,1.]]).unwrap(),vec![0,1,2]);
    }
    #[test]
    fn identical_scores_use_first_maximum() {
        assert_eq!(align(&[vec![0.,0.]]).unwrap(),vec![0]);
    }
    #[test]
    fn a_strong_next_page_beats_repeating_the_previous_page() {
        let scores = vec![vec![-4.0,-4.96,-5.0], vec![-4.96,-4.0,-5.0], vec![-5.0,-4.96,-4.0]];
        assert_eq!(align(&scores).unwrap(), vec![0,1,2]);
    }
    #[test]
    fn invalid_matrix_is_rejected() {
        assert!(align(&[]).is_err());
        assert!(align(&[vec![1.],vec![1.,2.]]).is_err());
    }
}
