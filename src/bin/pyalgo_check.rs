//! Parity check helper: reads "a<TAB>b" lines, prints ratio, partial_ratio and matching blocks.
use std::io::BufRead;
fn main() {
    for line in std::io::stdin().lock().lines() {
        let line = line.unwrap();
        let (a, b) = line.split_once('\t').unwrap();
        let (ac, bc): (Vec<char>, Vec<char>) = (a.chars().collect(), b.chars().collect());
        let blocks = notebook_rust::pyalgo::matching_blocks(&ac, &bc);
        println!("{:?}\t{:?}\t{:?}", notebook_rust::pyalgo::ratio(a, b), notebook_rust::pyalgo::partial_ratio(a, b), blocks);
    }
}
