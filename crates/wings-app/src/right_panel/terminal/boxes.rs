//! Line and block characters drawn as shapes, so frames join without gaps between rows.

/// A rectangle in cell fractions: left, top, right, bottom.
pub(super) type Shape = (f32, f32, f32, f32);

/// Arms of a line character: up, right, down, left. 1 is a thin line, 2 a thick one.
fn arms(c: char) -> Option<[u8; 4]> {
    Some(match c {
        '─' => [0, 1, 0, 1],
        '━' => [0, 2, 0, 2],
        '│' => [1, 0, 1, 0],
        '┃' => [2, 0, 2, 0],
        '┌' => [0, 1, 1, 0],
        '┏' => [0, 2, 2, 0],
        '┐' => [0, 0, 1, 1],
        '┓' => [0, 0, 2, 2],
        '└' => [1, 1, 0, 0],
        '┗' => [2, 2, 0, 0],
        '┘' => [1, 0, 0, 1],
        '┛' => [2, 0, 0, 2],
        '├' => [1, 1, 1, 0],
        '┣' => [2, 2, 2, 0],
        '┤' => [1, 0, 1, 1],
        '┫' => [2, 0, 2, 2],
        '┬' => [0, 1, 1, 1],
        '┳' => [0, 2, 2, 2],
        '┴' => [1, 1, 0, 1],
        '┻' => [2, 2, 0, 2],
        '┼' => [1, 1, 1, 1],
        '╋' => [2, 2, 2, 2],
        '╴' => [0, 0, 0, 1],
        '╵' => [1, 0, 0, 0],
        '╶' => [0, 1, 0, 0],
        '╷' => [0, 0, 1, 0],
        _ => return None,
    })
}

/// The shapes for `c` in a cell of `width` by `height` pixels, or `None` to draw its glyph.
pub(super) fn shapes(c: char, width: f32, height: f32) -> Option<Vec<Shape>> {
    let code = u32::from(c);
    match code {
        0x2580 => return Some(vec![(0.0, 0.0, 1.0, 0.5)]),
        0x2581..=0x2588 => {
            let fill = (code - 0x2580) as f32 / 8.0;
            return Some(vec![(0.0, 1.0 - fill, 1.0, 1.0)]);
        }
        0x2589..=0x258f => {
            let fill = (0x2590 - code) as f32 / 8.0;
            return Some(vec![(0.0, 0.0, fill, 1.0)]);
        }
        0x2590 => return Some(vec![(0.5, 0.0, 1.0, 1.0)]),
        0x2594 => return Some(vec![(0.0, 0.0, 1.0, 0.125)]),
        0x2595 => return Some(vec![(0.875, 0.0, 1.0, 1.0)]),
        _ => {}
    }
    let [up, right, down, left] = arms(c)?;
    let half = |weight: u8, size: f32| f32::from(weight) * 0.5 / size.max(1.0);
    let thick = up.max(right).max(down).max(left);
    let (jx, jy) = (half(thick, width), half(thick, height));
    let mut out = Vec::with_capacity(4);
    if up > 0 {
        out.push((0.5 - half(up, width), 0.0, 0.5 + half(up, width), 0.5 + jy));
    }
    if down > 0 {
        out.push((
            0.5 - half(down, width),
            0.5 - jy,
            0.5 + half(down, width),
            1.0,
        ));
    }
    if left > 0 {
        out.push((
            0.0,
            0.5 - half(left, height),
            0.5 + jx,
            0.5 + half(left, height),
        ));
    }
    if right > 0 {
        out.push((
            0.5 - jx,
            0.5 - half(right, height),
            1.0,
            0.5 + half(right, height),
        ));
    }
    Some(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lines_reach_the_cell_edges() {
        for (c, count) in [('─', 2), ('┼', 4), ('┌', 2), ('█', 1), ('▄', 1)] {
            let shapes = shapes(c, 7.0, 16.0).expect("shape");
            assert_eq!(shapes.len(), count, "{c}");
            for (l, t, r, b) in shapes {
                assert!(l < r && t < b && l >= 0.0 && t >= 0.0 && r <= 1.0 && b <= 1.0);
            }
        }
        assert_eq!(shapes('a', 7.0, 16.0), None);
        assert_eq!(shapes('╭', 7.0, 16.0), None);
    }
}
