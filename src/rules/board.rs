use crate::rules::piece::{piece_shape_valid, Piece};

pub const BOARD_WIDTH: usize = 10;
pub const BOARD_HEIGHT: usize = 40;
pub const VISIBLE_HEIGHT: usize = 20;
pub type Cell = u8;
pub const CELL_EMPTY: Cell = 0;
pub const CELL_GARBAGE: Cell = 8;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Board {
    cells: [[Cell; BOARD_WIDTH]; BOARD_HEIGHT],
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct PlacementClear {
    pub lines: usize,
    pub cleared_rows: u64,
}

impl Default for Board {
    fn default() -> Self {
        Self::new()
    }
}

impl Board {
    pub const fn new() -> Self {
        Self {
            cells: [[CELL_EMPTY; BOARD_WIDTH]; BOARD_HEIGHT],
        }
    }

    pub fn cell(&self, x: usize, y: usize) -> Cell {
        if x >= BOARD_WIDTH || y >= BOARD_HEIGHT {
            return CELL_EMPTY;
        }
        self.cells[y][x]
    }

    pub fn is_empty(&self) -> bool {
        self.cells
            .iter()
            .all(|row| row.iter().all(|cell| *cell == CELL_EMPTY))
    }

    pub fn highest_y(&self) -> Option<usize> {
        (0..BOARD_HEIGHT)
            .rev()
            .find(|y| self.cells[*y].iter().any(|cell| *cell != CELL_EMPTY))
    }

    pub fn rows(&self) -> [u16; BOARD_HEIGHT] {
        let mut rows = [0u16; BOARD_HEIGHT];
        for (y, row) in self.cells.iter().enumerate() {
            let mut mask = 0u16;
            for (x, cell) in row.iter().enumerate() {
                if *cell != CELL_EMPTY {
                    mask |= 1 << x;
                }
            }
            rows[y] = mask;
        }
        rows
    }

    pub fn from_rows(rows: &[u16; BOARD_HEIGHT]) -> Self {
        let mut board = Self::new();
        for (y, row) in rows.iter().enumerate() {
            for (x, cell) in board.cells[y].iter_mut().enumerate() {
                if row & (1 << x) != 0 {
                    *cell = CELL_GARBAGE;
                }
            }
        }
        board
    }

    pub fn place_cells(&mut self, piece: Piece, cells: &[[i32; 2]]) -> Result<usize, String> {
        self.place_cells_with_clear(piece, cells)
            .map(|clear| clear.lines)
    }

    pub fn place_cells_with_clear(
        &mut self,
        piece: Piece,
        cells: &[[i32; 2]],
    ) -> Result<PlacementClear, String> {
        if cells.len() != 4 {
            return Err(format!("placement needs 4 cells, got {}", cells.len()));
        }
        if !piece_shape_valid(piece, cells) {
            return Err(format!(
                "placement cells do not form piece {}",
                piece.name()
            ));
        }
        for cell in cells {
            let (x, y) = (cell[0], cell[1]);
            if x < 0 || x >= BOARD_WIDTH as i32 || y < 0 {
                return Err(format!("placement cell ({x}, {y}) is outside the board"));
            }
            if y >= BOARD_HEIGHT as i32 {
                continue;
            }
            if self.cells[y as usize][x as usize] != CELL_EMPTY {
                return Err(format!("placement cell ({x}, {y}) is occupied"));
            }
        }
        for cell in cells {
            let (x, y) = (cell[0] as usize, cell[1] as usize);
            if y < BOARD_HEIGHT {
                self.cells[y][x] = piece.code();
            }
        }
        Ok(self.clear_full_lines_with_rows())
    }

    pub fn clear_full_lines(&mut self) -> usize {
        self.clear_full_lines_with_rows().lines
    }

    fn clear_full_lines_with_rows(&mut self) -> PlacementClear {
        let mut write_y = 0;
        let mut cleared = 0;
        let mut cleared_rows = 0u64;
        for read_y in 0..BOARD_HEIGHT {
            if self.cells[read_y].iter().all(|cell| *cell != CELL_EMPTY) {
                cleared += 1;
                cleared_rows |= 1u64 << read_y;
                continue;
            }
            if write_y != read_y {
                self.cells[write_y] = self.cells[read_y];
            }
            write_y += 1;
        }
        self.cells[write_y..].fill([CELL_EMPTY; BOARD_WIDTH]);
        PlacementClear {
            lines: cleared,
            cleared_rows,
        }
    }

    pub fn rise_garbage_line(&mut self, hole: usize) -> bool {
        if hole >= BOARD_WIDTH {
            return false;
        }
        if self.cells[BOARD_HEIGHT - 1]
            .iter()
            .any(|cell| *cell != CELL_EMPTY)
        {
            return false;
        }
        for y in (1..BOARD_HEIGHT).rev() {
            self.cells[y] = self.cells[y - 1];
        }
        self.cells[0] = [CELL_GARBAGE; BOARD_WIDTH];
        self.cells[0][hole] = CELL_EMPTY;
        true
    }

    pub fn rise_garbage_rows(&mut self, lines: usize, hole: usize) -> bool {
        if hole >= BOARD_WIDTH || lines >= BOARD_HEIGHT {
            return false;
        }
        for y in (lines..BOARD_HEIGHT).rev() {
            self.cells[y] = self.cells[y - lines];
        }
        let mut garbage = [CELL_GARBAGE; BOARD_WIDTH];
        garbage[hole] = CELL_EMPTY;
        self.cells[..lines].fill(garbage);
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::rules::piece_cells;

    #[test]
    fn place_and_clear_lines() {
        let mut board = Board::new();
        for row in &mut board.cells[..4] {
            row.fill(Piece::O.code());
            row[9] = CELL_EMPTY;
        }
        let cells = [[9, 0], [9, 1], [9, 2], [9, 3]];
        let cleared = board.place_cells(Piece::I, &cells).unwrap();
        assert_eq!(cleared, 4);
        assert!(board.is_empty());
        assert_eq!(board.highest_y(), None);
    }

    #[test]
    fn placement_rejects_overlap_and_bounds() {
        let mut board = Board::new();
        board.cells[0][0] = Piece::T.code();
        let err = board
            .place_cells(Piece::O, &[[0, 0], [1, 0], [0, 1], [1, 1]])
            .unwrap_err();
        assert!(err.contains("occupied"));
        assert!(board
            .place_cells(Piece::O, &[[9, 0], [10, 0], [9, 1], [10, 1]])
            .is_err());
    }

    #[test]
    fn placement_rejects_invalid_piece_shape() {
        let mut board = Board::new();
        let err = board
            .place_cells(Piece::T, &[[0, 0], [1, 0], [2, 0], [3, 0]])
            .unwrap_err();
        assert!(err.contains("form piece T"), "{err}");
        assert!(board.is_empty());
        let err = board
            .place_cells(Piece::J, &[[0, 0], [1, 0], [2, 0], [2, 1]])
            .unwrap_err();
        assert!(err.contains("form piece J"), "{err}");
        assert!(board.is_empty());
    }

    #[test]
    fn placement_cells_above_row_30_are_placed_and_cells_above_board_are_masked() {
        let mut board = Board::new();
        let cleared = board
            .place_cells(Piece::L, &[[6, 30], [6, 31], [5, 32], [6, 32]])
            .unwrap();
        assert_eq!(cleared, 0);
        assert_eq!(board.cell(6, 30), Piece::L.code());
        assert_eq!(board.cell(6, 31), Piece::L.code());
        assert_eq!(board.cell(5, 32), Piece::L.code());
        assert_eq!(board.cell(6, 32), Piece::L.code());
        assert_eq!(board.highest_y(), Some(32));
        let cleared = board
            .place_cells(Piece::L, &[[6, 38], [6, 39], [5, 40], [6, 40]])
            .unwrap();
        assert_eq!(cleared, 0);
        assert_eq!(board.cell(6, 38), Piece::L.code());
        assert_eq!(board.cell(6, 39), Piece::L.code());
        assert_eq!(board.highest_y(), Some(39));
    }

    #[test]
    fn garbage_rises_and_tops_out() {
        let mut board = Board::new();
        assert!(board.rise_garbage_line(3));
        assert_eq!(board.cell(0, 0), CELL_GARBAGE);
        assert_eq!(board.cell(3, 0), CELL_EMPTY);
        let ready = piece_cells(Piece::T);
        assert_eq!(ready.len(), 4);
        let rows = Board::from_rows(&board.rows()).rows();
        assert_eq!(rows, board.rows());
    }

    #[test]
    fn garbage_multiple_rows_shift_and_validate() {
        let mut board = Board::new();
        board.cells[0][1] = Piece::T.code();
        board.cells[BOARD_HEIGHT - 1][2] = Piece::L.code();
        assert!(!board.rise_garbage_rows(1, 10));
        assert!(!board.rise_garbage_rows(BOARD_HEIGHT, 0));
        assert!(board.rise_garbage_rows(0, 4));
        assert_eq!(board.cell(1, 0), Piece::T.code());
        assert_eq!(board.cell(2, BOARD_HEIGHT - 1), Piece::L.code());
        assert!(board.rise_garbage_rows(2, 4));
        assert_eq!(board.cell(4, 0), CELL_EMPTY);
        assert_eq!(board.cell(0, 0), CELL_GARBAGE);
        assert_eq!(board.cell(0, 1), CELL_GARBAGE);
        assert_eq!(board.cell(1, 2), Piece::T.code());
        assert_eq!(board.cell(2, BOARD_HEIGHT - 1), CELL_EMPTY);
        let expected_garbage = ((1u16 << BOARD_WIDTH) - 1) & !(1u16 << 4);
        let rows = board.rows();
        assert_eq!(rows[0], expected_garbage);
        assert_eq!(rows[1], expected_garbage);
        assert_eq!(rows[2], 1u16 << 1);
        assert_eq!(rows[3..], [0u16; BOARD_HEIGHT - 3]);
        let mut board = Board::from_rows(&rows);
        assert!(board.rise_garbage_rows(2, 4));
        let rows = board.rows();
        for row in rows.iter().take(4) {
            assert_eq!(*row, expected_garbage);
        }
        assert_eq!(rows[4], 1u16 << 1);
        assert_eq!(rows[5..], [0u16; BOARD_HEIGHT - 5]);
    }
}
