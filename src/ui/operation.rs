use std::collections::VecDeque;
use std::sync::Arc;
use std::time::{Duration, Instant};

use ratatui::buffer::Buffer;
use ratatui::layout::Rect;
use ratatui::style::{Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, Paragraph};
use ratatui::Frame;

use crate::live::MatchSnapshot;
use crate::progress::{BoardControl, Snapshot, Table};
use crate::ui::board::{match_panel_height, render_match, MATCH_HEIGHT, MATCH_WIDTH};
use crate::ui::config::BoardPrefs;
use crate::ui::theme;

pub const DEFAULT_LOG_CAPACITY: usize = 500;
const MIN_CONTENT_BESIDE_BOARD: u16 = 36;
const MIN_BOARD_WIDTH: u16 = 22;

#[derive(Clone, Debug)]
pub struct LogRing {
    lines: VecDeque<String>,
    capacity: usize,
}

impl LogRing {
    pub fn new(capacity: usize) -> Self {
        Self {
            lines: VecDeque::new(),
            capacity: capacity.max(1),
        }
    }

    pub fn push(&mut self, line: impl Into<String>) {
        if self.lines.len() == self.capacity {
            self.lines.pop_front();
        }
        self.lines.push_back(line.into());
    }

    pub fn len(&self) -> usize {
        self.lines.len()
    }

    pub fn is_empty(&self) -> bool {
        self.lines.is_empty()
    }

    pub fn capacity(&self) -> usize {
        self.capacity
    }

    pub fn clear(&mut self) {
        self.lines.clear();
    }

    pub fn last(&self) -> Option<&str> {
        self.lines.back().map(String::as_str)
    }

    pub fn iter(&self) -> impl DoubleEndedIterator<Item = &str> + '_ {
        self.lines.iter().map(String::as_str)
    }
}

impl Default for LogRing {
    fn default() -> Self {
        Self::new(DEFAULT_LOG_CAPACITY)
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum OperationPane {
    #[default]
    Tables,
    Logs,
}

#[derive(Clone, Debug)]
pub struct OperationState {
    title: String,
    snapshot: Snapshot,
    logs: LogRing,
    board: Option<MatchSnapshot>,
    featured_match: Option<u64>,
    show_board: bool,
    active_pane: OperationPane,
    board_control: Arc<BoardControl>,
    board_sync: bool,
    pending_board: VecDeque<MatchSnapshot>,
    frame_presented_board: bool,
    frame_board_turn: Option<(u64, u64)>,
    last_board_turn: Option<(u64, u64)>,
    last_board_turn_render: Option<Instant>,
}

impl OperationState {
    pub fn new(title: impl Into<String>) -> Self {
        Self {
            title: title.into(),
            snapshot: Snapshot::default(),
            logs: LogRing::default(),
            board: None,
            featured_match: None,
            show_board: true,
            active_pane: OperationPane::Tables,
            board_control: Arc::new(BoardControl::default()),
            board_sync: false,
            pending_board: VecDeque::new(),
            frame_presented_board: false,
            frame_board_turn: None,
            last_board_turn: None,
            last_board_turn_render: None,
        }
    }

    pub fn with_log_capacity(mut self, capacity: usize) -> Self {
        self.logs = LogRing::new(capacity);
        self
    }

    pub fn with_board_control(mut self, board_control: Arc<BoardControl>) -> Self {
        self.board_control = board_control;
        self
    }

    pub fn board_control(&self) -> &Arc<BoardControl> {
        &self.board_control
    }

    pub fn apply_board_prefs(&mut self, prefs: &BoardPrefs) {
        self.show_board = prefs.visible;
        self.board_sync = prefs.sync;
        self.board_control.set_rate_tenths(prefs.rate_tenths());
        self.apply_effective_board_sync();
    }

    pub fn board_prefs(&self) -> BoardPrefs {
        BoardPrefs {
            visible: self.show_board,
            sync: self.board_sync,
            rate: self.board_control.rate_per_second(),
        }
    }

    fn apply_effective_board_sync(&mut self) {
        let effective = self.board_sync && self.show_board;
        let was_active = self.board_control.sync_enabled();
        self.board_control.set_sync(effective);
        if was_active && !effective {
            self.flush_pending_board();
        }
    }

    pub fn board_sync_enabled(&self) -> bool {
        self.board_sync
    }

    pub fn board_sync_active(&self) -> bool {
        self.board_control.sync_enabled()
    }

    pub fn board_rate_per_second(&self) -> f64 {
        self.board_control.rate_per_second()
    }

    pub fn board_interval(&self) -> Duration {
        self.board_control.interval()
    }

    pub fn has_pending_board_frames(&self) -> bool {
        !self.pending_board.is_empty()
    }

    pub fn toggle_board_sync(&mut self) {
        self.board_sync = !self.board_sync;
        self.apply_effective_board_sync();
    }

    pub fn board_frame_delay(&self) -> Option<Duration> {
        let next = self.pending_board.front()?;
        if !self.board_control.sync_enabled() {
            return Some(Duration::ZERO);
        }
        let identity = (next.match_key, next.turn);
        if self.last_board_turn == Some(identity) {
            return Some(Duration::ZERO);
        }
        let Some(last) = self.last_board_turn_render else {
            return Some(Duration::ZERO);
        };
        let interval = self.board_control.interval();
        Some(interval.saturating_sub(last.elapsed()))
    }

    pub fn adjust_board_rate(&mut self, forward: bool) {
        self.board_control.adjust_rate(forward);
    }

    pub fn title(&self) -> &str {
        &self.title
    }

    pub fn snapshot(&self) -> &Snapshot {
        &self.snapshot
    }

    pub fn logs(&self) -> &LogRing {
        &self.logs
    }

    pub fn board(&self) -> Option<&MatchSnapshot> {
        self.board.as_ref()
    }

    pub fn board_enabled(&self) -> bool {
        self.show_board
    }

    pub fn active_pane(&self) -> OperationPane {
        self.active_pane
    }

    pub fn apply_snapshot(&mut self, snapshot: Snapshot) {
        self.snapshot = snapshot;
    }

    pub fn apply_log(&mut self, line: &str) {
        self.logs.push(line);
    }

    pub fn apply_board(&mut self, snapshot: MatchSnapshot) {
        if self.board_control.sync_enabled() {
            self.pending_board.push_back(snapshot);
        } else {
            self.apply_board_now(snapshot);
        }
    }

    fn apply_board_now(&mut self, snapshot: MatchSnapshot) {
        if let Some(featured) = self.featured_match {
            if featured != snapshot.match_key {
                return;
            }
        } else {
            self.featured_match = Some(snapshot.match_key);
        }
        if snapshot.finished {
            self.featured_match = None;
        }
        self.board = Some(snapshot);
    }

    fn flush_pending_board(&mut self) {
        while let Some(snapshot) = self.pending_board.pop_front() {
            self.apply_board_now(snapshot);
        }
        self.frame_presented_board = false;
        self.frame_board_turn = None;
        self.last_board_turn = None;
        self.last_board_turn_render = None;
    }

    pub fn prepare_frame(&mut self) -> bool {
        if !self.board_control.sync_enabled() {
            if !self.pending_board.is_empty() {
                self.flush_pending_board();
            }
            return false;
        }
        let Some(delay) = self.board_frame_delay() else {
            return false;
        };
        if !delay.is_zero() {
            return false;
        }
        let Some(snapshot) = self.pending_board.pop_front() else {
            return false;
        };
        let identity = (snapshot.match_key, snapshot.turn);
        self.apply_board_now(snapshot);
        self.frame_presented_board = true;
        self.frame_board_turn = Some(identity);
        true
    }

    pub fn finish_frame(&mut self) {
        if self.frame_presented_board {
            self.frame_presented_board = false;
            if let Some(identity) = self.frame_board_turn.take() {
                if self.last_board_turn != Some(identity) {
                    self.last_board_turn = Some(identity);
                    self.last_board_turn_render = Some(Instant::now());
                }
            }
            self.board_control.mark_rendered();
        }
    }

    pub fn clear_board(&mut self) {
        self.board = None;
        self.featured_match = None;
        self.pending_board.clear();
        self.frame_presented_board = false;
        self.frame_board_turn = None;
        self.last_board_turn = None;
        self.last_board_turn_render = None;
    }

    pub fn toggle_board(&mut self) {
        self.show_board = !self.show_board;
        self.apply_effective_board_sync();
    }

    pub fn toggle_pane(&mut self) {
        self.active_pane = match self.active_pane {
            OperationPane::Tables => OperationPane::Logs,
            OperationPane::Logs => OperationPane::Tables,
        };
    }

    pub fn is_finished(&self) -> bool {
        matches!(self.snapshot.state.as_str(), "done" | "error")
    }
}

pub fn render_operation(frame: &mut Frame, area: Rect, state: &OperationState) {
    let area = area.intersection(frame.area());
    if area.width == 0 || area.height == 0 {
        return;
    }
    let lines = wrap_status_lines(status_lines(state, area.width), area.width);
    let natural = lines.len().max(1) as u16;
    let compact_lines = wrap_status_lines(compact_status_lines(state, area.width), area.width);
    let compact_natural = compact_lines.len().max(1) as u16;
    let board_snapshot = state.board();
    let board_height = match_panel_height(area.width);
    let board_candidate =
        board_snapshot.is_some() && area.width >= MIN_BOARD_WIDTH && area.height > board_height;
    let mut status_height = natural.min(area.height);
    let mut compact_status = false;
    let mut footer_height = 0u16;
    let mut show_board = false;
    let mut can_show_board = false;
    if board_candidate {
        let fits = |status_h: u16, footer_h: u16| {
            area.height
                .saturating_sub(status_h)
                .saturating_sub(footer_h)
                >= board_height
        };
        can_show_board =
            fits(natural, 1) || (compact_natural < natural && fits(compact_natural, 1));
        if state.show_board {
            if fits(natural, 1) {
                footer_height = 1;
                show_board = true;
            } else if compact_natural < natural && fits(compact_natural, 1) {
                status_height = compact_natural;
                compact_status = true;
                footer_height = 1;
                show_board = true;
            }
        }
    }
    if !show_board {
        status_height = natural.min(area.height);
        footer_height = if area.height >= 3 && area.height > status_height {
            1
        } else {
            0
        };
    }
    if status_height == 0 && area.height > 0 {
        status_height = 1;
    }
    let status_rect = Rect::new(area.x, area.y, area.width, status_height);
    let rendered_status = if compact_status { compact_lines } else { lines };
    frame.render_widget(Paragraph::new(rendered_status), status_rect);
    let body = Rect::new(
        area.x,
        area.y + status_height,
        area.width,
        area.height.saturating_sub(status_height + footer_height),
    );
    let mut tabbed = false;
    if show_board {
        if let Some(snapshot) = board_snapshot {
            let side_by_side = body.width >= MATCH_WIDTH + 1 + MIN_CONTENT_BESIDE_BOARD
                && body.height >= MATCH_HEIGHT;
            if side_by_side {
                let board_rect = Rect::new(
                    body.x + body.width - MATCH_WIDTH,
                    body.y,
                    MATCH_WIDTH,
                    MATCH_HEIGHT,
                );
                let content_rect =
                    Rect::new(body.x, body.y, body.width - MATCH_WIDTH - 1, body.height);
                render_match(frame, board_rect, snapshot);
                tabbed = render_content(frame, content_rect, state);
            } else {
                let board_width = body.width.min(MATCH_WIDTH);
                let board_x = body.x + (body.width - board_width) / 2;
                let board_rect =
                    Rect::new(board_x, body.y, board_width, board_height.min(body.height));
                render_match(frame, board_rect, snapshot);
                if body.height > board_height {
                    let content_rect = Rect::new(
                        body.x,
                        body.y + board_height,
                        body.width,
                        body.height - board_height,
                    );
                    tabbed = render_content(frame, content_rect, state);
                }
            }
        }
    } else {
        tabbed = render_content(frame, body, state);
    }
    if footer_height > 0 {
        let footer = footer_line(state, tabbed, can_show_board);
        frame.render_widget(
            Paragraph::new(footer),
            Rect::new(area.x, area.y + area.height - footer_height, area.width, 1),
        );
    }
}

fn compact_status_lines(state: &OperationState, width: u16) -> Vec<Line<'static>> {
    let snapshot = &state.snapshot;
    let mut lines = vec![header_line(state, width)];
    if !snapshot.message.is_empty() {
        let style = if snapshot.state == "error" {
            theme::error_style()
        } else {
            theme::muted_style()
        };
        lines.push(Line::from(Span::styled(snapshot.message.clone(), style)));
    }
    lines
}

fn wrap_status_lines(lines: Vec<Line<'static>>, width: u16) -> Vec<Line<'static>> {
    let width = width.max(1) as usize;
    let mut wrapped = Vec::new();
    for line in lines {
        let mut current = Vec::new();
        let mut used = 0usize;
        let mut has_content = false;
        for span in line.spans {
            let style = span.style;
            let mut chunk = String::new();
            for ch in span.content.chars() {
                if used == width {
                    if !chunk.is_empty() {
                        current.push(Span::styled(std::mem::take(&mut chunk), style));
                    }
                    wrapped.push(Line::from(std::mem::take(&mut current)));
                    used = 0;
                }
                chunk.push(ch);
                used += 1;
                has_content = true;
            }
            if !chunk.is_empty() {
                current.push(Span::styled(chunk, style));
            }
        }
        if !current.is_empty() || !has_content {
            wrapped.push(Line::from(current));
        }
    }
    wrapped
}

fn header_line(state: &OperationState, width: u16) -> Line<'static> {
    let snapshot = &state.snapshot;
    let label = theme::state_label(&snapshot.state);
    let chip = Span::styled(format!("[{label}]"), theme::state_style(&snapshot.state));
    let mut spans = vec![Span::styled(state.title.clone(), theme::title_style())];
    if !snapshot.phase.is_empty() {
        spans.push(Span::styled(
            format!("  {}", snapshot.phase),
            theme::muted_style(),
        ));
    }
    let left_width: usize = spans.iter().map(|span| span.width()).sum();
    let right_width = chip.width();
    let total = width as usize;
    if left_width + right_width < total {
        spans.push(Span::raw(" ".repeat(total - left_width - right_width)));
        spans.push(chip);
    } else {
        spans.push(Span::raw(" ".to_string()));
        spans.push(chip);
    }
    Line::from(spans)
}

fn join_parts(parts: Vec<String>) -> Line<'static> {
    let mut spans = Vec::new();
    for (index, part) in parts.into_iter().enumerate() {
        if index > 0 {
            spans.push(Span::styled("  ·  ".to_string(), theme::muted_style()));
        }
        spans.push(Span::styled(part, theme::text_style()));
    }
    Line::from(spans)
}

fn progress_bar_line(snapshot: &Snapshot, width: u16) -> Line<'static> {
    let ratio = if snapshot.total == 0 {
        0.0
    } else {
        (snapshot.done as f64 / snapshot.total as f64).clamp(0.0, 1.0)
    };
    let bar_width = (width as usize).saturating_sub(12).clamp(8, 48);
    let filled = ((ratio * bar_width as f64).round() as usize).min(bar_width);
    let empty = bar_width - filled;
    Line::from(vec![
        Span::styled("[".to_string(), theme::muted_style()),
        Span::styled("█".repeat(filled), theme::accent_style()),
        Span::styled("░".repeat(empty), theme::muted_style()),
        Span::styled("]".to_string(), theme::muted_style()),
        Span::styled(format!(" {:>3.0}%", ratio * 100.0), theme::text_style()),
    ])
}

fn status_lines(state: &OperationState, width: u16) -> Vec<Line<'static>> {
    let snapshot = &state.snapshot;
    let mut lines = vec![header_line(state, width)];
    if !snapshot.message.is_empty() {
        let style = if snapshot.state == "error" {
            theme::error_style()
        } else {
            theme::muted_style()
        };
        lines.push(Line::from(Span::styled(snapshot.message.clone(), style)));
    }
    let mut counters = Vec::new();
    if snapshot.generation > 0 {
        if snapshot.generations > 0 {
            counters.push(format!(
                "generation {}/{}",
                snapshot.generation, snapshot.generations
            ));
        } else {
            counters.push(format!("generation {}", snapshot.generation));
        }
    }
    if snapshot.total > 0 {
        let percent = (snapshot.done as f64 / snapshot.total as f64 * 100.0).round();
        counters.push(format!(
            "matches {}/{} ({percent:.0}%)",
            snapshot.done, snapshot.total
        ));
        counters.push(format!("running {}", snapshot.running));
        counters.push(format!("queued {}", snapshot.queued));
        counters.push(format!(
            "left {}",
            snapshot.total.saturating_sub(snapshot.done)
        ));
    } else {
        counters.push(format!("running {}", snapshot.running));
        counters.push(format!("queued {}", snapshot.queued));
    }
    counters.push(format!("workers {}", snapshot.workers));
    if snapshot.clients > 0 || !snapshot.client_list.is_empty() {
        counters.push(format!("clients {}", snapshot.clients));
    }
    if snapshot.requeued > 0 {
        counters.push(format!("requeued {}", snapshot.requeued));
    }
    if snapshot.shadowed > 0 {
        counters.push(format!("shadowed {}", snapshot.shadowed));
    }
    lines.push(join_parts(counters));
    if snapshot.total > 0 {
        lines.push(progress_bar_line(snapshot, width));
    }
    let eta = effective_eta_ms(snapshot);
    lines.push(join_parts(vec![
        format!("elapsed {}", format_duration(snapshot.elapsed_ms)),
        format!(
            "eta {}",
            eta.map(format_duration).unwrap_or_else(|| "--".to_string())
        ),
        format!("local pps {:.1}", snapshot.pps),
        format!("global pps {:.1}", snapshot.global_pps),
    ]));
    if !snapshot.metrics.is_empty() {
        let mut spans = Vec::new();
        for (index, metric) in snapshot.metrics.iter().enumerate() {
            if index > 0 {
                spans.push(Span::raw("    ".to_string()));
            }
            spans.push(Span::styled(
                format!("{}: ", metric.label),
                theme::muted_style(),
            ));
            spans.push(Span::styled(metric.value.clone(), theme::text_style()));
        }
        lines.push(Line::from(spans));
    }
    lines
}

fn effective_eta_ms(snapshot: &Snapshot) -> Option<u64> {
    if snapshot.eta_ms > 0 {
        return Some(snapshot.eta_ms);
    }
    if snapshot.total > snapshot.done && snapshot.done > 0 && snapshot.elapsed_ms > 0 {
        let remaining = snapshot.total - snapshot.done;
        let per_item = snapshot.elapsed_ms as f64 / snapshot.done as f64;
        return Some((per_item * remaining as f64).round() as u64);
    }
    None
}

fn format_duration(ms: u64) -> String {
    let seconds = ms / 1000;
    if seconds < 60 {
        format!("{seconds}s")
    } else if seconds < 3600 {
        format!("{}m{:02}s", seconds / 60, seconds % 60)
    } else {
        format!("{}h{:02}m", seconds / 3600, (seconds % 3600) / 60)
    }
}

fn footer_line(state: &OperationState, show_tab_hint: bool, can_show_board: bool) -> Line<'static> {
    let quit = if state.is_finished() {
        "enter/esc/q close"
    } else {
        "esc/q stop"
    };
    let mut parts = vec![quit.to_string()];
    if can_show_board && state.board().is_some() {
        let visibility = if state.show_board {
            "b hide board"
        } else {
            "b show board"
        };
        let sync = if !state.board_sync_enabled() {
            "off"
        } else if state.show_board {
            "on"
        } else {
            "on (paused)"
        };
        parts.push(format!(
            "{visibility}  ·  s sync {sync}  ·  left/right rate {:.1}/s",
            state.board_rate_per_second()
        ));
    }
    if show_tab_hint {
        parts.push("tab pane".to_string());
    }
    Line::from(Span::styled(parts.join("  ·  "), theme::muted_style()))
}

fn render_content(frame: &mut Frame, area: Rect, state: &OperationState) -> bool {
    if area.width == 0 || area.height == 0 {
        return false;
    }
    let snapshot = &state.snapshot;
    let has_tables = snapshot.table.is_some() || snapshot.anchors.is_some();
    if !has_tables {
        render_logs_pane(frame, area, &state.logs);
        return false;
    }
    if area.width >= 100 && area.height >= 4 {
        let tables_width = ((area.width as u32 * 62) / 100) as u16;
        let logs_width = area.width.saturating_sub(tables_width + 1);
        if logs_width >= 24 {
            let tables_rect = Rect::new(area.x, area.y, tables_width, area.height);
            let logs_rect = Rect::new(area.x + tables_width + 1, area.y, logs_width, area.height);
            render_tables(frame, tables_rect, snapshot);
            render_logs_pane(frame, logs_rect, &state.logs);
            return false;
        }
    }
    let min_tables = 5u16;
    let min_logs = 4u16;
    if area.height >= min_tables + min_logs {
        let needed = tables_needed_height(snapshot, area.width);
        let max_tables = area.height - min_logs;
        let tables_height = needed.clamp(min_tables, max_tables);
        let tables_rect = Rect::new(area.x, area.y, area.width, tables_height);
        let logs_rect = Rect::new(
            area.x,
            area.y + tables_height,
            area.width,
            area.height - tables_height,
        );
        render_tables(frame, tables_rect, snapshot);
        render_logs_pane(frame, logs_rect, &state.logs);
        return false;
    }
    render_tab_bar(
        frame,
        Rect::new(area.x, area.y, area.width, 1),
        state,
        has_tables,
    );
    if area.height > 1 {
        let content = Rect::new(area.x, area.y + 1, area.width, area.height - 1);
        let show_tables = has_tables && state.active_pane == OperationPane::Tables;
        if show_tables {
            render_tables(frame, content, snapshot);
        } else {
            render_logs_pane(frame, content, &state.logs);
        }
    }
    true
}

fn tables_needed_height(snapshot: &Snapshot, width: u16) -> u16 {
    let candidates = snapshot
        .table
        .as_ref()
        .map(|table| table.rows.len())
        .unwrap_or(0);
    let anchors = snapshot
        .anchors
        .as_ref()
        .map(|table| table.rows.len())
        .unwrap_or(0);
    let both = snapshot.table.is_some() && snapshot.anchors.is_some();
    let rows = if both {
        if width >= 96 {
            candidates.max(anchors)
        } else {
            candidates + anchors
        }
    } else {
        candidates.max(anchors)
    };
    let overhead = if both && width < 96 { 8 } else { 4 };
    rows.saturating_add(overhead).min(u16::MAX as usize) as u16
}

fn render_tables(frame: &mut Frame, area: Rect, snapshot: &Snapshot) {
    if area.width == 0 || area.height == 0 {
        return;
    }
    match (&snapshot.table, &snapshot.anchors) {
        (Some(candidates), Some(anchors)) => {
            if area.width >= 96 && area.height >= 6 {
                let left_width = (area.width - 1) / 2;
                let right_width = area.width - left_width - 1;
                render_table_pane(
                    frame,
                    Rect::new(area.x, area.y, left_width, area.height),
                    "candidates",
                    candidates,
                );
                render_table_pane(
                    frame,
                    Rect::new(area.x + left_width + 1, area.y, right_width, area.height),
                    "anchors",
                    anchors,
                );
            } else {
                let top_height = area.height / 2;
                let bottom_height = area.height - top_height;
                if top_height > 0 {
                    render_table_pane(
                        frame,
                        Rect::new(area.x, area.y, area.width, top_height),
                        "candidates",
                        candidates,
                    );
                }
                if bottom_height > 0 {
                    render_table_pane(
                        frame,
                        Rect::new(area.x, area.y + top_height, area.width, bottom_height),
                        "anchors",
                        anchors,
                    );
                }
            }
        }
        (Some(candidates), None) => render_table_pane(frame, area, "candidates", candidates),
        (None, Some(anchors)) => render_table_pane(frame, area, "anchors", anchors),
        (None, None) => {}
    }
}

fn render_table_pane(frame: &mut Frame, area: Rect, title: &str, table: &Table) {
    if area.width < 2 || area.height < 2 {
        return;
    }
    let block = Block::bordered()
        .border_style(theme::border_style())
        .title(Line::from(Span::styled(
            title.to_string(),
            theme::title_style(),
        )));
    let inner = block.inner(area);
    frame.render_widget(block, area);
    if inner.width == 0 || inner.height == 0 {
        return;
    }
    let buf = frame.buffer_mut();
    if table.columns.is_empty() {
        put(
            buf,
            inner,
            inner.x,
            inner.y,
            "waiting for data",
            theme::muted_style(),
        );
        return;
    }
    let separator = 2usize;
    let mut widths: Vec<usize> = table
        .columns
        .iter()
        .map(|column| char_count(column))
        .collect();
    for row in &table.rows {
        for (index, width) in widths.iter_mut().enumerate() {
            if let Some(cell) = row.get(index) {
                *width = (*width).max(char_count(cell));
            }
        }
    }
    let available = inner.width as usize;
    let mut columns = table.columns.len();
    loop {
        let total: usize =
            widths[..columns].iter().sum::<usize>() + separator * columns.saturating_sub(1);
        if total <= available {
            break;
        }
        if columns <= 1 {
            widths[0] = widths[0].min(available);
            break;
        }
        let mut widest = 0;
        for index in 1..columns {
            if widths[index] > widths[widest] {
                widest = index;
            }
        }
        if widths[widest] > 1 {
            widths[widest] -= 1;
        } else {
            columns -= 1;
        }
    }
    let header_style = Style::new().fg(theme::MUTED).add_modifier(Modifier::BOLD);
    let header = row_text(&table.columns, &widths, columns);
    put(buf, inner, inner.x, inner.y, &header, header_style);
    let table_width =
        widths[..columns].iter().sum::<usize>() + separator * columns.saturating_sub(1);
    let (row_y, available_rows) = if inner.height >= 3 {
        put(
            buf,
            inner,
            inner.x,
            inner.y + 1,
            &"─".repeat(table_width.min(available)),
            theme::border_style(),
        );
        (inner.y + 2, (inner.height - 2) as usize)
    } else {
        (inner.y + 1, inner.height.saturating_sub(1) as usize)
    };
    if available_rows == 0 {
        return;
    }
    if table.rows.is_empty() {
        put(
            buf,
            inner,
            inner.x,
            row_y,
            "no rows yet",
            theme::muted_style(),
        );
        return;
    }
    let show_more = table.rows.len() > available_rows && available_rows >= 2;
    let max_rows = if show_more {
        available_rows - 1
    } else {
        available_rows
    };
    for (index, row) in table.rows.iter().take(max_rows).enumerate() {
        let line = row_text(row, &widths, columns);
        put(
            buf,
            inner,
            inner.x,
            row_y + index as u16,
            &line,
            theme::text_style(),
        );
    }
    if show_more {
        let remaining = table.rows.len() - max_rows;
        put(
            buf,
            inner,
            inner.x,
            row_y + max_rows as u16,
            &format!("… {remaining} more"),
            theme::muted_style(),
        );
    }
}

fn render_logs_pane(frame: &mut Frame, area: Rect, logs: &LogRing) {
    if area.width == 0 || area.height == 0 {
        return;
    }
    if area.width >= 8 && area.height >= 3 {
        let block = Block::bordered()
            .border_style(theme::border_style())
            .title(Line::from(Span::styled(
                "logs".to_string(),
                theme::title_style(),
            )));
        let inner = block.inner(area);
        frame.render_widget(block, area);
        if inner.width == 0 || inner.height == 0 {
            return;
        }
        render_log_lines(frame.buffer_mut(), inner, logs);
    } else {
        render_log_lines(frame.buffer_mut(), area, logs);
    }
}

fn render_log_lines(buf: &mut Buffer, area: Rect, logs: &LogRing) {
    if area.width == 0 || area.height == 0 {
        return;
    }
    if logs.is_empty() {
        put(
            buf,
            area,
            area.x,
            area.y,
            "logs appear here",
            theme::muted_style(),
        );
        return;
    }
    let lines = tail_lines(logs, area.width, area.height);
    for (index, line) in lines.iter().enumerate() {
        put(
            buf,
            area,
            area.x,
            area.y + index as u16,
            line,
            theme::text_style(),
        );
    }
}

fn tail_lines(logs: &LogRing, width: u16, height: u16) -> Vec<String> {
    let width = width.max(1) as usize;
    let height = height as usize;
    if height == 0 {
        return Vec::new();
    }
    let mut tail = VecDeque::new();
    for line in logs.iter().rev() {
        let cleaned = line.trim_end_matches(['\r', '\n']);
        let wrapped = wrap_line(cleaned, width);
        for part in wrapped.into_iter().rev() {
            if tail.len() == height {
                break;
            }
            tail.push_front(part);
        }
        if tail.len() == height {
            break;
        }
    }
    tail.into_iter().collect()
}

fn wrap_line(line: &str, width: usize) -> Vec<String> {
    let mut parts = Vec::new();
    let mut current = String::new();
    let mut count = 0usize;
    for ch in line.chars() {
        if ch.is_control() {
            continue;
        }
        if count == width {
            parts.push(std::mem::take(&mut current));
            count = 0;
        }
        current.push(ch);
        count += 1;
    }
    parts.push(current);
    parts
}

fn render_tab_bar(frame: &mut Frame, area: Rect, state: &OperationState, has_tables: bool) {
    let active = if has_tables {
        state.active_pane
    } else {
        OperationPane::Logs
    };
    let mut spans = Vec::new();
    for (index, (label, pane)) in [
        ("tables", OperationPane::Tables),
        ("logs", OperationPane::Logs),
    ]
    .iter()
    .enumerate()
    {
        if index > 0 {
            spans.push(Span::styled("  ·  ".to_string(), theme::muted_style()));
        }
        let style = if *pane == active {
            theme::accent_style()
        } else {
            theme::muted_style()
        };
        let marker = if *pane == active { "● " } else { "  " };
        spans.push(Span::styled(format!("{marker}{label}"), style));
    }
    spans.push(Span::styled(
        "   tab switches".to_string(),
        theme::muted_style(),
    ));
    frame.render_widget(Paragraph::new(Line::from(spans)), area);
}

fn row_text<S: AsRef<str>>(cells: &[S], widths: &[usize], columns: usize) -> String {
    let mut line = String::new();
    for (index, width) in widths.iter().enumerate().take(columns) {
        if index > 0 {
            line.push_str("  ");
        }
        let cell = cells.get(index).map(|cell| cell.as_ref()).unwrap_or("");
        line.push_str(&format_cell(cell, *width, index > 0));
    }
    line
}

fn format_cell(cell: &str, width: usize, right_align: bool) -> String {
    if width == 0 {
        return String::new();
    }
    let length = char_count(cell);
    let text = if length > width {
        if width == 1 {
            "…".to_string()
        } else {
            let mut truncated: String = cell.chars().take(width - 1).collect();
            truncated.push('…');
            truncated
        }
    } else {
        cell.to_string()
    };
    let padding = width.saturating_sub(char_count(&text));
    if right_align {
        format!("{}{}", " ".repeat(padding), text)
    } else {
        format!("{}{}", text, " ".repeat(padding))
    }
}

fn char_count(text: &str) -> usize {
    text.chars().count()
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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::live::{MatchSnapshot, PlayerSnapshot};
    use crate::platform::Platform;
    use crate::progress::{ClientInfo, Metric};
    use crate::rules::{piece_cells, Board, Piece};
    use ratatui::backend::TestBackend;
    use ratatui::Terminal;
    use std::thread;

    fn render_operation_buffer(width: u16, height: u16, state: &OperationState) -> Buffer {
        let backend = TestBackend::new(width, height);
        let mut terminal = Terminal::new(backend).unwrap();
        terminal
            .draw(|frame| render_operation(frame, frame.area(), state))
            .unwrap();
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

    fn sample_table(kind: &str) -> Table {
        Table {
            columns: vec![
                "candidate".to_string(),
                "win rate".to_string(),
                "app".to_string(),
                "score".to_string(),
            ],
            rows: vec![
                vec![
                    format!("{kind}-beta"),
                    "55.0%".to_string(),
                    "12.3".to_string(),
                    "0.68".to_string(),
                ],
                vec![
                    format!("{kind}-alpha"),
                    "60.0%".to_string(),
                    "11.0".to_string(),
                    "0.66".to_string(),
                ],
            ],
        }
    }

    fn sample_snapshot() -> Snapshot {
        Snapshot {
            mode: "tune".to_string(),
            state: "waiting".to_string(),
            phase: "evaluation".to_string(),
            message: "warming up".to_string(),
            generation: 2,
            generations: 5,
            done: 10,
            total: 20,
            running: 3,
            queued: 4,
            workers: 8,
            clients: 2,
            client_list: vec![ClientInfo {
                address: "10.0.0.2:4321".to_string(),
                workers: 4,
                in_flight: 2,
            }],
            requeued: 1,
            shadowed: 1,
            elapsed_ms: 7000,
            eta_ms: 3000,
            pps: 12.5,
            global_pps: 30.0,
            metrics: vec![
                Metric::new("sigma", "0.3"),
                Metric::new("null ceiling", "0.55"),
            ],
            table: None,
            anchors: None,
        }
    }

    fn sample_board_snapshot() -> MatchSnapshot {
        let mut first_board = Board::new();
        let t_cells: Vec<[i32; 2]> = piece_cells(Piece::T)
            .iter()
            .map(|&(x, y)| [x as i32, y as i32])
            .collect();
        first_board.place_cells(Piece::T, &t_cells).unwrap();
        let mut second_board = Board::new();
        let i_cells: Vec<[i32; 2]> = piece_cells(Piece::I)
            .iter()
            .map(|&(x, y)| [x as i32, y as i32])
            .collect();
        second_board.place_cells(Piece::I, &i_cells).unwrap();
        let first = PlayerSnapshot {
            board: first_board,
            hold: Some(Piece::L),
            next: vec![Piece::O, Piece::S, Piece::Z],
            current: Piece::J,
            combo: 1,
            b2b: 0,
            under_attack: 2,
            garbage: crate::rules::GarbageMeter {
                active: 2,
                pending: 0,
            },
            attack: 10,
            raw_attack: 12,
            clear: 2,
            moves: 25,
            dead: false,
        };
        let second = PlayerSnapshot {
            board: second_board,
            hold: None,
            next: vec![Piece::T],
            current: Piece::O,
            combo: 0,
            b2b: 0,
            under_attack: 0,
            garbage: crate::rules::GarbageMeter::default(),
            attack: 8,
            raw_attack: 8,
            clear: 1,
            moves: 24,
            dead: false,
        };
        MatchSnapshot {
            platform: Platform::Toj,
            label: "exhibition".to_string(),
            match_key: 1,
            turn: 12,
            finished: false,
            first,
            second,
        }
    }

    #[test]
    fn log_ring_drops_oldest_and_preserves_order() {
        let mut ring = LogRing::new(3);
        for index in 0..5 {
            ring.push(format!("line {index}"));
        }
        assert_eq!(ring.len(), 3);
        assert_eq!(ring.capacity(), 3);
        assert_eq!(
            ring.iter().collect::<Vec<_>>(),
            vec!["line 2", "line 3", "line 4"]
        );
        assert_eq!(ring.last(), Some("line 4"));
        let mut single = LogRing::new(1);
        single.push("a");
        single.push("b");
        assert_eq!(single.iter().collect::<Vec<_>>(), vec!["b"]);
        let mut state = OperationState::new("logs").with_log_capacity(2);
        state.apply_log("one");
        state.apply_log("two");
        state.apply_log("three");
        assert_eq!(
            state.logs().iter().collect::<Vec<_>>(),
            vec!["two", "three"]
        );
    }

    #[test]
    fn snapshot_replacement_updates_state_and_rendering() {
        let mut state = OperationState::new("tuner");
        let mut first = Snapshot::new("tune");
        first.state = "running".to_string();
        first.message = "old message".to_string();
        first.table = Some(sample_table("old"));
        state.apply_snapshot(first);
        assert_eq!(state.snapshot().message, "old message");
        let mut second = sample_snapshot();
        second.table = Some(sample_table("new"));
        second.anchors = Some(sample_table("anchor"));
        state.apply_snapshot(second);
        assert_eq!(state.snapshot().mode, "tune");
        assert_eq!(state.snapshot().message, "warming up");
        assert_eq!(state.snapshot().done, 10);
        assert_eq!(
            state.snapshot().table.as_ref().unwrap().rows[0][0],
            "new-beta"
        );
        assert_eq!(
            state.snapshot().anchors.as_ref().unwrap().rows[0][0],
            "anchor-beta"
        );
        let buffer = render_operation_buffer(120, 40, &state);
        let text = buffer_text(&buffer);
        assert!(text.contains("warming up"), "{text}");
        assert!(text.contains("new-beta"), "{text}");
        assert!(!text.contains("old message"), "{text}");
        assert!(!text.contains("old-beta"), "{text}");
    }

    #[test]
    fn status_renders_progress_metrics_and_board_absent() {
        let mut state = OperationState::new("haipa tune");
        let mut snapshot = sample_snapshot();
        snapshot.table = Some(sample_table("cand"));
        snapshot.anchors = Some(sample_table("anch"));
        state.apply_snapshot(snapshot);
        state.apply_log("generation 2 started");
        state.apply_log("candidate evaluated");
        let buffer = render_operation_buffer(200, 30, &state);
        let text = buffer_text(&buffer);
        assert!(text.contains("haipa tune"), "{text}");
        assert!(text.contains("evaluation"), "{text}");
        assert!(text.contains("[waiting]"), "{text}");
        assert!(text.contains("warming up"), "{text}");
        assert!(text.contains("generation 2/5"), "{text}");
        assert!(text.contains("matches 10/20"), "{text}");
        assert!(text.contains("50%"), "{text}");
        assert!(text.contains("running 3"), "{text}");
        assert!(text.contains("queued 4"), "{text}");
        assert!(text.contains("left 10"), "{text}");
        assert!(text.contains("workers 8"), "{text}");
        assert!(text.contains("clients 2"), "{text}");
        assert!(text.contains("requeued 1"), "{text}");
        assert!(text.contains("shadowed 1"), "{text}");
        assert!(text.contains("elapsed 7s"), "{text}");
        assert!(text.contains("eta 3s"), "{text}");
        assert!(text.contains("local pps 12.5"), "{text}");
        assert!(text.contains("global pps 30.0"), "{text}");
        assert!(text.contains("sigma: 0.3"), "{text}");
        assert!(text.contains("null ceiling: 0.55"), "{text}");
        assert!(text.contains('█'), "{text}");
        assert!(!text.contains("HOLD"), "{text}");
        assert!(!text.contains("NEXT"), "{text}");
    }

    #[test]
    fn tables_and_logs_render_together_with_supplied_order() {
        let mut state = OperationState::new("tuner");
        let mut snapshot = sample_snapshot();
        snapshot.table = Some(sample_table("cand"));
        snapshot.anchors = Some(sample_table("anch"));
        snapshot.total = 0;
        snapshot.done = 0;
        state.apply_snapshot(snapshot);
        state.apply_log("starting tuner");
        state.apply_log("generation 1 created");
        let buffer = render_operation_buffer(120, 40, &state);
        let text = buffer_text(&buffer);
        assert!(text.contains("candidates"), "{text}");
        assert!(text.contains("anchors"), "{text}");
        assert!(text.contains("candidate"), "{text}");
        assert!(text.contains("win rate"), "{text}");
        assert!(text.contains("cand-beta"), "{text}");
        assert!(text.contains("cand-alpha"), "{text}");
        assert!(text.contains("anch-beta"), "{text}");
        assert!(text.contains("logs"), "{text}");
        assert!(text.contains("generation 1 created"), "{text}");
        let beta = text.find("cand-beta").unwrap();
        let alpha = text.find("cand-alpha").unwrap();
        assert!(beta < alpha, "table order must match snapshot order");
        assert!(text.contains("generation 1 created"), "{text}");
    }

    #[test]
    fn logs_show_tail_and_wrap_long_lines() {
        let mut state = OperationState::new("logs");
        state.apply_snapshot(Snapshot::new("join"));
        for index in 0..50 {
            state.apply_log(&format!("entry {index}"));
        }
        state.apply_log(&"x".repeat(100));
        let buffer = render_operation_buffer(40, 20, &state);
        let text = buffer_text(&buffer);
        assert!(text.contains("entry 49"), "{text}");
        assert!(!text.contains("entry 0\n"), "{text}");
        assert_eq!(text.matches('x').count(), 100, "{text}");
    }

    #[test]
    fn board_is_present_when_match_snapshot_is_applied() {
        let mut state = OperationState::new("haipa join");
        state.apply_snapshot(Snapshot::new("join"));
        state.apply_log("match started");
        let buffer = render_operation_buffer(140, 45, &state);
        let text_without = buffer_text(&buffer);
        assert!(!text_without.contains("HOLD"), "{text_without}");
        state.apply_board(sample_board_snapshot());
        let buffer = render_operation_buffer(140, 45, &state);
        let text = buffer_text(&buffer);
        assert!(text.contains("HOLD"), "{text}");
        assert_eq!(text.matches("HOLD").count(), 2, "{text}");
        assert_eq!(text.matches("NEXT").count(), 2, "{text}");
        assert!(text.contains("first"), "{text}");
        assert!(text.contains("second"), "{text}");
        assert!(text.contains("exhibition"), "{text}");
        assert!(text.contains("toj"), "{text}");
        assert!(text.contains("turn 12"), "{text}");
        assert!(text.contains("match started"), "{text}");
        state.clear_board();
        let buffer = render_operation_buffer(140, 45, &state);
        assert!(!buffer_text(&buffer).contains("HOLD"));
    }

    #[test]
    fn board_pins_featured_match_until_finished_and_toggles_visibility() {
        let mut state = OperationState::new("tune");
        state.apply_snapshot(sample_snapshot());
        let first = sample_board_snapshot();
        let mut other = first.clone();
        other.match_key = 2;
        other.label = "other match".to_string();
        state.apply_board(first);
        let mut turn2 = other.clone();
        turn2.match_key = 1;
        turn2.label = "exhibition".to_string();
        turn2.turn = 13;
        state.apply_board(turn2);
        assert_eq!(state.board().unwrap().turn, 13);
        state.apply_board(other.clone());
        assert_eq!(state.board().unwrap().turn, 13);
        let text = buffer_text(&render_operation_buffer(140, 45, &state));
        assert!(text.contains("HOLD"), "{text}");
        assert!(text.contains("b hide board"), "{text}");
        state.toggle_board();
        assert!(!state.board_enabled());
        let text = buffer_text(&render_operation_buffer(140, 45, &state));
        assert!(!text.contains("HOLD"), "{text}");
        assert!(text.contains("b show board"), "{text}");
        state.toggle_board();
        assert!(state.board_enabled());
        let mut finished = state.board().unwrap().clone();
        finished.turn = 14;
        finished.finished = true;
        state.apply_board(finished);
        let mut other_turn = other;
        other_turn.turn = 1;
        state.apply_board(other_turn);
        assert_eq!(state.board().unwrap().match_key, 2);
        assert_eq!(state.board().unwrap().turn, 1);
    }

    #[test]
    fn narrow_terminal_uses_tabs_and_toggles_panes() {
        let mut state = OperationState::new("narrow");
        let mut snapshot = sample_snapshot();
        snapshot.table = Some(sample_table("cand"));
        state.apply_snapshot(snapshot);
        state.apply_log("unique-log-line");
        let buffer = render_operation_buffer(50, 16, &state);
        let text = buffer_text(&buffer);
        assert!(text.contains("tables"), "{text}");
        assert!(text.contains("logs"), "{text}");
        assert!(text.contains("cand-beta"), "{text}");
        assert!(!text.contains("unique-log-line"), "{text}");
        state.toggle_pane();
        let buffer = render_operation_buffer(50, 16, &state);
        let text = buffer_text(&buffer);
        assert!(text.contains("unique-log-line"), "{text}");
        state.toggle_pane();
        assert_eq!(state.active_pane(), OperationPane::Tables);
    }

    #[test]
    fn tiny_terminals_do_not_panic() {
        let mut state = OperationState::new("tiny");
        let mut snapshot = sample_snapshot();
        snapshot.table = Some(sample_table("cand"));
        snapshot.anchors = Some(sample_table("anch"));
        state.apply_snapshot(snapshot);
        state.apply_board(sample_board_snapshot());
        state.apply_log("hello");
        for (width, height) in [(1, 1), (10, 4), (30, 8), (60, 20), (80, 24)] {
            let _ = render_operation_buffer(width, height, &state);
        }
    }

    #[test]
    fn finished_state_renders_close_hint() {
        let mut state = OperationState::new("done");
        let mut snapshot = Snapshot::new("tune");
        snapshot.state = "done".to_string();
        state.apply_snapshot(snapshot);
        assert!(state.is_finished());
        let buffer = render_operation_buffer(60, 10, &state);
        assert!(buffer_text(&buffer).contains("enter/esc/q close"));
    }

    #[test]
    fn compact_status_keeps_error_message_and_footer_with_board() {
        let mut state = OperationState::new("error");
        let mut snapshot = Snapshot::new("tune");
        snapshot.state = "error".to_string();
        snapshot.message = "engine failed during search".to_string();
        state.apply_snapshot(snapshot);
        state.apply_board(sample_board_snapshot());
        let buffer = render_operation_buffer(100, 26, &state);
        let text = buffer_text(&buffer);
        assert!(text.contains("engine failed during search"), "{text}");
        assert!(text.contains("HOLD"), "{text}");
        assert!(text.contains("enter/esc/q close"), "{text}");
    }

    #[test]
    fn small_error_with_board_prioritizes_message_and_close_hint() {
        let mut state = OperationState::new("done");
        let mut snapshot = Snapshot::new("tune");
        snapshot.state = "error".to_string();
        snapshot.message = "engine exploded".to_string();
        state.apply_snapshot(snapshot);
        state.apply_board(sample_board_snapshot());
        let buffer = render_operation_buffer(100, 24, &state);
        let text = buffer_text(&buffer);
        assert!(text.contains("engine exploded"), "{text}");
        assert!(text.contains("enter/esc/q close"), "{text}");
    }

    #[test]
    fn board_controls_are_hidden_when_board_cannot_fit() {
        let mut state = OperationState::new("narrow");
        state.apply_snapshot(Snapshot::new("tune"));
        state.apply_board(sample_board_snapshot());
        let buffer = render_operation_buffer(80, 24, &state);
        let text = buffer_text(&buffer);
        assert!(!text.contains("b hide board"), "{text}");
        assert!(!text.contains("b show board"), "{text}");
    }

    #[test]
    fn board_requires_enough_width_for_all_columns() {
        let mut state = OperationState::new("narrow");
        state.apply_snapshot(Snapshot::new("tune"));
        state.apply_board(sample_board_snapshot());
        let buffer = render_operation_buffer(21, 60, &state);
        assert!(!buffer_text(&buffer).contains("HOLD"));
    }

    #[test]
    fn board_sync_queues_every_frame_and_flushes_when_disabled() {
        let mut state = OperationState::new("sync");
        assert!(!state.board_sync_enabled());
        state
            .board_control()
            .set_rate_tenths(crate::progress::MAX_BOARD_RATE_TENTHS);
        state.toggle_board_sync();
        assert!(state.board_sync_enabled());
        let mut first = sample_board_snapshot();
        first.turn = 1;
        let mut second = first.clone();
        second.turn = 2;
        state.apply_board(first);
        state.apply_board(second);
        assert!(state.board().is_none());
        assert!(state.has_pending_board_frames());
        assert!(state.prepare_frame());
        assert_eq!(state.board().unwrap().turn, 1);
        state.finish_frame();
        assert!(!state.prepare_frame());
        let delay = state.board_frame_delay().unwrap();
        assert!(!delay.is_zero());
        thread::sleep(delay + Duration::from_millis(2));
        assert!(state.prepare_frame());
        assert_eq!(state.board().unwrap().turn, 2);
        state.finish_frame();
        let mut third = state.board().unwrap().clone();
        third.turn = 3;
        state.apply_board(third);
        state.toggle_board_sync();
        assert!(!state.board_sync_enabled());
        assert_eq!(state.board().unwrap().turn, 3);
        assert!(!state.has_pending_board_frames());
    }

    #[test]
    fn board_sync_paces_new_turns_but_renders_both_player_moves_together() {
        let mut state = OperationState::new("turns");
        state
            .board_control()
            .set_rate_tenths(crate::progress::MAX_BOARD_RATE_TENTHS);
        state.toggle_board_sync();
        let mut first = sample_board_snapshot();
        first.turn = 1;
        first.first.moves = 1;
        let mut second = first.clone();
        second.second.moves = 1;
        let mut next_turn = first.clone();
        next_turn.turn = 2;
        next_turn.first.moves = 2;
        state.apply_board(first);
        state.apply_board(second);
        state.apply_board(next_turn);
        assert!(state.prepare_frame());
        assert_eq!(state.board().unwrap().turn, 1);
        state.finish_frame();
        assert!(state.prepare_frame());
        assert_eq!(state.board().unwrap().turn, 1);
        assert_eq!(state.board().unwrap().second.moves, 1);
        state.finish_frame();
        assert!(!state.prepare_frame());
        let delay = state.board_frame_delay().unwrap();
        assert!(!delay.is_zero());
        thread::sleep(delay + Duration::from_millis(2));
        assert!(state.prepare_frame());
        assert_eq!(state.board().unwrap().turn, 2);
        state.finish_frame();
    }

    #[test]
    fn hiding_board_suspends_sync_and_showing_resumes_it() {
        let mut state = OperationState::new("hide");
        state.toggle_board_sync();
        assert!(state.board_sync_enabled());
        assert!(state.board_sync_active());
        state.toggle_board();
        assert!(!state.board_enabled());
        assert!(state.board_sync_enabled());
        assert!(!state.board_sync_active());
        let first = sample_board_snapshot();
        state.apply_board(first);
        assert!(state.board().is_some());
        assert!(!state.has_pending_board_frames());
        state.toggle_board();
        assert!(state.board_sync_active());
        let mut next = sample_board_snapshot();
        next.turn = 13;
        state.apply_board(next);
        assert!(state.has_pending_board_frames());
        state.toggle_board();
        assert_eq!(state.board().unwrap().turn, 13);
        assert!(!state.has_pending_board_frames());
        assert!(state.board_prefs().sync);
    }

    #[test]
    fn board_rate_adjusts_by_tenths_and_clamps() {
        let mut state = OperationState::new("rate");
        assert_eq!(state.board_rate_per_second(), 3.0);
        state.adjust_board_rate(true);
        assert_eq!(state.board_rate_per_second(), 3.1);
        state.adjust_board_rate(false);
        assert_eq!(state.board_rate_per_second(), 3.0);
        state.adjust_board_rate(false);
        assert_eq!(state.board_rate_per_second(), 2.9);
        for _ in 0..1000 {
            state.adjust_board_rate(false);
        }
        assert_eq!(state.board_rate_per_second(), 0.1);
        for _ in 0..1000 {
            state.adjust_board_rate(true);
        }
        assert_eq!(state.board_rate_per_second(), 60.0);
    }

    #[test]
    fn footer_shows_board_sync_and_rate_controls() {
        let mut state = OperationState::new("tune");
        state.apply_snapshot(Snapshot::new("tune"));
        state.apply_board(sample_board_snapshot());
        let text = buffer_text(&render_operation_buffer(140, 45, &state));
        assert!(text.contains("b hide board"), "{text}");
        assert!(text.contains("s sync off"), "{text}");
        assert!(text.contains("left/right rate 3.0/s"), "{text}");
        state.toggle_board_sync();
        state.adjust_board_rate(true);
        let text = buffer_text(&render_operation_buffer(140, 45, &state));
        assert!(text.contains("s sync on"), "{text}");
        assert!(text.contains("left/right rate 3.1/s"), "{text}");
        state.toggle_board();
        let text = buffer_text(&render_operation_buffer(140, 45, &state));
        assert!(text.contains("b show board"), "{text}");
        assert!(text.contains("s sync on (paused)"), "{text}");
    }
}
