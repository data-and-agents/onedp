//! Pure-Rust Myers O(ND) unified line diff for size-capped text inspection.

#[derive(Clone, Copy, PartialEq, Eq)]
enum Op {
    Equal,
    Delete,
    Insert,
}

/// Maximum edit distance explored before falling back to a replace-all diff.
/// Trace memory is about 4 * MAX_EDIT^2 bytes, and work is O(MAX_EDIT^2).
const MAX_EDIT: usize = 2048;

fn myers_ops(old: &[&str], new: &[&str]) -> Option<Vec<Op>> {
    let n = old.len();
    let m = new.len();
    if n == 0 {
        return Some(vec![Op::Insert; m]);
    }
    if m == 0 {
        return Some(vec![Op::Delete; n]);
    }
    let max = (n + m).min(MAX_EDIT);
    // trace[d] holds the d+1 diagonals k = -d, -d+2, ..., d.
    let mut trace: Vec<Vec<u32>> = Vec::new();
    let mut v = vec![0u32; 1];
    let mut found: Option<usize> = None;

    'outer: for d in 0..=max {
        trace.push(v.clone());
        let d_i = d as isize;
        let mut next = vec![0u32; d + 1];
        let mut k = -d_i;
        while k <= d_i {
            let slot = ((k + d_i) / 2) as usize;
            let mut x =
                if k == -d_i || (k != d_i && diag(&v, d - 1, k - 1) < diag(&v, d - 1, k + 1)) {
                    if d == 0 {
                        0
                    } else {
                        diag(&v, d - 1, k + 1) as usize
                    }
                } else {
                    diag(&v, d - 1, k - 1) as usize + 1
                };
            let mut y = (x as isize - k) as usize;
            while x < n && y < m && old[x] == new[y] {
                x += 1;
                y += 1;
            }
            next[slot] = x as u32;
            if x >= n && y >= m {
                found = Some(d);
                break 'outer;
            }
            k += 2;
        }
        if found.is_some() {
            break 'outer;
        }
        v = next;
    }
    found?;

    let mut ops = Vec::new();
    let mut x = n;
    let mut y = m;
    for d in (1..trace.len()).rev() {
        let prev_d = d - 1;
        let prev = &trace[d];
        let k = x as isize - y as isize;
        let prev_k = if k == -(d as isize)
            || (k != d as isize && diag(prev, prev_d, k - 1) < diag(prev, prev_d, k + 1))
        {
            k + 1
        } else {
            k - 1
        };
        let prev_x = diag(prev, prev_d, prev_k) as usize;
        let prev_y = (prev_x as isize - prev_k) as usize;
        while x > prev_x && y > prev_y {
            ops.push(Op::Equal);
            x -= 1;
            y -= 1;
        }
        if x == prev_x {
            ops.push(Op::Insert);
            y -= 1;
        } else {
            ops.push(Op::Delete);
            x -= 1;
        }
    }
    while x > 0 && y > 0 {
        ops.push(Op::Equal);
        x -= 1;
        y -= 1;
    }
    ops.reverse();
    Some(ops)
}

fn diag(row: &[u32], d: usize, k: isize) -> u32 {
    let slot = ((k + d as isize) / 2) as usize;
    row[slot]
}

fn split_lines(text: &str) -> Vec<&str> {
    if text.is_empty() {
        return Vec::new();
    }
    text.split_inclusive('\n').collect()
}

fn replace_ops(old: usize, new: usize) -> Vec<Op> {
    let mut ops = Vec::with_capacity(old + new);
    ops.extend(std::iter::repeat_n(Op::Delete, old));
    ops.extend(std::iter::repeat_n(Op::Insert, new));
    ops
}

pub(crate) fn unified_diff(
    old_label: &str,
    new_label: &str,
    old: &str,
    new: &str,
    context: usize,
) -> String {
    if old == new {
        return String::new();
    }
    let old_lines = split_lines(old);
    let new_lines = split_lines(new);

    let mut prefix = 0;
    while prefix < old_lines.len()
        && prefix < new_lines.len()
        && old_lines[prefix] == new_lines[prefix]
    {
        prefix += 1;
    }
    let mut suffix = 0;
    while suffix < old_lines.len() - prefix
        && suffix < new_lines.len() - prefix
        && old_lines[old_lines.len() - 1 - suffix] == new_lines[new_lines.len() - 1 - suffix]
    {
        suffix += 1;
    }
    let old_mid = &old_lines[prefix..old_lines.len() - suffix];
    let new_mid = &new_lines[prefix..new_lines.len() - suffix];
    let middle =
        myers_ops(old_mid, new_mid).unwrap_or_else(|| replace_ops(old_mid.len(), new_mid.len()));

    let mut ops = Vec::with_capacity(prefix + middle.len() + suffix);
    ops.extend(std::iter::repeat_n(Op::Equal, prefix));
    ops.extend(middle);
    ops.extend(std::iter::repeat_n(Op::Equal, suffix));

    struct Item<'a> {
        op: Op,
        old_line: usize,
        new_line: usize,
        text: &'a str,
    }

    let mut items = Vec::with_capacity(ops.len());
    let mut oi = 0;
    let mut ni = 0;
    for op in ops {
        match op {
            Op::Equal => {
                items.push(Item {
                    op,
                    old_line: oi + 1,
                    new_line: ni + 1,
                    text: old_lines[oi],
                });
                oi += 1;
                ni += 1;
            }
            Op::Delete => {
                items.push(Item {
                    op,
                    old_line: oi + 1,
                    new_line: ni + 1,
                    text: old_lines[oi],
                });
                oi += 1;
            }
            Op::Insert => {
                items.push(Item {
                    op,
                    old_line: oi + 1,
                    new_line: ni + 1,
                    text: new_lines[ni],
                });
                ni += 1;
            }
        }
    }

    let mut hunks: Vec<(usize, usize)> = Vec::new();
    let mut i = 0;
    while i < items.len() {
        if items[i].op == Op::Equal {
            i += 1;
            continue;
        }
        let start = i.saturating_sub(context);
        let mut end = (i + 1 + context).min(items.len());
        let mut j = i + 1;
        while j < items.len() {
            if items[j].op != Op::Equal {
                end = (j + 1 + context).min(items.len());
            } else if j >= end {
                break;
            }
            j += 1;
        }
        if let Some(last) = hunks.last_mut() {
            if start <= last.1 {
                last.1 = last.1.max(end);
            } else {
                hunks.push((start, end));
            }
        } else {
            hunks.push((start, end));
        }
        i = j;
    }

    let mut out = String::new();
    out.push_str(&format!("--- {old_label}\n+++ {new_label}\n"));
    for (start, end) in hunks {
        let slice = &items[start..end];
        let old_count = slice.iter().filter(|it| it.op != Op::Insert).count();
        let new_count = slice.iter().filter(|it| it.op != Op::Delete).count();
        let old_start = if old_count == 0 {
            slice[0].old_line.saturating_sub(1)
        } else {
            slice[0].old_line
        };
        let new_start = if new_count == 0 {
            slice[0].new_line.saturating_sub(1)
        } else {
            slice[0].new_line
        };
        out.push_str(&format!(
            "@@ -{old_start},{old_count} +{new_start},{new_count} @@\n"
        ));
        for it in slice {
            let prefix = match it.op {
                Op::Equal => ' ',
                Op::Delete => '-',
                Op::Insert => '+',
            };
            out.push(prefix);
            out.push_str(it.text);
            if !it.text.ends_with('\n') {
                out.push_str("\n\\ No newline at end of file\n");
            }
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::unified_diff;

    #[test]
    fn identical_returns_empty() {
        assert_eq!(unified_diff("a/x", "b/x", "a\nb\n", "a\nb\n", 3), "");
    }

    #[test]
    fn modified_line_produces_unified_hunk() {
        let diff = unified_diff("a/x.py", "b/x.py", "a\nb\nc\n", "a\nB\nc\n", 3);
        assert!(diff.starts_with("--- a/x.py\n+++ b/x.py\n@@ -1,3 +1,3 @@\n"));
        assert!(diff.contains("-b\n"));
        assert!(diff.contains("+B\n"));
    }

    #[test]
    fn added_and_deleted_files() {
        let added = unified_diff("/dev/null", "b/new.txt", "", "hello\n", 3);
        assert!(added.contains("@@ -0,0 +1,1 @@\n+hello\n"));
        let deleted = unified_diff("a/old.txt", "/dev/null", "bye\n", "", 3);
        assert!(deleted.contains("@@ -1,1 +0,0 @@\n-bye\n"));
    }

    #[test]
    fn shared_prefix_and_suffix_keep_line_numbers() {
        let old = "keep\na\nb\ntail\n";
        let new = "keep\na\nc\ntail\n";
        let diff = unified_diff("a/x", "b/x", old, new, 3);
        assert!(diff.contains("@@ -1,4 +1,4 @@\n"), "{diff}");
        assert!(diff.contains("-b\n+c\n"), "{diff}");
    }

    #[test]
    fn worst_case_fully_different_lines_stays_bounded() {
        let old: String = (0..12_000).map(|i| format!("o{i}\n")).collect();
        let new: String = (0..12_000).map(|i| format!("n{i}\n")).collect();
        assert!(old.len() > 60_000 && new.len() > 60_000);
        let diff = unified_diff("a/x", "b/x", &old, &new, 3);
        assert!(diff.starts_with("--- a/x\n+++ b/x\n"));
        assert!(diff.contains("-o0\n"));
        assert!(diff.contains("+n0\n"));
        assert!(diff.contains("-o11999\n"));
        assert!(diff.contains("+n11999\n"));
        let removed = diff
            .lines()
            .filter(|l| l.starts_with('-') && !l.starts_with("---"))
            .count();
        let added = diff
            .lines()
            .filter(|l| l.starts_with('+') && !l.starts_with("+++"))
            .count();
        assert_eq!(removed, 12_000);
        assert_eq!(added, 12_000);
    }
}
