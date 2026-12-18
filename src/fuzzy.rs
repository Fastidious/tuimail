//! Small fuzzy matcher for the palette and pickers.

/// Score `query` against `text`; `None` when it doesn't match. Also returns
/// the matched character positions so they can be highlighted.
pub fn score(query: &str, text: &str) -> Option<(i32, Vec<usize>)> {
    let q: Vec<char> = query.chars().filter(|c| !c.is_whitespace()).flat_map(char::to_lowercase).collect();
    if q.is_empty() {
        return Some((0, Vec::new()));
    }
    let t: Vec<char> = text.chars().collect();
    let tl: Vec<char> = t.iter().map(|c| c.to_lowercase().next().unwrap_or(*c)).collect();

    // A contiguous hit beats any scattered one.
    if let Some(start) = find(&tl, &q) {
        let word_start = start == 0 || !tl[start - 1].is_alphanumeric();
        let s =
            100 + if start == 0 {
                40
            } else if word_start {
                25
            } else {
                0
            } - (start as i32).min(20);
        return Some((s, (start..start + q.len()).collect()));
    }

    // Prefer jumping to word starts; if that runs out of text, take the
    // plain leftmost match instead.
    let pos = subsequence(&tl, &q, true).or_else(|| subsequence(&tl, &q, false))?;
    let mut s = 0i32;
    for (k, &p) in pos.iter().enumerate() {
        s += 10;
        if p == 0 || !tl[p - 1].is_alphanumeric() {
            s += 8;
        }
        if k > 0 {
            let gap = p - pos[k - 1] - 1;
            s += if gap == 0 { 6 } else { -(gap.min(8) as i32) };
        }
    }
    Some((s, pos))
}

fn subsequence(tl: &[char], q: &[char], prefer_words: bool) -> Option<Vec<usize>> {
    let mut pos = Vec::with_capacity(q.len());
    let mut from = 0;
    for &qc in q {
        let next = (from..tl.len()).find(|&i| tl[i] == qc)?;
        let word = if prefer_words {
            (next..tl.len()).find(|&i| tl[i] == qc && (i == 0 || !tl[i - 1].is_alphanumeric()))
        } else {
            None
        };
        let pick = match word {
            Some(w) if w - next <= 12 => w,
            _ => next,
        };
        pos.push(pick);
        from = pick + 1;
    }
    Some(pos)
}

fn find(hay: &[char], needle: &[char]) -> Option<usize> {
    if needle.len() > hay.len() {
        return None;
    }
    (0..=hay.len() - needle.len()).find(|&i| hay[i..i + needle.len()] == *needle)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ranks_sensibly() {
        let (a, _) = score("arch", "Archive").unwrap();
        let (b, _) = score("arch", "Search all mail").unwrap();
        assert!(a > b);
        assert!(score("rpa", "Reply all").is_some());
        assert!(score("zzz", "Reply all").is_none());
        let (_, pos) = score("ra", "Reply all").unwrap();
        assert_eq!(pos, vec![0, 6]);
    }
}
