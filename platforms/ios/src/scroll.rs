//! Row geometry and identity adaptation for shared scroll collection.

use phone_use_ui::{Element, TapPoint, Tree};

/// The visible elements in travel order: row by row, each row left to right
pub fn visible_page(tree: &Tree, down: bool) -> Vec<&Element> {
    ordered_page(tree, down, false)
}

/// Legacy daemon tree() used Tree::of, whose text selection requires a nonempty
/// label, name or value. Tree::of_structural shares its other noise filters but
/// also retains textless nodes. Exclude those before ordering/overlap, preserving
/// the original tree for hit protection and structural execution observations.
pub(crate) fn collection_page(tree: &Tree, down: bool) -> Vec<&Element> {
    ordered_page(tree, down, true)
}

fn ordered_page(tree: &Tree, down: bool, text_only: bool) -> Vec<&Element> {
    let along = |e: &Element| if down { row_y(e) } else { -row_y(e) };
    let mut page: Vec<_> = tree
        .elements
        .iter()
        .filter(|e| {
            (!text_only || [&e.label, &e.name, &e.value].into_iter().any(|text| !text.is_empty()))
                && !matches!(tree.tap_point(e), TapPoint::Covered { .. })
        })
        .collect();
    page.sort_by(|a, b| along(a).total_cmp(&along(b)).then(a.center.0.cmp(&b.center.0)));
    // One row's elements (an iPad's Cell, its label and its chevron) lie a point apart along the swipe, in an order
    // that changed as the list moved, so no two viewports overlapped (Settings, iPad mini 5): they're one row
    let mut rows: Vec<Vec<&Element>> = Vec::new();
    for e in page {
        match rows.last_mut() {
            Some(row) if along(e) - along(row[0]) <= ROW_SLOP => row.push(e),
            _ => rows.push(vec![e]),
        }
    }
    rows.into_iter()
        .flat_map(|mut row| {
            row.sort_by_key(|e| e.center.0);
            row
        })
        .collect()
}

/// How far apart along a swipe the elements of one row may lie ([`visible_page`])
const ROW_SLOP: f64 = 4.0;

/// The middle of an element's whole frame along a swipe: one the screen's edge cuts off still lines up with the rest of
/// its row
fn row_y(e: &Element) -> f64 {
    let (v, h) = (e.visible, e.size.1 as f64);
    if v.y <= 0.0 && v.h < h { v.y + v.h - h / 2.0 } else { v.y + h / 2.0 }
}

pub fn visible_match<'a>(page: &[&'a Element], until: &str) -> Option<&'a Element> {
    if until.is_empty() {
        return None;
    }
    page.iter().copied().find(|e| e.contains_text(until))
}

fn key(e: &Element) -> (&str, &str, &str, &str) {
    (&e.kind, &e.name, &e.label, &e.value)
}

/// Shared identity policy for scroll collection.
pub fn new_rows_core<'a>(
    before: &[&Element],
    page: &[&'a Element],
) -> Result<Vec<&'a Element>, phone_use_execution::context::ExecutionError> {
    if page.iter().any(|e| e.in_scroll()) {
        let rows = overlap_rows_core(
            &before.iter().copied().filter(|e| e.in_scroll()).collect::<Vec<_>>(),
            &page.iter().copied().filter(|e| e.in_scroll()).collect::<Vec<_>>(),
        )?;
        return Ok(page
            .iter()
            .copied()
            .filter(|e| {
                if e.in_scroll() {
                    rows.iter().any(|row| std::ptr::eq(*row, *e))
                } else {
                    !before.iter().any(|old| key(old) == key(e))
                }
            })
            .collect());
    }
    overlap_rows_core(before, page)
}

fn overlap_rows_core<'a>(
    before: &[&Element],
    page: &[&'a Element],
) -> Result<Vec<&'a Element>, phone_use_execution::context::ExecutionError> {
    use phone_use_execution::identity::{TrackNode, overlap};
    let nodes = |rows: &[&Element]| {
        rows.iter()
            .map(|e| TrackNode {
                identifier: if e.name == e.label { String::new() } else { e.name.clone() },
                key: format!("{:?}", key(e)),
            })
            .collect::<Vec<_>>()
    };
    let (old, new) = without_still_column(before, page);
    let fixed = |(a, b): (&&Element, &&Element)| {
        key(a) == key(b)
            && a.center == b.center
            && old.iter().filter(|e| key(e) == key(a)).count() == 1
            && new.iter().filter(|e| key(e) == key(b)).count() == 1
    };
    let head = old.iter().zip(&new).take_while(|pair| fixed(*pair)).count();
    let tail = old[head..].iter().rev().zip(new[head..].iter().rev()).take_while(|pair| fixed(*pair)).count();
    let old = &old[head..old.len() - tail];
    let new = &new[head..new.len() - tail];
    // Collapsing titles can sit immediately outside the overlap. Only unique edges may be skipped;
    // truncating repeated rows must never manufacture the identity evidence that overlap requires.
    let unique = |e: &Element, rows: &[&Element]| rows.iter().filter(|row| key(row) == key(e)).count() == 1;
    let mut best = (0, 0, 0);
    for j in 0..=3.min(old.len()) {
        if old[old.len() - j..].iter().any(|e| !unique(e, old)) {
            continue;
        }
        for k in 0..=3.min(new.len()) {
            if new[..k].iter().any(|e| !unique(e, new)) {
                continue;
            }
            let before = &old[..old.len() - j];
            let after = &new[k..];
            // Collection does not grant an input identity. A unique content anchor fixes the
            // sequence cut even when its rows include repeated toggle/chevron children.
            let cut = overlap(&nodes(before), &nodes(after)).ok().filter(|n| *n > 0).or_else(|| {
                (1..=before.len().min(after.len())).rev().find(|&n| {
                    let suffix = &before[before.len() - n..];
                    suffix.iter().zip(&after[..n]).all(|(a, b)| key(a) == key(b))
                        && suffix.iter().any(|e| {
                            let content = !e.label.is_empty()
                                && e.label != "chevron"
                                && !(e.kind == "Switch" && e.label == e.value);
                            content && unique(e, before) && unique(e, after)
                        })
                })
            });
            match cut {
                Some(n) if n > best.0 => best = (n, j, k),
                _ => {}
            }
        }
    }
    let (shared, j, k) = best;
    if shared == 0 {
        // No proven cut (including indistinguishable repeated content): retain all rows.
        // Collection may contain duplicates; identity ambiguity must never abort a scan.
        return Ok(new.to_vec());
    }
    let moved = |e: &Element| unique(e, old) && unique(e, new) && old[old.len() - j..].iter().any(|b| key(b) == key(e));
    let lead = new[..k].iter().copied().filter(|e| !(unique(e, old) && unique(e, new)));
    Ok(lead.chain(new[k + shared..].iter().copied().filter(|e| !moved(e))).collect())
}

/// An iPad split view scrolls one column; the other keeps its rows where they were, interleaved with the scrolled
/// column's in travel order, so the two viewports share no suffix and prefix and everything read as new (Settings,
/// iPad mini 5 in landscape: the 150-row limit after two scrolls). Leaves out of both the elements that kept their
/// place outside every column that moved: where elements seen in both viewports are at another place now
fn without_still_column<'b, 'a>(before: &[&'b Element], page: &[&'a Element]) -> (Vec<&'b Element>, Vec<&'a Element>) {
    fn span(e: &Element) -> (f64, f64) {
        (e.visible.x, e.visible.x + e.visible.w)
    }
    fn stayed(e: &Element, other: &[&Element]) -> bool {
        other.iter().any(|o| key(o) == key(e) && o.center == e.center)
    }
    let moved: Vec<(f64, f64)> = page
        .iter()
        .filter(|e| before.iter().any(|b| key(b) == key(e)) && !stayed(e, before))
        .map(|e| span(e))
        .collect();
    if moved.is_empty() {
        return (before.to_vec(), page.to_vec());
    }
    let still = |e: &Element, other: &[&Element]| {
        let (left, right) = span(e);
        stayed(e, other) && !moved.iter().any(|&(l, r)| left < r && l < right)
    };
    (
        before.iter().copied().filter(|e| !still(e, page)).collect(),
        page.iter().copied().filter(|e| !still(e, before)).collect(),
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    fn labels<'a>(rows: &[&'a Element]) -> Vec<&'a str> {
        rows.iter().map(|e| e.label.as_str()).collect()
    }
    use phone_use_ios_device::ScreenSize;
    use phone_use_ui as elements;

    fn tree(labels: &[(&str, i64)]) -> Tree {
        let mut xml = String::from("<App>");
        for (label, y) in labels {
            xml += &format!(
                r#"<XCUIElementTypeCell type="XCUIElementTypeCell" label="{label}" x="10" y="{y}" width="200" height="30"/>"#
            );
        }
        xml += "</App>";
        elements::parse_tree(&xml, ScreenSize { width: 430.0, height: 932.0 })
    }

    #[test]
    fn collection_projection_matches_legacy_tree_in_both_directions() {
        let source = phone_use_ui::Source::from_xml(
            r#"<Application name="Settings" x="0" y="0" width="430" height="932">
            <Table x="0" y="80" width="430" height="800">
                <Other label="" x="5" y="110" width="1" height="10"/>
                <Other name="layout-view" x="5" y="120" width="1" height="10"/>
                <Button label="VPN" x="10" y="130" width="250" height="40">
                    <StaticText label="VPN" x="20" y="135" width="100" height="20"/>
                    <Image label="chevron.forward" x="220" y="135" width="20" height="20"/>
                </Button>
                <Switch label="0" value="0" x="280" y="130" width="40" height="40"/>
                <Button label="chevron" x="350" y="130" width="10" height="40"/>
                <Other name="Name only" x="10" y="210" width="150" height="40"/>
                <Other value="Value only" x="10" y="270" width="150" height="40"/>
                <Other label="" x="10" y="280" width="1" height="1"/>
            </Table>
        </Application>"#,
        );
        let size = ScreenSize { width: 430., height: 932. };
        let legacy = Tree::of(&source, size);
        let structural = Tree::of_structural(&source, size);
        assert!(structural.elements.len() > legacy.elements.len());
        for down in [true, false] {
            let describe = |rows: Vec<&Element>| rows.into_iter().map(Element::describe).collect::<Vec<_>>();
            assert_eq!(describe(collection_page(&structural, down)), describe(visible_page(&legacy, down)));
        }
        let rows = collection_page(&structural, true);
        assert!(rows.iter().any(|e| e.name == "Name only"));
        assert!(rows.iter().any(|e| e.value == "Value only"));
        assert!(rows.iter().any(|e| e.kind == "Button" && e.label == "chevron"));
        assert!(
            !rows.iter().any(|e| e.kind == "Other" && e.label.is_empty() && e.name.is_empty() && e.value.is_empty())
        );
    }

    #[test]
    fn p1a_core_collection_strips_fixed_edges_before_anonymous_overlap() {
        let a = tree(&[("Header", 0), ("A", 100), ("B", 180), ("Footer", 800)]);
        let b = tree(&[("Header", 0), ("B", 100), ("C", 180), ("Footer", 800)]);
        let rows = new_rows_core(&visible_page(&a, true), &visible_page(&b, true)).unwrap();
        assert_eq!(labels(&rows), ["C"]);
    }

    #[test]
    fn p1a_core_collection_keeps_new_repeat_after_unique_neighbour_cut() {
        let a = tree(&[("A", 100), ("Same", 180), ("B", 260)]);
        let b = tree(&[("Same", 100), ("B", 180), ("Same", 260), ("C", 340)]);
        assert_eq!(labels(&new_rows_core(&visible_page(&a, true), &visible_page(&b, true)).unwrap()), ["Same", "C"]);
    }

    fn collected<'a>(before: &[&Element], page: &[&'a Element]) -> Vec<&'a Element> {
        new_rows_core(before, page).unwrap()
    }
    fn screen(size: (f64, f64), items: &[(&str, &str, i64, i64, i64)]) -> Tree {
        let mut xml = String::from("<App>");
        for (kind, label, x, y, w) in items {
            xml += &format!(
                r#"<XCUIElementType{kind} type="XCUIElementType{kind}" label="{label}" x="{x}" y="{y}" width="{w}" height="30"/>"#
            );
        }
        xml += "</App>";
        elements::parse_tree(&xml, ScreenSize { width: size.0, height: size.1 })
    }
    fn split_view(side: &[(String, f64)], pane: &[(String, f64)]) -> Tree {
        fn el(kind: &str, label: &str, (x, y, w, h): (f64, f64, f64, f64), inner: &str) -> String {
            format!(
                r#"<XCUIElementType{kind} type="XCUIElementType{kind}" name="{label}" label="{label}" x="{x}" y="{y}" width="{w}" height="{h}">{inner}</XCUIElementType{kind}>"#
            )
        }
        let side: String = side.iter().map(|(label, y)| el("Button", label, (26.0, *y, 288.0, 50.0), "")).collect();
        let pane: String = pane
            .iter()
            .map(|(label, y)| {
                let inner = el("Button", label, (362.0, y + 12.0, 97.0, 28.0), "")
                    + &el("Button", "chevron", (979.0, y + 19.0, 9.0, 13.0), "");
                el("Cell", label, (346.0, *y, 662.0, 51.0), &inner)
            })
            .collect();
        let search = el("SearchField", "搜索", (26.0, 87.0, 288.0, 38.0), "");
        let screen = [
            el("NavigationBar", "设置", (10.0, 32.0, 320.0, 108.0), &search),
            el("CollectionView", "边栏", (10.0, 32.0, 320.0, 726.0), &side),
            el("NavigationBar", "通用", (0.0, 32.0, 1024.0, 54.0), ""),
            el("Table", "", (346.0, 0.0, 678.0, 768.0), &pane),
        ]
        .concat();
        let xml = el("Application", "设置", (0.0, 0.0, 1024.0, 768.0), &screen);
        elements::parse_tree(&xml, ScreenSize { width: 1024.0, height: 768.0 })
    }
    fn numbered(prefix: &str, ns: std::ops::RangeInclusive<usize>, top: f64, pitch: f64) -> Vec<(String, f64)> {
        let first = *ns.start();
        ns.map(|n| (format!("{prefix}{n}"), top + pitch * (n - first) as f64)).collect()
    }
    fn described(rows: &[&Element]) -> Vec<String> {
        rows.iter().map(|e| format!("{} {}", e.kind, e.label)).collect()
    }
    #[test]
    fn core_a_title_collapsing_into_the_navigation_bar_does_not_repeat_the_overlap() {
        let phone = (430.0, 932.0);
        let row = |label, y| ("Button", label, 10, y, 410);
        let top = screen(
            phone,
            &[
                ("StaticText", "设置", 20, 100, 129),
                row("A", 200),
                row("B", 260),
                row("C", 320),
                row("D", 380),
                row("E", 440),
                row("F", 500),
                ("SearchField", "搜索", 10, 850, 410),
            ],
        );
        let next = screen(
            phone,
            &[
                ("StaticText", "设置", 150, 50, 129),
                row("D", 140),
                row("E", 200),
                row("F", 260),
                row("G", 320),
                row("H", 380),
                ("SearchField", "搜索", 10, 850, 410),
            ],
        );
        assert_eq!(labels(&collected(&visible_page(&top, true), &visible_page(&next, true))), ["G", "H"]);
        assert_eq!(labels(&collected(&visible_page(&next, false), &visible_page(&top, false))), ["C", "B", "A"]);
    }
    #[test]
    fn core_a_column_that_did_not_scroll_is_not_collected_again() {
        let ipad = (1024.0, 768.0);
        let side =
            |i: i64| ("Button", ["S1", "S2", "S3", "S4", "S5", "S6", "S7", "S8"][i as usize], 20, 100 + 50 * i, 290);
        let pane = |n: i64, y| {
            (
                "Button",
                ["R0", "R1", "R2", "R3", "R4", "R5", "R6", "R7", "R8", "R9", "R10", "R11"][n as usize],
                340,
                y,
                660,
            )
        };
        let mut first: Vec<_> = (0..8).map(side).collect();
        first.extend((1..=8).map(|n| pane(n, 50 + 50 * n)));
        let mut second: Vec<_> = (0..8).map(side).collect();
        second.extend((4..=11).map(|n| pane(n, 50 * (n - 2))));
        let (first, second) = (screen(ipad, &first), screen(ipad, &second));
        assert_eq!(labels(&collected(&visible_page(&first, true), &visible_page(&second, true))), ["R9", "R10", "R11"]);
        // the sidebar scrolled instead (`x` inside it), the pane stayed
        let mut first: Vec<_> = (1..=8).map(|n| pane(n, 50 + 50 * n)).collect();
        first.extend((0..5).map(|i| ("Button", ["S1", "S2", "S3", "S4", "S5"][i as usize], 20, 100 + 50 * i, 290)));
        let mut second: Vec<_> = (1..=8).map(|n| pane(n, 50 + 50 * n)).collect();
        second.extend((0..5).map(|i| ("Button", ["S3", "S4", "S5", "S6", "S7"][i as usize], 20, 100 + 50 * i, 290)));
        let (first, second) = (screen(ipad, &first), screen(ipad, &second));
        assert_eq!(labels(&collected(&visible_page(&first, true), &visible_page(&second, true))), ["S6", "S7"]);
    }
    #[test]
    fn core_rows_are_matched_in_the_scroll_area_one_row_at_a_time() {
        // swiped in the middle: the detail pane moves 251 points, the sidebar stays
        let side = numbered("S", 1..=12, 140.0, 50.0);
        let first = split_view(&side, &numbered("R", 1..=9, 297.0, 51.0));
        let second = split_view(&side, &numbered("R", 1..=14, 46.0, 51.0));
        let want: Vec<_> =
            (10..=14).flat_map(|n| [format!("Button R{n}"), format!("Cell R{n}"), "Button chevron".into()]).collect();
        assert_eq!(described(&collected(&visible_page(&first, true), &visible_page(&second, true))), want);
        assert!(collected(&visible_page(&second, false), &visible_page(&first, false)).is_empty());
        // swiped in the sidebar (`x` inside it): its rows move 253 points, two of them above its search field
        let pane = numbered("R", 1..=9, 297.0, 51.0);
        let first = split_view(&numbered("S", 1..=12, 140.0, 50.0), &pane);
        let second = split_view(&numbered("S", 1..=17, -113.0, 50.0), &pane);
        let want: Vec<_> = (13..=17).map(|n| format!("Button S{n}")).collect();
        assert_eq!(described(&collected(&visible_page(&first, true), &visible_page(&second, true))), want);
    }
}
