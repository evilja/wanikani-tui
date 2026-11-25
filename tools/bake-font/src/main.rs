//! Extracts the pixels of a Kuronuri TTF into the bitmap format read by `src/pixel.rs`.
//!
//! Usage: bake-font FONT.ttf GRID BOTTOM TOP OUT.bin FALLBACK.ttf RADICALS.txt
//!
//! GRID is the size of a pixel in font units; BOTTOM and TOP are the rows to keep, counted in
//! pixels up from the baseline (TOP is exclusive). Characters that only the fallback font has are
//! rasterized from its outlines. Both fonts must have the same number of units per em. RADICALS has
//! drawings of radicals without a character, separated by blank lines: a line with a private use code
//! point and the radical's slug, then the rows, with `#` for set pixels.
//!
//! Output: one byte for the height and one for the widest glyph, then one record per character,
//! sorted: code point (u32 LE), width (u8), and each row as a u64 LE whose lowest bit is the
//! leftmost pixel, cut down to the bytes the widest glyph needs.

use ab_glyph::{Font, FontRef, OutlineCurve, Point};

/// Samples per pixel in each direction, for outlines that do not follow the pixel grid.
const SAMPLES: u32 = 8;
/// How much of a pixel must be covered to set it. Less for large pixels, so that strokes thinner than
/// a pixel do not get lost.
fn min_coverage(grid: f32) -> f32 {
    if grid < 50.0 { 0.4 } else { 0.25 }
}
const CURVE_STEPS: usize = 8;

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let [ttf, grid, bottom, top, out, fallback, radicals] = args.as_slice() else {
        panic!("usage: bake-font FONT.ttf GRID BOTTOM TOP OUT.bin FALLBACK.ttf RADICALS.txt");
    };
    let grid: f32 = grid.parse().expect("GRID");
    let bottom: i32 = bottom.parse().expect("BOTTOM");
    let top: i32 = top.parse().expect("TOP");
    let data = std::fs::read(ttf).expect("read font");
    let font = FontRef::try_from_slice(&data).expect("parse font");
    let fallback_data = std::fs::read(fallback).expect("read fallback font");
    let fallback = FontRef::try_from_slice(&fallback_data).expect("parse fallback font");
    assert_eq!(font.units_per_em(), fallback.units_per_em());

    let mut glyphs: Vec<(char, usize, Vec<u64>)> = (0x20..0x30000)
        .filter_map(char::from_u32)
        .filter(|character| is_wanted(*character))
        .filter_map(|character| {
            let has_glyph = |font: &FontRef| font.glyph_id(character).0 != 0;
            let is_fallback = !has_glyph(&font);
            let font = if is_fallback { &fallback } else { &font };
            if !has_glyph(font) {
                return None;
            }
            let id = font.glyph_id(character);
            let width = (font.h_advance_unscaled(id) / grid).round() as usize;
            let edges = edges(font, character, is_fallback);
            let rows = (bottom..top)
                .rev()
                .map(|y| {
                    (0..width)
                        .filter(|x| {
                            let samples = if is_fallback { SAMPLES } else { 1 };
                            let coverage = coverage(&edges, *x as f32, y as f32, grid, samples);
                            coverage >= min_coverage(grid)
                        })
                        .fold(0, |row, x| row | 1u64 << x)
                })
                .collect();
            Some((character, width, rows))
        })
        .collect();

    let radicals = std::fs::read_to_string(radicals).expect("read radicals");
    glyphs.extend(radicals.trim().split("\n\n").map(parse_drawing));
    glyphs.sort_by_key(|glyph| glyph.0);
    let height = (top - bottom) as usize;
    assert!(glyphs.iter().all(|glyph| glyph.2.len() == height));

    let max_width = glyphs.iter().map(|glyph| glyph.1).max().expect("no glyphs");
    assert!(max_width <= 64);
    let row_bytes = max_width.div_ceil(8);
    let mut bytes = vec![(top - bottom) as u8, max_width as u8];
    for (character, width, rows) in &glyphs {
        bytes.extend((*character as u32).to_le_bytes());
        bytes.push(*width as u8);
        for row in rows {
            bytes.extend(&row.to_le_bytes()[..row_bytes]);
        }
    }
    std::fs::write(out, &bytes).expect("write output");
    println!("{out}: {} glyphs, {} bytes", glyphs.len(), bytes.len());
}

fn parse_drawing(text: &str) -> (char, usize, Vec<u64>) {
    let mut lines = text.lines();
    let code = lines.next().and_then(|line| line.split(' ').next());
    let character = code
        .and_then(|code| u32::from_str_radix(code, 16).ok())
        .and_then(char::from_u32)
        .unwrap_or_else(|| panic!("bad code point: {text}"));
    let lines: Vec<&str> = lines.collect();
    let width = lines[0].len();
    assert!(lines.iter().all(|line| line.len() == width), "{text}");
    let rows = lines
        .iter()
        .map(|line| {
            let set = line.bytes().enumerate().filter(|(_, pixel)| *pixel == b'#');
            set.fold(0, |row, (x, _)| row | 1u64 << x)
        })
        .collect();
    (character, width, rows)
}

/// ASCII, kana, and CJK symbols, radicals and ideographs.
fn is_wanted(character: char) -> bool {
    matches!(
        u32::from(character),
        0x20..=0x7e
            | 0x2e80..=0x2fdf
            | 0x3000..=0x30ff
            | 0x31c0..=0x31ff
            | 0x3400..=0x4dbf
            | 0x4e00..=0x9fff
            | 0xf900..=0xfaff
            | 0xff01..=0xff9f
            | 0x20000..=0x2ffff
    )
}

fn edges(font: &FontRef, character: char, allows_curves: bool) -> Vec<(Point, Point)> {
    let Some(outline) = font.outline(font.glyph_id(character)) else {
        return Vec::new();
    };
    let mut edges = Vec::new();
    for curve in &outline.curves {
        let mut points = match curve {
            OutlineCurve::Line(from, to) => vec![*from, *to],
            _ if !allows_curves => panic!("{character} has curves, so it is not a pixel glyph"),
            OutlineCurve::Quad(a, b, c) => bezier(&[*a, *b, *c]),
            OutlineCurve::Cubic(a, b, c, d) => bezier(&[*a, *b, *c, *d]),
        };
        let mut from = points.remove(0);
        for to in points {
            edges.push((from, to));
            from = to;
        }
    }
    edges
}

/// Points along a Bézier curve, by De Casteljau's algorithm.
fn bezier(controls: &[Point]) -> Vec<Point> {
    (0..=CURVE_STEPS)
        .map(|step| {
            let t = step as f32 / CURVE_STEPS as f32;
            let mut points = controls.to_vec();
            while points.len() > 1 {
                points = points
                    .windows(2)
                    .map(|pair| Point {
                        x: pair[0].x + (pair[1].x - pair[0].x) * t,
                        y: pair[0].y + (pair[1].y - pair[0].y) * t,
                    })
                    .collect();
            }
            points[0]
        })
        .collect()
}

/// How much of a pixel is inside, from 0 to 1.
fn coverage(edges: &[(Point, Point)], x: f32, y: f32, grid: f32, samples: u32) -> f32 {
    let offset = |sample: u32| (sample as f32 + 0.5) / samples as f32;
    let inside = (0..samples)
        .flat_map(|row| (0..samples).map(move |column| (column, row)))
        .filter(|(column, row)| {
            is_inside(
                edges,
                (x + offset(*column)) * grid,
                (y + offset(*row)) * grid,
            )
        })
        .count();
    inside as f32 / (samples * samples) as f32
}

/// Nonzero winding rule, casting a ray to the right.
fn is_inside(edges: &[(Point, Point)], x: f32, y: f32) -> bool {
    let winding: i32 = edges
        .iter()
        .filter(|(from, to)| (from.y <= y) != (to.y <= y))
        .filter(|(from, to)| from.x + (to.x - from.x) * (y - from.y) / (to.y - from.y) > x)
        .map(|(from, to)| if to.y > from.y { 1 } else { -1 })
        .sum();
    winding != 0
}
