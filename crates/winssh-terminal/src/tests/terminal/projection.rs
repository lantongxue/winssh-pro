use super::*;

#[test]
fn unmodified_grid_keeps_its_coordinates_and_offset() {
    let view = Projection::new(12, 4, 7, std::iter::empty());
    assert!(view.is_identity());
    assert_eq!(view.history(), 12);
    assert_eq!(view.offset(), 7);
    assert_eq!(view.raw_offset(7), 7);
    assert_eq!(view.visible_rows(), 4);
    assert_eq!(view.physical(-5), -5);
    assert_eq!(view.visual(-5), Some(-5));
}

#[test]
fn skipped_output_pulls_history_into_the_live_viewport() {
    let view = Projection::new(10, 4, 0, [-9..-7, -4..1].into_iter());
    assert_eq!(view.history(), 3);
    assert_eq!(view.offset(), 0);
    assert_eq!(view.physical(0), -5);
    assert_eq!(view.visual(-4), None);
    assert_eq!(view.visual(0), None);
    assert_eq!(view.visual(1), Some(1));
    assert_eq!(view.visual(3), Some(3));
}

#[test]
fn scrolling_one_visible_line_crosses_the_entire_fold() {
    let view = Projection::new(10, 4, 2, [-9..-7, -4..1].into_iter());
    assert_eq!(view.raw_offset(2), 2);
    assert_eq!(view.raw_offset(3), 8);
    assert_eq!(view.raw_offset(usize::MAX), 8);
    let inside_fold = Projection::new(10, 4, 4, [-9..-7, -4..1].into_iter());
    assert_eq!(inside_fold.offset(), 3);
}

#[test]
fn short_history_leaves_blank_rows_below_the_prompt() {
    let view = Projection::new(2, 6, 2, std::iter::once(-1..3));
    assert_eq!(view.history(), 0);
    assert_eq!(view.offset(), 0);
    assert_eq!(view.visible_rows(), 4);
    assert_eq!(view.physical(0), -2);
    assert_eq!(view.physical(1), 3);
    assert_eq!(view.visual(5), Some(3));
    assert_eq!(view.physical(5), 5);
}

#[test]
fn hidden_ranges_are_clipped_to_the_remaining_buffer() {
    let view = Projection::new(4, 3, 0, [-9..-6, -5..-2, 0..0, 1..8].into_iter());
    assert_eq!(view.hidden().collect::<Vec<_>>(), vec![-4..-2, 1..3]);
}

#[test]
fn projected_viewports_match_a_filtered_buffer_for_every_small_fold_pattern() {
    // 穷举相邻折叠、跨回卷边界、视口底行落在折叠内等边界情况。
    for history in 0..=6 {
        let rows = 7 - history;
        for mask in 0..128 {
            let lines = -(history as i32)..rows as i32;
            let hidden = |line: i32| mask & (1 << (line + history as i32)) != 0;
            let expected: Vec<_> = lines.clone().filter(|&line| !hidden(line)).collect();
            let at = |offset| {
                let gaps = lines
                    .clone()
                    .filter(|&line| hidden(line))
                    .map(|line| line..line + 1);
                Projection::new(history, rows, offset, gaps)
            };
            let view = at(0);
            assert_eq!(view.history(), expected.len().saturating_sub(rows));
            assert_eq!(view.visible_rows(), rows.min(expected.len()));
            for offset in 0..=view.history() {
                let scrolled = at(view.raw_offset(offset));
                assert_eq!(scrolled.offset(), offset);
                let start = view.history() - offset;
                for row in 0..view.visible_rows() {
                    let line = row as i32 - offset as i32;
                    assert_eq!(scrolled.physical(line), expected[start + row]);
                    assert_eq!(scrolled.visual(expected[start + row]), Some(line));
                }
            }
        }
    }
}
