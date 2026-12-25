use ratatui::buffer::Buffer;
use ratatui::layout::Rect;
use ratatui::style::Style;
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, Paragraph, Widget};
use ratatui::Frame;

use crate::live::{MatchSnapshot, PlayerSnapshot};
use crate::rules::{
    piece_cells, Board, GarbageMeter, Piece, BOARD_WIDTH, CELL_EMPTY, VISIBLE_HEIGHT,
};
use crate::ui::theme;

const GRID_WIDTH: u16 = 20;
const HOLD_WIDTH: u16 = 9;
const NEXT_WIDTH: u16 = 8;
const PANEL_BODY_WIDTH: u16 = HOLD_WIDTH + 1 + GRID_WIDTH + 1 + NEXT_WIDTH;
pub const PLAYER_PANEL_WIDTH: u16 = PANEL_BODY_WIDTH + 2;
pub const PLAYER_PANEL_HEIGHT: u16 = 22;
pub const MATCH_WIDTH: u16 = PLAYER_PANEL_WIDTH * 2 + 1;
pub const MATCH_HEIGHT: u16 = 1 + PLAYER_PANEL_HEIGHT;
pub const MATCH_STACKED_HEIGHT: u16 = 1 + PLAYER_PANEL_HEIGHT * 2;
const MINI_CELL_WIDTH: u16 = 2;
const MAX_NEXT_SHOWN: usize = 6;

pub fn match_panel_height(width: u16) -> u16 {
    if width >= MATCH_WIDTH {
        MATCH_HEIGHT
    } else {
        MATCH_STACKED_HEIGHT
    }
}

pub fn overflow_cells(board: &Board) -> usize {
    let mut count = 0;
    for y in VISIBLE_HEIGHT..crate::rules::BOARD_HEIGHT {
        for x in 0..BOARD_WIDTH {
            if board.cell(x, y) != CELL_EMPTY {
                count += 1;
            }
        }
    }
    count
}

pub struct BoardWidget<'a> {
    board: &'a Board,
    title: Option<&'a str>,
}

impl<'a> BoardWidget<'a> {
    pub fn new(board: &'a Board) -> Self {
        Self { board, title: None }
    }

    pub fn title(mut self, title: &'a str) -> Self {
        self.title = Some(title);
        self
    }
}

impl Widget for BoardWidget<'_> {
    fn render(self, area: Rect, buf: &mut Buffer) {
        let area = area.intersection(buf.area);
        if area.width < 3 || area.height < 3 {
            return;
        }
        let overflow = overflow_cells(self.board);
        let block = Block::bordered()
            .border_style(theme::border_style())
            .title(panel_title(self.title.unwrap_or("board"), false, overflow));
        let inner = block.inner(area);
        block.render(area, buf);
        if inner.width < 2 || inner.height == 0 {
            return;
        }
        let grid_width = (inner.width / 2 * 2).min(GRID_WIDTH);
        let grid_x = inner.x + (inner.width - grid_width) / 2;
        render_grid(
            buf,
            Rect::new(grid_x, inner.y, grid_width, inner.height),
            self.board,
        );
    }
}

pub struct PlayerPanel<'a> {
    pub player: &'a PlayerSnapshot,
    pub title: &'a str,
}

impl Widget for PlayerPanel<'_> {
    fn render(self, area: Rect, buf: &mut Buffer) {
        let area = area.intersection(buf.area);
        if area.width < 3 || area.height < 3 {
            return;
        }
        let overflow = overflow_cells(&self.player.board);
        let block = Block::bordered()
            .border_style(theme::border_style())
            .title(panel_title(self.title, self.player.dead, overflow));
        let inner = block.inner(area);
        block.render(area, buf);
        if inner.width == 0 || inner.height == 0 {
            return;
        }
        if inner.width >= PANEL_BODY_WIDTH {
            let content_x = inner.x + (inner.width - PANEL_BODY_WIDTH) / 2;
            let hold_area = Rect::new(content_x, inner.y, HOLD_WIDTH, inner.height);
            let grid_area = Rect::new(
                content_x + HOLD_WIDTH + 1,
                inner.y,
                GRID_WIDTH,
                inner.height,
            );
            let next_area = Rect::new(
                content_x + HOLD_WIDTH + 1 + GRID_WIDTH + 1,
                inner.y,
                NEXT_WIDTH,
                inner.height,
            );
            let separator_left = content_x + HOLD_WIDTH;
            let separator_right = content_x + HOLD_WIDTH + 1 + GRID_WIDTH;
            for row in 0..inner.height {
                put(
                    buf,
                    inner,
                    separator_left,
                    inner.y + row,
                    "│",
                    theme::border_style(),
                );
                put(
                    buf,
                    inner,
                    separator_right,
                    inner.y + row,
                    "│",
                    theme::border_style(),
                );
            }
            render_grid(buf, grid_area, &self.player.board);
            render_garbage_bar(
                buf,
                Rect::new(separator_left, inner.y, 1, inner.height),
                &self.player.garbage,
            );
            render_hold_column(buf, hold_area, self.player);
            render_next_column(buf, next_area, self.player);
        } else if inner.width >= GRID_WIDTH {
            let grid_x = inner.x + (inner.width - GRID_WIDTH) / 2;
            if grid_x > inner.x {
                render_garbage_bar(
                    buf,
                    Rect::new(grid_x - 1, inner.y, 1, inner.height),
                    &self.player.garbage,
                );
            }
            render_grid(
                buf,
                Rect::new(grid_x, inner.y, GRID_WIDTH, inner.height),
                &self.player.board,
            );
        } else {
            let grid_width = inner.width / 2 * 2;
            if grid_width > 0 {
                render_grid(
                    buf,
                    Rect::new(inner.x, inner.y, grid_width, inner.height),
                    &self.player.board,
                );
            }
        }
    }
}

pub struct MatchPanel<'a> {
    pub snapshot: &'a MatchSnapshot,
}

impl Widget for MatchPanel<'_> {
    fn render(self, area: Rect, buf: &mut Buffer) {
        let area = area.intersection(buf.area);
        if area.width == 0 || area.height == 0 {
            return;
        }
        let header = match_header(self.snapshot);
        Paragraph::new(header).render(Rect::new(area.x, area.y, area.width, 1), buf);
        if area.height <= 1 {
            return;
        }
        let content_y = area.y + 1;
        let content_height = area.height - 1;
        if area.width >= MATCH_WIDTH {
            let pane_height = PLAYER_PANEL_HEIGHT.min(content_height);
            let first_area = Rect::new(area.x, content_y, PLAYER_PANEL_WIDTH, pane_height);
            let second_area = Rect::new(
                area.x + PLAYER_PANEL_WIDTH + 1,
                content_y,
                PLAYER_PANEL_WIDTH,
                pane_height,
            );
            PlayerPanel {
                player: &self.snapshot.first,
                title: "first",
            }
            .render(first_area, buf);
            PlayerPanel {
                player: &self.snapshot.second,
                title: "second",
            }
            .render(second_area, buf);
        } else {
            let pane_width = area.width.min(PLAYER_PANEL_WIDTH);
            let pane_x = area.x + (area.width - pane_width) / 2;
            let first_height = PLAYER_PANEL_HEIGHT.min(content_height);
            let first_area = Rect::new(pane_x, content_y, pane_width, first_height);
            PlayerPanel {
                player: &self.snapshot.first,
                title: "first",
            }
            .render(first_area, buf);
            let second_y = content_y + PLAYER_PANEL_HEIGHT;
            if second_y < area.y + area.height {
                let second_height = PLAYER_PANEL_HEIGHT.min(area.y + area.height - second_y);
                let second_area = Rect::new(pane_x, second_y, pane_width, second_height);
                PlayerPanel {
                    player: &self.snapshot.second,
                    title: "second",
                }
                .render(second_area, buf);
            }
        }
    }
}

pub fn render_board(frame: &mut Frame, area: Rect, board: &Board) {
    frame.render_widget(BoardWidget::new(board), area);
}

pub fn render_player(frame: &mut Frame, area: Rect, player: &PlayerSnapshot, title: &str) {
    frame.render_widget(PlayerPanel { player, title }, area);
}

pub fn render_match(frame: &mut Frame, area: Rect, snapshot: &MatchSnapshot) {
    frame.render_widget(MatchPanel { snapshot }, area);
}

fn panel_title(title: &str, dead: bool, overflow: usize) -> Line<'static> {
    let mut spans = vec![Span::styled(title.to_string(), theme::title_style())];
    if dead {
        spans.push(Span::styled(" DEAD".to_string(), theme::error_style()));
    }
    if overflow > 0 {
        spans.push(Span::styled(
            format!("  ▲{overflow} OVERFLOW"),
            theme::warning_style(),
        ));
    }
    Line::from(spans)
}

fn match_header(snapshot: &MatchSnapshot) -> Line<'static> {
    Line::from(vec![
        Span::styled(snapshot.label.clone(), theme::title_style()),
        Span::styled("  ·  ".to_string(), theme::muted_style()),
        Span::styled(snapshot.platform.to_string(), theme::text_style()),
        Span::styled("  ·  ".to_string(), theme::muted_style()),
        Span::styled(format!("turn {}", snapshot.turn), theme::muted_style()),
    ])
}

fn render_grid(buf: &mut Buffer, area: Rect, board: &Board) {
    if area.width < 2 || area.height == 0 {
        return;
    }
    let columns = ((area.width / 2) as usize).min(BOARD_WIDTH);
    let rows = (area.height as usize).min(VISIBLE_HEIGHT);
    for row in 0..rows {
        let board_y = VISIBLE_HEIGHT - 1 - row;
        for column in 0..columns {
            let code = board.cell(column, board_y);
            let style = theme::cell_style(code);
            let symbol = theme::cell_symbol(code);
            let x = area.x + (column as u16) * 2;
            let y = area.y + row as u16;
            for offset in 0..2 {
                if let Some(cell) = buf.cell_mut((x + offset, y)) {
                    cell.set_symbol(symbol).set_style(style);
                }
            }
        }
    }
}

fn render_garbage_bar(buf: &mut Buffer, area: Rect, garbage: &GarbageMeter) {
    if area.width == 0 || area.height == 0 {
        return;
    }
    let rows = area.height;
    let active = garbage.active.clamp(0, rows as i32) as u16;
    let pending = garbage.pending.clamp(0, (rows - active) as i32) as u16;
    for offset in 0..active {
        put_garbage_block(buf, area.x, area.y + rows - 1 - offset, true);
    }
    for offset in 0..pending {
        put_garbage_block(buf, area.x, area.y + rows - 1 - active - offset, false);
    }
}

fn put_garbage_block(buf: &mut Buffer, x: u16, y: u16, active: bool) {
    if let Some(cell) = buf.cell_mut((x, y)) {
        cell.set_symbol("█").set_style(theme::garbage_style(active));
    }
}

fn render_hold_column(buf: &mut Buffer, area: Rect, player: &PlayerSnapshot) {
    put_centered(buf, area, 0, "HOLD", theme::accent_style());
    match player.hold {
        Some(piece) => render_mini_piece(buf, area, 1, piece),
        None => put_centered(buf, area, 1, "none", theme::muted_style()),
    }
    put_centered(buf, area, 4, "CURRENT", theme::accent_style());
    render_mini_piece(buf, area, 5, player.current);
    put_centered(buf, area, 9, "STATS", theme::muted_style());
    let stats = [
        ("atk", compact_count(player.attack)),
        ("raw", compact_count(player.raw_attack)),
        ("clr", compact_count(player.clear)),
        ("mv", compact_count(player.moves)),
        ("cmb", player.combo.to_string()),
        ("b2b", player.b2b.to_string()),
        ("und", player.under_attack.to_string()),
    ];
    for (index, (label, value)) in stats.iter().enumerate() {
        let y = area.y + 10 + index as u16;
        put(buf, area, area.x, y, label, theme::muted_style());
        put(buf, area, area.x + 4, y, value, theme::text_style());
    }
    if player.dead {
        put_centered(buf, area, 17, "DEAD", theme::error_style());
    }
}

fn render_next_column(buf: &mut Buffer, area: Rect, player: &PlayerSnapshot) {
    put_centered(buf, area, 0, "NEXT", theme::accent_style());
    if player.next.is_empty() {
        put_centered(buf, area, 2, "none", theme::muted_style());
        return;
    }
    for (index, piece) in player.next.iter().take(MAX_NEXT_SHOWN).enumerate() {
        let row = 2 + (index as u16) * 3;
        if row + 1 >= area.height {
            break;
        }
        render_mini_piece(buf, area, row, *piece);
    }
}

fn render_mini_piece(buf: &mut Buffer, area: Rect, anchor_y: u16, piece: Piece) {
    let cells = piece_cells(piece);
    let shape_width = cells.iter().map(|(x, _)| *x as u16 + 1).max().unwrap_or(0);
    let pixel_width = shape_width * MINI_CELL_WIDTH;
    let base_x = area.x + area.width.saturating_sub(pixel_width) / 2;
    let base_y = area.y.saturating_add(anchor_y);
    let style = Style::new()
        .fg(theme::piece_color(piece.code()))
        .add_modifier(ratatui::style::Modifier::BOLD);
    for &(cx, cy) in cells {
        let x = base_x + cx as u16 * MINI_CELL_WIDTH;
        let y = base_y + cy as u16;
        for offset in 0..MINI_CELL_WIDTH {
            if in_rect(area, x + offset, y) {
                if let Some(cell) = buf.cell_mut((x + offset, y)) {
                    cell.set_symbol("█").set_style(style);
                }
            }
        }
    }
}

fn compact_count(value: u64) -> String {
    if value < 100_000 {
        value.to_string()
    } else if value < 1_000_000 {
        format!("{}k", value / 1000)
    } else if value < 100_000_000 {
        format!("{:.1}M", value as f64 / 1_000_000.0)
    } else {
        format!("{}M", value / 1_000_000)
    }
}

fn in_rect(area: Rect, x: u16, y: u16) -> bool {
    x >= area.x && x < area.x + area.width && y >= area.y && y < area.y + area.height
}

fn put(buf: &mut Buffer, area: Rect, x: u16, y: u16, text: &str, style: Style) {
    if !in_rect(area, x, y) {
        return;
    }
    let max_width = (area.x + area.width - x) as usize;
    buf.set_stringn(x, y, text, max_width, style);
}

fn put_centered(buf: &mut Buffer, area: Rect, row: u16, text: &str, style: Style) {
    let y = area.y.saturating_add(row);
    if y >= area.y + area.height || area.width == 0 {
        return;
    }
    let width = text.chars().count() as u16;
    let x = if width >= area.width {
        area.x
    } else {
        area.x + (area.width - width) / 2
    };
    put(buf, area, x, y, text, style);
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::live::PlayerSnapshot;
    use crate::platform::Platform;
    use crate::rules::CELL_GARBAGE;
    use ratatui::backend::TestBackend;
    use ratatui::style::Color;
    use ratatui::Terminal;

    fn render_buffer(width: u16, height: u16, draw: impl FnOnce(&mut Frame)) -> Buffer {
        let backend = TestBackend::new(width, height);
        let mut terminal = Terminal::new(backend).unwrap();
        terminal.draw(draw).unwrap();
        terminal.backend().buffer().clone()
    }

    fn buffer_text(buffer: &Buffer) -> String {
        let mut text = String::new();
        for y in 0..buffer.area.height {
            for x in 0..buffer.area.width {
                text.push_str(buffer[(x, y)].symbol());
            }
            text.push('\n');
        }
        text
    }

    fn row_of(buffer: &Buffer, needle: &str) -> Option<u16> {
        for y in 0..buffer.area.height {
            let mut row = String::new();
            for x in 0..buffer.area.width {
                row.push_str(buffer[(x, y)].symbol());
            }
            if row.contains(needle) {
                return Some(y);
            }
        }
        None
    }

    fn player_with(
        board: Board,
        current: Piece,
        hold: Option<Piece>,
        next: Vec<Piece>,
    ) -> PlayerSnapshot {
        PlayerSnapshot {
            board,
            hold,
            next,
            current,
            combo: 1,
            b2b: 2,
            under_attack: 0,
            garbage: GarbageMeter::default(),
            attack: 12,
            raw_attack: 20,
            clear: 3,
            moves: 40,
            dead: false,
        }
    }

    fn board_cells(piece: Piece) -> Vec<[i32; 2]> {
        piece_cells(piece)
            .iter()
            .map(|&(x, y)| [x as i32, 1 - y as i32])
            .collect()
    }

    fn board_with(piece: Piece) -> Board {
        let mut board = Board::new();
        board.place_cells(piece, &board_cells(piece)).unwrap();
        board
    }

    fn match_snapshot() -> MatchSnapshot {
        let first = player_with(
            board_with(Piece::T),
            Piece::L,
            Some(Piece::I),
            vec![Piece::O, Piece::S, Piece::Z],
        );
        let second = player_with(
            board_with(Piece::I),
            Piece::Z,
            Some(Piece::T),
            vec![Piece::J, Piece::L],
        );
        MatchSnapshot {
            platform: Platform::Toj,
            label: "duel".to_string(),
            match_key: 1,
            turn: 7,
            finished: false,
            first,
            second,
        }
    }

    #[test]
    fn renders_hold_and_next_labels() {
        let player = player_with(
            board_with(Piece::T),
            Piece::L,
            Some(Piece::I),
            vec![Piece::O, Piece::S, Piece::Z, Piece::J],
        );
        let buffer = render_buffer(PLAYER_PANEL_WIDTH, PLAYER_PANEL_HEIGHT, |frame| {
            render_player(frame, frame.area(), &player, "first");
        });
        let text = buffer_text(&buffer);
        assert!(text.contains("HOLD"), "{text}");
        assert!(text.contains("NEXT"), "{text}");
        assert!(text.contains("CURRENT"), "{text}");
        assert!(text.contains("first"), "{text}");
        assert!(text.contains("atk"), "{text}");
        assert!(text.contains("12"), "{text}");
        assert!(text.contains("STATS"), "{text}");
    }

    #[test]
    fn mini_pieces_use_two_wide_cells_without_piece_name_labels() {
        let player = player_with(
            Board::new(),
            Piece::L,
            Some(Piece::I),
            vec![Piece::O, Piece::T, Piece::Z],
        );
        let buffer = render_buffer(PLAYER_PANEL_WIDTH, PLAYER_PANEL_HEIGHT, |frame| {
            render_player(frame, frame.area(), &player, "first");
        });
        let hold_cell = &buffer[(1, 2)];
        let hold_neighbor = &buffer[(2, 2)];
        assert_eq!(hold_cell.symbol(), "█");
        assert_eq!(hold_neighbor.symbol(), "█");
        assert_eq!(hold_cell.fg, theme::piece_color(Piece::I.code()));
        assert_eq!(hold_neighbor.fg, theme::piece_color(Piece::I.code()));
        for y in 2..5 {
            for x in 1..10 {
                assert!(matches!(buffer[(x, y)].symbol(), " " | "█"));
            }
        }
        for y in 6..8 {
            for x in 1..10 {
                assert!(matches!(buffer[(x, y)].symbol(), " " | "█"));
            }
        }
        let next_x = 1 + HOLD_WIDTH + 1 + GRID_WIDTH + 1;
        for y in 2..1 + PLAYER_PANEL_HEIGHT - 2 {
            for x in next_x..next_x + NEXT_WIDTH {
                assert!(
                    matches!(buffer[(x, y)].symbol(), " " | "█"),
                    "unexpected {:?} in next column at {x},{y}",
                    buffer[(x, y)].symbol()
                );
            }
        }
    }

    #[test]
    fn mini_pieces_render_top_down_spawn_orientations() {
        let cases = [
            (Piece::T, 3, &[(1, 0), (0, 1), (1, 1), (2, 1)]),
            (Piece::Z, 3, &[(0, 0), (1, 0), (1, 1), (2, 1)]),
            (Piece::S, 3, &[(1, 0), (2, 0), (0, 1), (1, 1)]),
            (Piece::J, 3, &[(0, 0), (0, 1), (1, 1), (2, 1)]),
            (Piece::L, 3, &[(2, 0), (0, 1), (1, 1), (2, 1)]),
            (Piece::O, 2, &[(0, 0), (1, 0), (0, 1), (1, 1)]),
            (Piece::I, 4, &[(0, 0), (1, 0), (2, 0), (3, 0)]),
        ];
        let area = Rect::new(0, 0, 11, 3);
        for (piece, width, cells) in cases {
            let buffer = render_buffer(area.width, area.height, |frame| {
                render_mini_piece(frame.buffer_mut(), area, 0, piece);
            });
            let base_x = (area.width - width * MINI_CELL_WIDTH) / 2;
            for y in 0..area.height {
                for x in 0..area.width {
                    let expected = cells.iter().any(|&(cx, cy)| {
                        y == cy as u16
                            && x >= base_x + cx as u16 * MINI_CELL_WIDTH
                            && x < base_x + (cx as u16 + 1) * MINI_CELL_WIDTH
                    });
                    assert_eq!(
                        buffer[(x, y)].symbol() == "█",
                        expected,
                        "piece {piece:?} at ({x}, {y})"
                    );
                }
            }
        }
    }

    #[test]
    fn every_piece_uses_its_piece_color() {
        let grid_x = 1 + 10;
        let grid_y = 1;
        for piece in Piece::ALL {
            let player = player_with(board_with(piece), piece, None, Vec::new());
            let buffer = render_buffer(PLAYER_PANEL_WIDTH, PLAYER_PANEL_HEIGHT, |frame| {
                render_player(frame, frame.area(), &player, "test");
            });
            let [cx, cy] = board_cells(piece)[0];
            let cell = &buffer[(
                grid_x + 2 * cx as u16,
                grid_y + (VISIBLE_HEIGHT as u16 - 1 - cy as u16),
            )];
            assert_eq!(cell.symbol(), "█");
            assert_eq!(cell.fg, theme::piece_color(piece.code()), "piece {piece:?}");
        }
    }

    #[test]
    fn garbage_cells_use_garbage_color_and_symbol() {
        let mut board = Board::new();
        assert!(board.rise_garbage_line(4));
        let cells = [[2, 2], [3, 2], [4, 2], [2, 3]];
        board.place_cells(Piece::J, &cells).unwrap();
        let player = player_with(board, Piece::J, None, Vec::new());
        let buffer = render_buffer(PLAYER_PANEL_WIDTH, PLAYER_PANEL_HEIGHT, |frame| {
            render_player(frame, frame.area(), &player, "test");
        });
        let grid_x = 1 + 10;
        let grid_y = 1;
        let garbage = &buffer[(grid_x, grid_y + (VISIBLE_HEIGHT as u16 - 1))];
        assert_eq!(garbage.symbol(), "▒");
        assert_eq!(garbage.fg, theme::piece_color(CELL_GARBAGE));
        let piece = &buffer[(grid_x + 4, grid_y + (VISIBLE_HEIGHT as u16 - 4))];
        assert_eq!(piece.symbol(), "█");
        assert_eq!(piece.fg, theme::piece_color(Piece::J.code()));
        let empty = &buffer[(grid_x + 16, grid_y + (VISIBLE_HEIGHT as u16 - 6))];
        assert_eq!(empty.symbol(), " ");
        assert_eq!(empty.bg, theme::CELL_EMPTY_BG);
    }

    #[test]
    fn garbage_bar_fills_from_bottom_with_active_above_pending() {
        let mut player = player_with(Board::new(), Piece::T, None, Vec::new());
        player.garbage = GarbageMeter {
            active: 2,
            pending: 3,
        };
        let buffer = render_buffer(PLAYER_PANEL_WIDTH, PLAYER_PANEL_HEIGHT, |frame| {
            render_player(frame, frame.area(), &player, "garbage");
        });
        let bar_x = 1 + HOLD_WIDTH;
        let bottom = 1 + VISIBLE_HEIGHT as u16 - 1;
        for row in 0..2 {
            let cell = &buffer[(bar_x, bottom - row)];
            assert_eq!(cell.symbol(), "█");
            assert_eq!(cell.fg, theme::GARBAGE_ACTIVE);
        }
        for row in 2..5 {
            let cell = &buffer[(bar_x, bottom - row)];
            assert_eq!(cell.symbol(), "█");
            assert_eq!(cell.fg, theme::GARBAGE_PENDING);
        }
        let above = &buffer[(bar_x, bottom - 5)];
        assert_eq!(above.symbol(), "│");
    }

    #[test]
    fn garbage_bar_clamps_active_and_pending_to_panel_height() {
        let mut player = player_with(Board::new(), Piece::T, None, Vec::new());
        player.garbage = GarbageMeter {
            active: 50,
            pending: 50,
        };
        let buffer = render_buffer(PLAYER_PANEL_WIDTH, PLAYER_PANEL_HEIGHT, |frame| {
            render_player(frame, frame.area(), &player, "garbage");
        });
        let bar_x = 1 + HOLD_WIDTH;
        for y in 1..=VISIBLE_HEIGHT as u16 {
            let cell = &buffer[(bar_x, y)];
            assert_eq!(cell.symbol(), "█");
            assert_eq!(cell.fg, theme::GARBAGE_ACTIVE);
        }
        player.garbage = GarbageMeter {
            active: 0,
            pending: 50,
        };
        let buffer = render_buffer(PLAYER_PANEL_WIDTH, PLAYER_PANEL_HEIGHT, |frame| {
            render_player(frame, frame.area(), &player, "garbage");
        });
        for y in 1..=VISIBLE_HEIGHT as u16 {
            let cell = &buffer[(bar_x, y)];
            assert_eq!(cell.symbol(), "█");
            assert_eq!(cell.fg, theme::GARBAGE_PENDING);
        }
    }

    #[test]
    fn match_renders_both_players_and_header() {
        let snapshot = match_snapshot();
        let buffer = render_buffer(MATCH_WIDTH, MATCH_HEIGHT, |frame| {
            render_match(frame, frame.area(), &snapshot);
        });
        let text = buffer_text(&buffer);
        assert!(text.contains("duel"), "{text}");
        assert!(text.contains("toj"), "{text}");
        assert!(text.contains("turn 7"), "{text}");
        assert_eq!(text.matches("HOLD").count(), 2);
        assert_eq!(text.matches("NEXT").count(), 2);
        assert_eq!(text.matches("first").count(), 1);
        assert_eq!(text.matches("second").count(), 1);
        let has_block = |color: Color| {
            (0..buffer.area.height).any(|y| {
                (0..buffer.area.width)
                    .any(|x| buffer[(x, y)].symbol() == "█" && buffer[(x, y)].fg == color)
            })
        };
        assert!(has_block(theme::piece_color(Piece::T.code())));
        assert!(has_block(theme::piece_color(Piece::I.code())));
    }

    #[test]
    fn empty_board_renders_empty_grid() {
        let player = player_with(Board::new(), Piece::T, None, Vec::new());
        let buffer = render_buffer(PLAYER_PANEL_WIDTH, PLAYER_PANEL_HEIGHT, |frame| {
            render_player(frame, frame.area(), &player, "empty");
        });
        let text = buffer_text(&buffer);
        assert!(text.contains("HOLD"), "{text}");
        assert!(text.contains("NEXT"), "{text}");
        assert!(!text.contains("OVERFLOW"), "{text}");
        let grid_x = 1 + 10;
        let grid_y = 1;
        for y in grid_y..grid_y + VISIBLE_HEIGHT as u16 {
            for x in grid_x..grid_x + 20 {
                let cell = &buffer[(x, y)];
                assert_eq!(cell.symbol(), " ");
                assert_eq!(cell.bg, theme::CELL_EMPTY_BG);
            }
        }
    }

    #[test]
    fn overflow_shows_indicator_above_visible_rows() {
        let mut board = Board::new();
        let cells = [[0, 20], [1, 20], [0, 21], [1, 21]];
        board.place_cells(Piece::O, &cells).unwrap();
        assert_eq!(overflow_cells(&board), 4);
        let player = player_with(board, Piece::O, None, Vec::new());
        let buffer = render_buffer(PLAYER_PANEL_WIDTH, PLAYER_PANEL_HEIGHT, |frame| {
            render_player(frame, frame.area(), &player, "topper");
        });
        let text = buffer_text(&buffer);
        assert!(text.contains("OVERFLOW"), "{text}");
        assert!(text.contains("4"), "{text}");
    }

    #[test]
    fn narrow_match_stacks_both_players() {
        let snapshot = match_snapshot();
        let buffer = render_buffer(60, MATCH_STACKED_HEIGHT, |frame| {
            render_match(frame, frame.area(), &snapshot);
        });
        let text = buffer_text(&buffer);
        assert_eq!(text.matches("HOLD").count(), 2, "{text}");
        assert_eq!(text.matches("NEXT").count(), 2, "{text}");
        let first = row_of(&buffer, "first").unwrap();
        let second = row_of(&buffer, "second").unwrap();
        assert!(first < second);
    }

    #[test]
    fn tiny_areas_render_without_panicking() {
        let snapshot = match_snapshot();
        for (width, height) in [(1, 1), (10, 5), (30, 12)] {
            let _ = render_buffer(width, height, |frame| {
                render_match(frame, frame.area(), &snapshot);
            });
        }
        let player = player_with(Board::new(), Piece::T, None, Vec::new());
        let _ = render_buffer(5, 5, |frame| {
            render_player(frame, frame.area(), &player, "tiny");
        });
    }

    #[test]
    fn board_widget_renders_colored_cells_and_overflow() {
        let mut board = Board::new();
        board
            .place_cells(Piece::S, &[[0, 19], [1, 19], [1, 20], [2, 20]])
            .unwrap();
        let buffer = render_buffer(22, 22, |frame| {
            render_board(frame, frame.area(), &board);
        });
        let text = buffer_text(&buffer);
        assert!(text.contains("OVERFLOW"), "{text}");
        let grid_x = 1;
        let grid_y = 1;
        let top_left = &buffer[(grid_x, grid_y)];
        assert_eq!(top_left.symbol(), "█");
        assert_eq!(top_left.fg, theme::piece_color(Piece::S.code()));
    }
}
