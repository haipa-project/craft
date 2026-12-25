use serde::{Deserialize, Serialize};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "UPPERCASE")]
pub enum Piece {
    T,
    Z,
    S,
    J,
    L,
    O,
    I,
}

impl Piece {
    pub const ALL: [Piece; 7] = [
        Piece::T,
        Piece::Z,
        Piece::S,
        Piece::J,
        Piece::L,
        Piece::O,
        Piece::I,
    ];

    pub const fn code(self) -> u8 {
        match self {
            Piece::T => 1,
            Piece::Z => 2,
            Piece::S => 3,
            Piece::J => 4,
            Piece::L => 5,
            Piece::O => 6,
            Piece::I => 7,
        }
    }

    pub fn from_code(code: u8) -> Option<Piece> {
        Piece::ALL.into_iter().find(|piece| piece.code() == code)
    }

    pub const fn name(self) -> char {
        match self {
            Piece::T => 'T',
            Piece::Z => 'Z',
            Piece::S => 'S',
            Piece::J => 'J',
            Piece::L => 'L',
            Piece::O => 'O',
            Piece::I => 'I',
        }
    }

    pub fn from_name(name: &str) -> Option<Piece> {
        match name {
            "T" => Some(Piece::T),
            "Z" => Some(Piece::Z),
            "S" => Some(Piece::S),
            "J" => Some(Piece::J),
            "L" => Some(Piece::L),
            "O" => Some(Piece::O),
            "I" => Some(Piece::I),
            _ => None,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Spin {
    None,
    Mini,
    Full,
}

impl Spin {
    pub const fn as_str(self) -> &'static str {
        match self {
            Spin::None => "none",
            Spin::Mini => "mini",
            Spin::Full => "full",
        }
    }
}

const T_CELLS: [(u8, u8); 4] = [(1, 0), (0, 1), (1, 1), (2, 1)];
const Z_CELLS: [(u8, u8); 4] = [(0, 0), (1, 0), (1, 1), (2, 1)];
const S_CELLS: [(u8, u8); 4] = [(1, 0), (2, 0), (0, 1), (1, 1)];
const J_CELLS: [(u8, u8); 4] = [(0, 0), (0, 1), (1, 1), (2, 1)];
const L_CELLS: [(u8, u8); 4] = [(2, 0), (0, 1), (1, 1), (2, 1)];
const O_CELLS: [(u8, u8); 4] = [(0, 0), (1, 0), (0, 1), (1, 1)];
const I_CELLS: [(u8, u8); 4] = [(0, 0), (1, 0), (2, 0), (3, 0)];

pub fn piece_cells(piece: Piece) -> &'static [(u8, u8)] {
    match piece {
        Piece::T => &T_CELLS,
        Piece::Z => &Z_CELLS,
        Piece::S => &S_CELLS,
        Piece::J => &J_CELLS,
        Piece::L => &L_CELLS,
        Piece::O => &O_CELLS,
        Piece::I => &I_CELLS,
    }
}

pub fn spawn_cells(piece: Piece) -> [(i32, i32); 4] {
    let cells = piece_cells(piece);
    let height = cells.iter().map(|&(_, y)| y).max().unwrap_or(0) + 1;
    let mut result = [(0, 0); 4];
    for (index, &(x, y)) in cells.iter().enumerate() {
        result[index] = (i32::from(x), i32::from(height - 1 - y));
    }
    result
}

pub fn spawn_x(piece: Piece, board_width: usize) -> i32 {
    let width = piece_cells(piece)
        .iter()
        .map(|cell| cell.0)
        .max()
        .unwrap_or(0) as usize
        + 1;
    (board_width.saturating_sub(width) / 2) as i32
}

fn normalize_shape(mut cells: [(i64, i64); 4]) -> [(i64, i64); 4] {
    let min_x = cells.iter().map(|cell| cell.0).min().unwrap_or(0);
    let min_y = cells.iter().map(|cell| cell.1).min().unwrap_or(0);
    for cell in &mut cells {
        cell.0 -= min_x;
        cell.1 -= min_y;
    }
    cells.sort_unstable();
    cells
}

pub fn piece_shape_valid(piece: Piece, cells: &[[i32; 2]]) -> bool {
    if cells.len() != 4 {
        return false;
    }
    let mut target = [(0i64, 0i64); 4];
    for (index, cell) in cells.iter().enumerate() {
        target[index] = (i64::from(cell[0]), -i64::from(cell[1]));
    }
    let target = normalize_shape(target);
    let mut rotated = [(0i64, 0i64); 4];
    for (index, &(x, y)) in piece_cells(piece).iter().enumerate() {
        rotated[index] = (i64::from(x), i64::from(y));
    }
    for _ in 0..4 {
        if normalize_shape(rotated) == target {
            return true;
        }
        for cell in &mut rotated {
            *cell = (-cell.1, cell.0);
        }
    }
    false
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn shape_validation_accepts_every_piece_rotation() {
        let cases = [
            (Piece::T, [[0, 0], [1, 0], [2, 0], [1, 1]]),
            (Piece::Z, [[0, 1], [1, 1], [1, 0], [2, 0]]),
            (Piece::S, [[2, 1], [1, 1], [1, 0], [0, 0]]),
            (Piece::J, [[0, 1], [0, 0], [1, 0], [2, 0]]),
            (Piece::L, [[0, 0], [1, 0], [2, 0], [2, 1]]),
            (Piece::O, [[0, 0], [1, 0], [0, 1], [1, 1]]),
            (Piece::I, [[0, 0], [1, 0], [2, 0], [3, 0]]),
        ];
        for (piece, mut cells) in cases {
            for _ in 0..4 {
                assert!(piece_shape_valid(piece, &cells), "{piece:?} {cells:?}");
                for other in Piece::ALL {
                    if other != piece {
                        assert!(
                            !piece_shape_valid(other, &cells),
                            "{other:?} accepted {piece:?} cells {cells:?}"
                        );
                    }
                }
                cells = cells.map(|[x, y]| [-y, x]);
            }
        }
    }

    #[test]
    fn spawn_x_centers_spawn_shapes() {
        for piece in [Piece::T, Piece::Z, Piece::S, Piece::J, Piece::L, Piece::I] {
            assert_eq!(spawn_x(piece, 10), 3, "{piece:?}");
        }
        assert_eq!(spawn_x(Piece::O, 10), 4);
    }

    #[test]
    fn spawn_cells_use_upright_board_orientation() {
        let mut t = spawn_cells(Piece::T);
        t.sort_unstable();
        assert_eq!(t, [(0, 0), (1, 0), (1, 1), (2, 0)]);
        let mut s = spawn_cells(Piece::S);
        s.sort_unstable();
        assert_eq!(s, [(0, 0), (1, 0), (1, 1), (2, 1)]);
        let mut z = spawn_cells(Piece::Z);
        z.sort_unstable();
        assert_eq!(z, [(0, 1), (1, 0), (1, 1), (2, 0)]);
        let mut j = spawn_cells(Piece::J);
        j.sort_unstable();
        assert_eq!(j, [(0, 0), (0, 1), (1, 0), (2, 0)]);
        let mut l = spawn_cells(Piece::L);
        l.sort_unstable();
        assert_eq!(l, [(0, 0), (1, 0), (2, 0), (2, 1)]);
        let mut o = spawn_cells(Piece::O);
        o.sort_unstable();
        assert_eq!(o, [(0, 0), (0, 1), (1, 0), (1, 1)]);
        let mut i = spawn_cells(Piece::I);
        i.sort_unstable();
        assert_eq!(i, [(0, 0), (1, 0), (2, 0), (3, 0)]);
    }

    #[test]
    fn shape_validation_rejects_malformed_cells() {
        assert!(!piece_shape_valid(
            Piece::T,
            &[[0, 0], [1, 0], [2, 0], [3, 0]]
        ));
        assert!(!piece_shape_valid(
            Piece::O,
            &[[0, 0], [1, 0], [1, 0], [0, 1]]
        ));
        assert!(!piece_shape_valid(Piece::T, &[[0, 0], [1, 0], [2, 0]]));
        assert!(!piece_shape_valid(
            Piece::L,
            &[[0, 0], [1, 0], [1, 1], [2, 2]]
        ));
    }
}
