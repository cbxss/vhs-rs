//! Box drawing and block characters, drawn from geometry so they join up
//! between cells whatever the font, line height or letter spacing. Fonts only
//! line up at their own natural cell size.

/// The left, right, up and down arms of U+2500..=U+257F: 0 none, 1 light,
/// 2 heavy, 3 double. `0000` marks dashes and diagonals (left to the font) and
/// arcs (drawn separately).
const ARMS: &str = "\
    1100 2200 0011 0022 0000 0000 0000 0000 0000 0000 0000 0000 0101 0201 0102 0202 \
    1001 2001 1002 2002 0110 0210 0120 0220 1010 2010 1020 2020 0111 0211 0121 0112 \
    0122 0221 0212 0222 1011 2011 1021 1012 1022 2021 2012 2022 1101 2101 1201 2201 \
    1102 2102 1202 2202 1110 2110 1210 2210 1120 2120 1220 2220 1111 2111 1211 2211 \
    1121 1112 1122 2121 1221 2112 1212 2221 2212 2122 1222 2222 0000 0000 0000 0000 \
    3300 0033 0301 0103 0303 3001 1003 3003 0310 0130 0330 3010 1030 3030 0311 0133 \
    0333 3011 1033 3033 3301 1103 3303 3310 1130 3330 3311 1133 3333 0000 0000 0000 \
    0000 0000 0000 0000 1000 0010 0100 0001 2000 0020 0200 0002 1200 0012 2100 0021";

/// Draws `ch` into a `w`x`h` cell as rectangles `(x0, y0, x1, y1, coverage)`
/// with light strokes `t` pixels thick. Returns `false`, drawing nothing, for
/// characters that belong to the font.
pub(crate) fn draw(
    ch: char,
    (w, h): (i32, i32),
    t: i32,
    rect: &mut impl FnMut(i32, i32, i32, i32, f32),
) -> bool {
    match ch {
        '\u{256d}'..='\u{2570}' => arc(ch, (w, h), t, rect),
        '\u{2500}'..='\u{257f}' => {
            let at = (ch as usize - 0x2500) * 5;
            let arms = ARMS.as_bytes()[at..at + 4].iter().map(|b| b - b'0');
            let arms: Vec<u8> = arms.collect();
            if arms == [0; 4] {
                return false;
            }
            lines([arms[0], arms[1], arms[2], arms[3]], (w, h), t, rect);
        }
        '\u{2580}'..='\u{259f}' => block(ch, (w, h), rect),
        _ => return false,
    }
    true
}

const fn thickness(weight: u8, t: i32) -> i32 {
    match weight {
        0 => 0,
        2 => 3 * t,
        _ => t,
    }
}

fn lines(
    [left, right, up, down]: [u8; 4],
    (w, h): (i32, i32),
    t: i32,
    rect: &mut impl FnMut(i32, i32, i32, i32, f32),
) {
    // Horizontal arms, then vertical ones by swapping the axes.
    let mut arms = |arms: [u8; 4], (len, across): (i32, i32), swap: bool| {
        let [back, ahead, near, far] = arms;
        for (arm, opposite, forward) in [(back, ahead, false), (ahead, back, true)] {
            if arm == 0 {
                continue;
            }
            let thick = thickness(arm, t);
            let offsets: &[i32] = if arm == 3 { &[-1, 1] } else { &[0] };
            for &side in offsets {
                // Distance the stroke starts from the middle, along the arm:
                // positive leaves a hole, negative reaches past the middle.
                let start = match side {
                    0 if near == 3 || far == 3 => {
                        if opposite != 0 {
                            0
                        } else if near == far {
                            t + 1
                        } else {
                            -(t + 1)
                        }
                    }
                    0 => 0,
                    _ => {
                        let (this, other) = if side < 0 { (near, far) } else { (far, near) };
                        match (this, other) {
                            (3, _) => t + 1,
                            (0, 3) => -(t + 1),
                            _ => 0,
                        }
                    }
                };
                // Cover the corner where the perpendicular strokes run.
                let perpendicular = thickness(near, t).max(thickness(far, t)).max(t);
                let corner = (len - perpendicular) / 2;
                let (a0, a1) = if forward {
                    (corner + start, len)
                } else {
                    (0, corner + perpendicular - start)
                };
                let b0 = (across - thick) / 2 + side * (t + 1);
                if swap {
                    rect(b0, a0, b0 + thick, a1, 1.0);
                } else {
                    rect(a0, b0, a1, b0 + thick, 1.0);
                }
            }
        }
    };
    arms([left, right, up, down], (w, h), false);
    arms([up, down, left, right], (h, w), true);
}

/// Rounded corners: a quarter circle and straight ends.
fn arc(ch: char, (w, h): (i32, i32), t: i32, rect: &mut impl FnMut(i32, i32, i32, i32, f32)) {
    let (goes_right, goes_down) = match ch {
        '\u{256d}' => (true, true),
        '\u{256e}' => (false, true),
        '\u{256f}' => (false, false),
        _ => (true, false),
    };
    let (x, y) = ((w - t) / 2, (h - t) / 2);
    let half = t as f32 / 2.0;
    let (cx, cy) = (x as f32 + half, y as f32 + half);
    let r = (w.min(h) / 2) as f32;
    let (sx, sy) = (
        if goes_right { 1.0 } else { -1.0 },
        if goes_down { 1.0 } else { -1.0 },
    );
    for py in 0..h {
        for px in 0..w {
            // Distance from the corner point, along each arm.
            let dx = (px as f32 + 0.5 - cx) * sx;
            let dy = (py as f32 + 0.5 - cy) * sy;
            let off = if dx < r && dy < r {
                ((r - dx).hypot(r - dy) - r).abs()
            } else if dx >= r {
                dy.abs()
            } else {
                dx.abs()
            };
            let coverage = (half + 0.5 - off).clamp(0.0, 1.0);
            if coverage > 0.0 {
                rect(px, py, px + 1, py + 1, coverage);
            }
        }
    }
}

fn block(ch: char, (w, h): (i32, i32), rect: &mut impl FnMut(i32, i32, i32, i32, f32)) {
    let part = |n: i32, of: i32| (of * n + 4) / 8;
    let code = ch as i32;
    match code {
        0x2580 => rect(0, 0, w, h - part(4, h), 1.0),
        0x2581..=0x2588 => rect(0, h - part(code - 0x2580, h), w, h, 1.0),
        0x2589..=0x258f => rect(0, 0, part(0x2590 - code, w), h, 1.0),
        0x2590 => rect(part(4, w), 0, w, h, 1.0),
        0x2591..=0x2593 => rect(0, 0, w, h, (code - 0x2590) as f32 / 4.0),
        0x2594 => rect(0, 0, w, part(1, h), 1.0),
        0x2595 => rect(w - part(1, w), 0, w, h, 1.0),
        _ => {
            // Upper left, upper right, lower left, lower right.
            let quadrants = [
                0b0010, 0b0001, 0b1000, 0b1011, 0b1001, 0b1110, 0b1101, 0b0100, 0b0110, 0b0111,
            ][(code - 0x2596) as usize];
            let (mx, my) = (part(4, w), h - part(4, h));
            for (bit, (x0, y0, x1, y1)) in [
                (0b1000, (0, 0, mx, my)),
                (0b0100, (mx, 0, w, my)),
                (0b0010, (0, my, mx, h)),
                (0b0001, (mx, my, w, h)),
            ] {
                if quadrants & bit != 0 {
                    rect(x0, y0, x1, y1, 1.0);
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const W: i32 = 11;
    const H: i32 = 15;

    fn picture(ch: char) -> Option<Vec<String>> {
        let mut px = vec![vec!['.'; W as usize]; H as usize];
        draw(ch, (W, H), 1, &mut |x0, y0, x1, y1, a| {
            assert!(
                x0 >= 0 && y0 >= 0 && x1 <= W && y1 <= H,
                "{ch} leaves its cell"
            );
            for y in y0..y1 {
                for x in x0..x1 {
                    if a >= 0.2 {
                        px[y as usize][x as usize] = '#';
                    }
                }
            }
        })
        .then(|| px.into_iter().map(|r| r.into_iter().collect()).collect())
    }

    fn edges(ch: char) -> [String; 4] {
        let p = picture(ch).unwrap();
        let column = |x: usize| p.iter().map(|r| r.as_bytes()[x] as char).collect();
        [
            column(0),
            column(W as usize - 1),
            p[0].clone(),
            p[H as usize - 1].clone(),
        ]
    }

    /// Whatever meets at a cell edge must line up with the plain line there.
    #[test]
    fn neighbours_join() {
        let [_, h_light, ..] = edges('─');
        let [.., v_light, _] = edges('│');
        let [_, h_double, ..] = edges('═');
        let [.., v_double, _] = edges('║');
        for ch in "┌├└┼╭╰╓╟╙╫".chars() {
            assert_eq!(edges(ch)[1], h_light, "{ch}");
        }
        for ch in "┐┤┘┼╮╯╖╢╜╫".chars() {
            assert_eq!(edges(ch)[0], h_light, "{ch}");
        }
        for ch in "└┘┴├┤╰╯╘╛╧╪".chars() {
            assert_eq!(edges(ch)[2], v_light, "{ch}");
        }
        for ch in "╔╠╚╦╩╬╒╞╘╪".chars() {
            assert_eq!(edges(ch)[1], h_double, "{ch}");
        }
        for ch in "╔╦╗╠╣╬╓╥╖╫".chars() {
            assert_eq!(edges(ch)[3], v_double, "{ch}");
        }
    }

    #[test]
    fn double_corner_shape() {
        let want = [
            "...........",
            "...........",
            "...........",
            "...........",
            "...........",
            "...########",
            "...#.......",
            "...#.......",
            "...#.......",
            "...#...####",
            "...#...#...",
            "...#...#...",
            "...#...#...",
            "...#...#...",
            "...#...#...",
        ];
        assert_eq!(picture('╔').unwrap(), want);
    }

    #[test]
    fn blocks_tile_the_cell() {
        let count = |ch| picture(ch).unwrap().concat().matches('#').count() as i32;
        assert_eq!(count('█'), W * H);
        for (a, b) in [
            ('▀', '▄'),
            ('▌', '▐'),
            ('▚', '▞'),
            ('▖', '▜'),
            ('▗', '▛'),
            ('▘', '▟'),
            ('▝', '▙'),
        ] {
            assert_eq!(count(a) + count(b), W * H, "{a}{b}");
        }
        assert_eq!(picture('a'), None);
        assert_eq!(picture('╱'), None);
    }
}
