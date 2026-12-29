//! Draws the grid of a terminal, cell by cell.

use std::ops::Range;

use alacritty_terminal::grid::Dimensions as _;
use alacritty_terminal::term::cell::{Cell, Flags};
use alacritty_terminal::term::color::Colors;
use alacritty_terminal::vte::ansi::{Color, CursorShape, NamedColor, Rgb};
use alacritty_terminal::{Term, event::EventListener};
use gpui_kit::*;

use crate::theme;

const FONT_SIZE: f32 = 12.5;

/// Size of one character.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Metrics {
    pub width: Pixels,
    pub height: Pixels,
}

impl Metrics {
    pub fn read(window: &Window) -> Self {
        let text = window.text_system();
        let id = text.resolve_font(&font(theme::MONO));
        let size = px(FONT_SIZE);
        // No room between the lines, or the frames that programs draw would be cut.
        let height = (f32::from(text.ascent(id, size)) + f32::from(text.descent(id, size)).abs()).round();
        Self { width: text.em_advance(id, size).unwrap_or(px(7.5)).max(px(1.)), height: px(height.max(1.)) }
    }
}

/// Characters of one look that follow each other on a row.
struct Piece {
    row: usize,
    column: usize,
    text: String,
    run: TextRun,
    /// Each character takes exactly one cell.
    even: bool,
}

struct Fill {
    row: usize,
    columns: Range<usize>,
    color: Hsla,
}

struct Cursor {
    row: usize,
    column: usize,
    cells: usize,
    shape: CursorShape,
}

pub struct Screen {
    fills: Vec<Fill>,
    pieces: Vec<Piece>,
    cursor: Option<Cursor>,
}

fn from_rgb(c: Rgb) -> Hsla {
    rgb(u32::from(c.r) << 16 | u32::from(c.g) << 8 | u32::from(c.b)).into()
}

/// The sixteen named colors, readable on the panel in both modes.
const DARK: [u32; 16] = [
    0x3b3a36, 0xe5706b, 0x86c06c, 0xd9b25f, 0x6ea4e8, 0xb78be0, 0x5fbcc0, 0xd4d1c9, 0x77746c, 0xf08d88, 0xa3d68b, 0xebc980, 0x93bdf2, 0xcdaaed, 0x86d3d6,
    0xf5f3ee,
];
const LIGHT: [u32; 16] = [
    0x2b2a27, 0xb93a35, 0x3d7a28, 0x8a6100, 0x2560b0, 0x7a43ad, 0x1d7278, 0x6b6860, 0x8a877e, 0xa62f2a, 0x336b20, 0x775300, 0x1d5099, 0x6a3699, 0x166066,
    0x3c3a35,
];

/// Color number `ix` of the 256 that programs can ask for.
fn indexed(ix: usize) -> Hsla {
    let named = if theme::is_dark() { &DARK } else { &LIGHT };
    match ix {
        0..=15 => rgb(named[ix]).into(),
        16..=231 => {
            let level = |n: usize| if n == 0 { 0 } else { 55 + 40 * n as u32 };
            let n = ix - 16;
            rgb(level(n / 36) << 16 | level(n / 6 % 6) << 8 | level(n % 6)).into()
        }
        _ => {
            let v = (8 + 10 * (ix.min(255) - 232)) as u32;
            rgb(v << 16 | v << 8 | v).into()
        }
    }
}

fn resolve(color: Color, own: &Colors) -> Hsla {
    match color {
        Color::Spec(c) => from_rgb(c),
        Color::Indexed(ix) => own[usize::from(ix)].map_or_else(|| indexed(usize::from(ix)), from_rgb),
        Color::Named(name) => {
            if let Some(c) = own[name] {
                return from_rgb(c);
            }
            match name {
                NamedColor::Background => theme::bg_pane().alpha(1.),
                NamedColor::Foreground | NamedColor::BrightForeground | NamedColor::Cursor => theme::text(),
                NamedColor::DimForeground => theme::text_muted(),
                name if (name as usize) < 16 => indexed(name as usize),
                name => indexed(name as usize - NamedColor::DimBlack as usize).opacity(0.7),
            }
        }
    }
}

/// The color a program is told when it asks for number `ix`.
pub fn answer(ix: usize) -> Rgb {
    let color = match ix {
        0..=255 => indexed(ix),
        257 => theme::bg_pane().alpha(1.),
        _ => theme::text(),
    };
    let c = Rgba::from(color);
    let byte = |v: f32| (v.clamp(0., 1.) * 255.).round() as u8;
    Rgb { r: byte(c.r), g: byte(c.g), b: byte(c.b) }
}

impl Screen {
    pub fn read<T: EventListener>(term: &Term<T>) -> Self {
        let content = term.renderable_content();
        let offset = content.display_offset as i32;
        let (colors, selection) = (content.colors, content.selection);
        let mut screen = Screen { fills: Vec::new(), pieces: Vec::new(), cursor: None };
        for indexed in content.display_iter {
            let row = (indexed.point.line.0 + offset) as usize;
            let column = indexed.point.column.0;
            let selected = selection.is_some_and(|s| s.contains(indexed.point));
            screen.add(indexed.cell, row, column, selected, colors);
        }
        let row = content.cursor.point.line.0 + offset;
        if content.cursor.shape != CursorShape::Hidden && (0..term.screen_lines() as i32).contains(&row) {
            let wide = term.grid()[content.cursor.point].flags.contains(Flags::WIDE_CHAR);
            screen.cursor = Some(Cursor {
                row: row as usize,
                column: content.cursor.point.column.0,
                cells: if wide { 2 } else { 1 },
                shape: content.cursor.shape,
            });
        }
        screen
    }

    fn add(&mut self, cell: &Cell, row: usize, column: usize, selected: bool, colors: &Colors) {
        let flags = cell.flags;
        let (mut fg, mut bg) = (resolve(cell.fg, colors), resolve(cell.bg, colors));
        let mut plain = cell.bg == Color::Named(NamedColor::Background);
        if flags.contains(Flags::INVERSE) {
            std::mem::swap(&mut fg, &mut bg);
            plain = false;
        }
        if flags.contains(Flags::DIM) {
            fg = fg.opacity(0.65);
        }
        if selected {
            bg = theme::blue().opacity(0.35);
            plain = false;
        }
        if !plain {
            match self.fills.last_mut() {
                Some(last) if last.row == row && last.columns.end == column && last.color == bg => last.columns.end += 1,
                _ => self.fills.push(Fill { row, columns: column..column + 1, color: bg }),
            }
        }
        let lined = flags.intersects(Flags::ALL_UNDERLINES | Flags::STRIKEOUT);
        if flags.intersects(Flags::WIDE_CHAR_SPACER | Flags::LEADING_WIDE_CHAR_SPACER | Flags::HIDDEN) || (cell.c == ' ' && !lined) {
            return;
        }
        let c = if cell.c.is_control() { ' ' } else { cell.c };
        let mut face = font(theme::MONO);
        if flags.contains(Flags::BOLD) {
            face.weight = FontWeight::BOLD;
        }
        if flags.contains(Flags::ITALIC) {
            face.style = FontStyle::Italic;
        }
        let run = TextRun {
            len: 0,
            font: face,
            color: fg,
            background_color: None,
            underline: flags.intersects(Flags::ALL_UNDERLINES).then(|| UnderlineStyle {
                thickness: px(1.),
                color: Some(cell.underline_color().map_or(fg, |c| resolve(c, colors))),
                wavy: flags.contains(Flags::UNDERCURL),
            }),
            strikethrough: flags.contains(Flags::STRIKEOUT).then(|| StrikethroughStyle { thickness: px(1.), color: Some(fg) }),
        };
        let marks = cell.zerowidth().unwrap_or_default();
        let even = marks.is_empty() && !flags.contains(Flags::WIDE_CHAR);
        if even
            && let Some(last) = self.pieces.last_mut()
            && last.even
            && last.row == row
            && last.column + last.text.chars().count() == column
            && (TextRun { len: 0, ..last.run.clone() }) == run
        {
            last.text.push(c);
            last.run.len = last.text.len();
            return;
        }
        let text: String = std::iter::once(c).chain(marks.iter().copied()).collect();
        self.pieces.push(Piece { row, column, run: TextRun { len: text.len(), ..run }, text, even });
    }

    /// `marked`: what the input method is still composing, shown at the cursor.
    pub fn paint(self, origin: Point<Pixels>, cell: Metrics, focused: bool, marked: &str, window: &mut Window, cx: &mut App) {
        let at = |row: usize, column: usize| origin + point(cell.width * column as f32, cell.height * row as f32);
        for f in &self.fills {
            window.paint_quad(fill(Bounds::new(at(f.row, f.columns.start), size(cell.width * f.columns.len() as f32, cell.height)), f.color));
        }
        let on_block = focused && marked.is_empty();
        if let Some(c) = &self.cursor {
            let room = Bounds::new(at(c.row, c.column), size(cell.width * c.cells as f32, cell.height));
            let color = theme::text();
            match c.shape {
                _ if !focused => window.paint_quad(outline(room, color.opacity(0.6), BorderStyle::Solid)),
                CursorShape::Beam => window.paint_quad(fill(Bounds::new(room.origin, size(px(2.), room.size.height)), color)),
                CursorShape::Underline => {
                    let low = room.origin + point(px(0.), room.size.height - px(2.));
                    window.paint_quad(fill(Bounds::new(low, size(room.size.width, px(2.))), color));
                }
                CursorShape::HollowBlock => window.paint_quad(outline(room, color, BorderStyle::Solid)),
                _ => window.paint_quad(fill(room, color.opacity(0.45))),
            }
        }
        let mut write = |row: usize, column: usize, text: String, run: TextRun, even: bool, window: &mut Window| {
            let line = window.text_system().shape_line(text.into(), px(FONT_SIZE), &[run], even.then_some(cell.width));
            line.paint(at(row, column), cell.height, TextAlign::Left, None, window, cx).ok();
        };
        for p in self.pieces {
            write(p.row, p.column, p.text, p.run, p.even, window);
        }
        if let Some(c) = self.cursor.filter(|_| !on_block && !marked.is_empty()) {
            let run = TextRun {
                len: marked.len(),
                font: font(theme::MONO),
                color: theme::text(),
                background_color: None,
                underline: Some(UnderlineStyle { thickness: px(1.), color: None, wavy: false }),
                strikethrough: None,
            };
            write(c.row, c.column, marked.to_string(), run, false, window);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::Screen;
    use alacritty_terminal::event::VoidListener;
    use alacritty_terminal::term::{Config, Term, test::TermSize};
    use alacritty_terminal::vte::ansi::Processor;

    #[test]
    fn a_row_is_cut_where_its_look_changes() {
        let mut term = Term::new(Config::default(), &TermSize::new(20, 3), VoidListener);
        let mut parser: Processor = Processor::new();
        parser.advance(&mut term, "ab\x1b[31mcd\x1b[0m 漢e\r\n\x1b[44mx".as_bytes());
        let screen = Screen::read(&term);
        let pieces: Vec<_> = screen.pieces.iter().map(|p| (p.row, p.column, p.text.as_str())).collect();
        assert_eq!(pieces, [(0, 0, "ab"), (0, 2, "cd"), (0, 5, "漢"), (0, 7, "e"), (1, 0, "x")]);
        assert_eq!(screen.fills.len(), 1);
        let cursor = screen.cursor.unwrap();
        assert_eq!((cursor.row, cursor.column), (1, 1));
    }
}
