//! "Did you mean …" suggestions for a mistyped word: one implementation for
//! the help lookup and the flag/argument check, which kept byte-identical
//! private copies of it.

/// The closest candidate to `token`, by edit distance, when it is plausibly
/// the word the caller meant (distance at most 2, or one is a prefix of the
/// other).
pub(crate) fn did_you_mean<'a>(token: &str, candidates: &[&'a str]) -> Option<&'a str> {
    let mut best: Option<(&'a str, usize)> = None;
    for &candidate in candidates {
        let distance = edit_distance(token, candidate);
        let plausible = distance <= 2
            || (token.len() >= 2 && candidate.starts_with(token))
            || token.starts_with(candidate);
        if plausible && best.is_none_or(|(_, d)| distance < d) {
            best = Some((candidate, distance));
        }
    }
    best.map(|(candidate, _)| candidate)
}

/// Levenshtein distance over characters.
fn edit_distance(a: &str, b: &str) -> usize {
    let a: Vec<char> = a.chars().collect();
    let b: Vec<char> = b.chars().collect();
    let mut row: Vec<usize> = (0..=b.len()).collect();
    for (i, ca) in a.iter().enumerate() {
        let mut next = vec![i + 1];
        for (j, cb) in b.iter().enumerate() {
            next.push(
                (next[j] + 1)
                    .min(row[j + 1] + 1)
                    .min(row[j] + usize::from(ca != cb)),
            );
        }
        row = next;
    }
    row[b.len()]
}

#[cfg(test)]
mod tests {
    use super::did_you_mean;

    #[test]
    fn a_typo_suggests_the_closest_word() {
        assert_eq!(did_you_mean("spwan", &["spawn", "send"]), Some("spawn"));
        // A prefix either way is close enough, however far the rest is.
        assert_eq!(did_you_mean("lis", &["list", "spawn"]), Some("list"));
        assert_eq!(did_you_mean("prune_extra", &["prune"]), Some("prune"));
    }

    #[test]
    fn a_word_that_resembles_nothing_gets_no_suggestion() {
        assert_eq!(did_you_mean("zzz", &["spawn", "kill"]), None);
        assert_eq!(did_you_mean("anything", &[]), None);
        // A one-character token only matches by distance, never by prefix:
        // `s` must not "mean" every command that starts with it.
        assert_eq!(did_you_mean("s", &["spawn"]), None);
    }
}
