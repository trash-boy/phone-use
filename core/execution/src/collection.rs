//! Collection overlap is evidence for a sequence cut, never authority to tap a target.
#[derive(Clone)]
pub struct Row {
    /// Full content/provenance key; a recycled resource ID alone is not an anchor.
    pub key: String,
    /// Native left, top, right, bottom.
    pub bounds: [f64; 4],
}
fn unique(row: &Row, rows: &[&Row]) -> bool {
    rows.iter().filter(|other| other.key == row.key).count() == 1
}
fn stayed(row: &Row, rows: &[Row]) -> bool {
    rows.iter().any(|other| other.key == row.key && other.bounds == row.bounds)
}
/// Both inputs must be in travel order. Return new-row indices in that same order.
/// Unproven overlap retains content rather than failing a scan.
pub fn new_indices(before: &[Row], page: &[Row]) -> Vec<usize> {
    let moved: Vec<_> = page
        .iter()
        .filter(|row| before.iter().any(|old| old.key == row.key) && !stayed(row, before))
        .map(|row| (row.bounds[0], row.bounds[2]))
        .collect();
    // A stationary split-screen pane interleaves with the moving list in travel order.
    let still = |row: &Row, other: &[Row]| {
        !moved.is_empty()
            && stayed(row, other)
            && !moved.iter().any(|&(left, right)| row.bounds[0] < right && left < row.bounds[2])
    };
    let old: Vec<_> = before.iter().filter(|row| !still(row, page)).collect();
    let indices: Vec<_> = page.iter().enumerate().filter(|(_, row)| !still(row, before)).map(|(i, _)| i).collect();
    let new: Vec<_> = indices.iter().map(|&i| &page[i]).collect();
    let fixed = |a: &Row, b: &Row| a.key == b.key && a.bounds == b.bounds && unique(a, &old) && unique(b, &new);
    let head = old.iter().zip(&new).take_while(|(a, b)| fixed(a, b)).count();
    let tail = old[head..].iter().rev().zip(new[head..].iter().rev()).take_while(|(a, b)| fixed(a, b)).count();
    let old = &old[head..old.len() - tail];
    let new = &new[head..new.len() - tail];
    let indices = &indices[head..indices.len() - tail];
    let mut best = (0, 0, 0);
    // A collapsing title may move from a list edge into the navigation bar.
    for j in 0..=3.min(old.len()) {
        if old[old.len() - j..].iter().any(|row| !unique(row, old)) {
            continue;
        }
        for k in 0..=3.min(new.len()) {
            if new[..k].iter().any(|row| !unique(row, new)) {
                continue;
            }
            let before = &old[..old.len() - j];
            let after = &new[k..];
            let cut = (1..=before.len().min(after.len())).rev().find(|&n| {
                let suffix = &before[before.len() - n..];
                suffix.iter().zip(&after[..n]).all(|(a, b)| a.key == b.key)
                    && suffix.iter().any(|row| unique(row, old) && unique(row, new))
            });
            if let Some(n) = cut
                && n > best.0
            {
                best = (n, j, k);
            }
        }
    }
    let (shared, j, k) = best;
    if shared == 0 {
        return indices.to_vec();
    }
    indices
        .iter()
        .enumerate()
        .filter(|(i, _)| {
            if *i < k {
                return !(unique(new[*i], old) && unique(new[*i], new));
            }
            *i >= k + shared
                && !(unique(new[*i], old)
                    && unique(new[*i], new)
                    && old[old.len() - j..].iter().any(|row| row.key == new[*i].key))
        })
        .map(|(_, &i)| i)
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    fn rows(labels: &[&str]) -> Vec<Row> {
        labels
            .iter()
            .enumerate()
            .map(|(i, key)| Row { key: (*key).into(), bounds: [0., i as f64 * 100., 100., i as f64 * 100. + 50.] })
            .collect()
    }
    #[test]
    fn collection_anchors_cut_repeats_without_granting_input_identity() {
        let a = rows(&["A", "Same", "B", "Same", "C"]);
        let b = rows(&["B", "Same", "C", "Same", "D"]);
        assert_eq!(new_indices(&a, &b), [3, 4]);
        assert_eq!(new_indices(&rows(&["Same", "Same"]), &rows(&["Same", "Same"])), [0, 1]);
    }
    #[test]
    fn collection_removes_stationary_panes_in_either_column() {
        for moving_x in [0., 400.] {
            let mut a = rows(&["A", "B", "C"]);
            let mut b = rows(&["B", "C", "D"]);
            for row in a.iter_mut().chain(&mut b) {
                row.bounds[0] += moving_x;
                row.bounds[2] += moving_x;
            }
            let fixed = Row { key: "Detail".into(), bounds: [400. - moving_x, 125., 500. - moving_x, 175.] };
            a.insert(2, fixed.clone());
            b.insert(2, fixed);
            assert_eq!(new_indices(&a, &b), [3]);
        }
    }
}
