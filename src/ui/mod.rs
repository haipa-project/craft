pub mod board;
pub mod config;
pub mod dashboard;
pub mod operation;
pub mod runner;
pub mod theme;

pub use board::{
    match_panel_height, overflow_cells, render_board, render_match, render_player, BoardWidget,
    MatchPanel, PlayerPanel, MATCH_HEIGHT, MATCH_STACKED_HEIGHT, MATCH_WIDTH, PLAYER_PANEL_HEIGHT,
    PLAYER_PANEL_WIDTH,
};
pub use config::{
    config_dir, config_path, load_config, load_config_from, parse_f64, parse_optional_u64,
    parse_optional_usize, parse_seeds, resolve_config_dir, save_config, save_config_to,
    validate_host_port, BoardPrefs, ComparePrefs, ConnectPrefs, LoadedConfig, Page, SharedPrefs,
    TuiConfig, TunePrefs, BOARD_FIELD_IDS, COMPARE_FIELD_IDS, CONFIG_DIR_NAME, CONFIG_FILE_NAME,
    CONFIG_VERSION, CONNECT_FIELD_IDS, DEFAULT_ANCHORS, DEFAULT_COMPARE_GAMES, DEFAULT_LISTEN,
    DEFAULT_MATCHES_PER_ANCHOR, DEFAULT_MAX_MATCHES_PER_ANCHOR, DEFAULT_POSITION_START,
    DEFAULT_PROMOTE_CAP, DEFAULT_STATE_FILE, SHARED_FIELD_IDS, TUNE_FIELD_IDS,
};
pub use operation::{
    render_operation, LogRing, OperationPane, OperationState, DEFAULT_LOG_CAPACITY,
};
pub use runner::run_operation_tui;
pub use theme::{
    accent_style, border_style, cell_style, cell_symbol, error_style, muted_style, piece_color,
    piece_text_style, state_label, state_style, success_style, text_style, title_style,
    warning_style, ACCENT, BACKGROUND, BORDER, CELL_EMPTY_BG, ERROR, MUTED, PANEL, SUCCESS, TEXT,
    WARNING,
};
