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

const T_CELLS: [(u8, u8); 4] = [(0, 0), (1, 0), (2, 0), (1, 1)];
const Z_CELLS: [(u8, u8); 4] = [(1, 0), (2, 0), (0, 1), (1, 1)];
const S_CELLS: [(u8, u8); 4] = [(0, 0), (1, 0), (1, 1), (2, 1)];
const J_CELLS: [(u8, u8); 4] = [(0, 0), (1, 0), (2, 0), (0, 1)];
const L_CELLS: [(u8, u8); 4] = [(0, 0), (1, 0), (2, 0), (2, 1)];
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
