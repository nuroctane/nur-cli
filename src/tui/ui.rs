//! Rendering for the NurCLI TUI — Nur-gold surfaces, motion, cursors.

use super::app::{fmt_num, line_to_plain, App, Cell, TextRange};
use super::{ansi, cards, grid, markdown, scrollbar::ScrollMetrics, tool_tables, wrap};
use crate::theme;
use ratatui::layout::{Constraint, Direction, Layout, Position, Rect, Size};
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, BorderType, Borders, Clear, Paragraph};
use ratatui::Frame;
use std::time::Duration;
use unicode_width::{UnicodeWidthChar, UnicodeWidthStr};

pub fn draw(f: &mut Frame, app: &mut App) {
    let area = f.area();
    app.palette_hit = Default::default();
    #[cfg(feature = "image-peek")]
    app.inline_overlays.clear();

    // Too-small terminal: show a terse message instead of crashing.
    if area.width < 20 || area.height < 5 {
        // Full clear: the prior frame may have been a normal layout.
        f.render_widget(Clear, area);
        f.render_widget(Block::default().style(theme::style_canvas()), area);
        app.last_layout_sig = None;
        let msg = "terminal too small - resize to ≥ 20×5";
        let p = Paragraph::new(Line::from(Span::styled(msg, theme::style_faint())));
        f.render_widget(p, area);
        // Overlays must remain visible even when the base prompt is too small
        // to lay out. Their geometry is fitted independently below.
        draw_focused_modal(f, app, area);
        return;
    }

    // Soft-wrapped visual height: grow with content up to INPUT_VIEW_MAX, then scroll.
    // Estimate content width from terminal (borders + ❯ prefix).
    let est_w = (area.width as usize).saturating_sub(5).max(8);
    let vcount = app.input.visual_line_count(est_w).max(1);
    const INPUT_VIEW_MAX: usize = 8;
    let input_body =
        vcount.clamp(1, INPUT_VIEW_MAX) as u16 + u16::from(!app.draft_image_indices().is_empty());
    let busy_h = if app.busy || app.startup_line_shown() {
        1
    } else {
        0
    };

    let chunks = Layout::default()
        .direction(Direction::Vertical)
        .constraints([
            Constraint::Min(3),
            Constraint::Length(busy_h),
            Constraint::Length(input_body + 2),
            Constraint::Length(1),
        ])
        .split(area);

    // `/sidegraph` open: split the transcript row into [main, right sidebar].
    // Below ~66 cols the panel would crush the transcript - keep it stateful
    // but undrawn (noted once) until the window is wide enough again.
    let default_sg_w = (chunks[0].width / 3).clamp(28, 44);
    let max_sg_w = chunks[0].width.saturating_sub(35);
    let sg_w = app
        .sidegraph_width
        .unwrap_or(default_sg_w)
        .clamp(24, max_sg_w.max(24));
    let inspector_wide = app.inspector.open && chunks[0].width >= 90;
    let sg_drawn = !app.inspector.open && app.sidegraph_open && chunks[0].width >= sg_w + 35;
    let drawn_sg_w = if sg_drawn { sg_w } else { 0 };

    // `Block::style` restyles cells but does not blank symbols. When a region
    // shrinks (sidegraph toggle, busy line, input grow/shrink, resize), Clear
    // the frame once so leftover glyphs cannot ghost into the new layout.
    // Skip the Clear on steady frames so image-protocol peeks are not forced
    // to re-upload every tick.
    let layout_sig = (
        area.width,
        area.height,
        busy_h,
        input_body,
        sg_drawn,
        drawn_sg_w,
    );
    if app.last_layout_sig != Some(layout_sig) {
        f.render_widget(Clear, area);
        // Image-protocol peeks sit outside the cell buffer. A layout shift
        // while a peek is open only buffer-Clears unless we also request a
        // full terminal.clear on the next frame (Windows ConPTY ghosts otherwise).
        if app.peek_open.is_some() || app.peek_swarm.is_some() {
            app.needs_full_redraw = true;
        }
        app.last_layout_sig = Some(layout_sig);
    }
    f.render_widget(Block::default().style(theme::style_canvas()), area);

    if inspector_wide {
        let row = Layout::default()
            .direction(Direction::Horizontal)
            .constraints([Constraint::Min(40), Constraint::Length(42)])
            .split(chunks[0]);
        app.sidegraph_body = Rect::default();
        draw_transcript(f, app, row[0]);
        super::inspector::draw(f, app, row[1]);
    } else if sg_drawn {
        app.sidegraph_narrow = false;
        let row = Layout::default()
            .direction(Direction::Horizontal)
            .constraints([Constraint::Min(30), Constraint::Length(sg_w)])
            .split(chunks[0]);
        draw_transcript(f, app, row[0]);
        draw_sidegraph_panel(f, app, row[1]);
    } else {
        if app.sidegraph_open && !app.inspector.open && !app.sidegraph_narrow {
            app.sidegraph_narrow = true;
            app.push_note(
                theme::Tone::Neutral,
                "sidegraph · hidden - window too narrow · reappears on resize".into(),
            );
        }
        app.sidegraph_body = Rect::default();
        app.sidegraph_max_scroll = 0;
        draw_transcript(f, app, chunks[0]);
    }
    if app.busy || app.startup_line_shown() {
        draw_busy_line(f, app, chunks[1]);
    }
    draw_input(f, app, chunks[2]); // publishes input_inner for click-to-caret
    draw_statusline(f, app, chunks[3]);

    if app.inspector.open && !inspector_wide {
        super::inspector::draw(f, app, chunks[0]);
    }

    if !app.palette_matches().is_empty() && app.modal_focus().is_none() && !app.peek_is_open() {
        draw_palette(f, app, chunks[2]);
    }
    draw_focused_modal(f, app, area);
    // Grok-style hover dialogue over thoughts / tools / turns (above everything
    // except approval/picker, which already short-circuit interaction).
    if app.approval.is_none()
        && app.picker.is_none()
        && app.login.is_none()
        && app.model_picker.is_none()
        && app.theme_picker.is_none()
        && app.plugin_picker.is_none()
        && app.update_modal.is_none()
        && app.ctx_menu.is_none()
    {
        match draw_hover_peek(f, app, area) {
            Some((b, c)) => {
                app.peek_box = b;
                app.peek_close = c;
            }
            None => match draw_swarm_peek(f, app, area) {
                Some((b, c)) => {
                    app.peek_box = b;
                    app.peek_close = c;
                }
                None => {
                    app.peek_box = Rect::default();
                    app.peek_close = Rect::default();
                }
            },
        }
    } else {
        app.peek_box = Rect::default();
        app.peek_close = Rect::default();
    }
    #[cfg(feature = "image-peek")]
    paint_inline_overlays(f, app);
}

fn draw_focused_modal(f: &mut Frame, app: &mut App, area: Rect) {
    use super::app::ModalFocus;
    // No dialog content fits below this size; keep the resize message visible.
    if area.width < 8 || area.height < 6 {
        return;
    }
    match app.modal_focus() {
        Some(ModalFocus::Theme) => draw_theme_picker(f, app, area),
        Some(ModalFocus::Login) => draw_login(f, app, area),
        Some(ModalFocus::Secret) => draw_secret(f, app, area),
        Some(ModalFocus::Model) => draw_model_picker(f, app, area),
        Some(ModalFocus::Plugin) => draw_plugin_picker(f, app, area),
        Some(ModalFocus::Question) => draw_question(f, app, area),
        Some(ModalFocus::Approval) => draw_approval(f, app, area),
        Some(ModalFocus::Sessions) => draw_session_picker(f, app, area),
        Some(ModalFocus::Context) => draw_ctx_menu(f, app),
        Some(ModalFocus::Update) => draw_update_modal(f, app, area),
        None => {}
    }
}

// ── secure login modal (`/login`) ───────────────────────────────────────────
fn draw_login(f: &mut Frame, app: &mut App, area: Rect) {
    let stage = app.login.as_ref().map(|m| m.stage);
    match stage {
        Some(super::app::LoginStage::Provider) => draw_login_picker(f, app, area),
        Some(super::app::LoginStage::Method) => draw_login_method(f, app, area),
        Some(super::app::LoginStage::Key) => draw_login_key(f, app, area),
        Some(super::app::LoginStage::BaseUrl) => draw_login_baseurl(f, app, area),
        Some(super::app::LoginStage::Browser) => draw_login_browser(f, app, area),
        Some(super::app::LoginStage::JevSlots) => draw_login_jev_slots(f, app, area),
        None => {}
    }
}

/// Stage: browser vs API key (and optional import of existing CLI session).
fn draw_login_method(f: &mut Frame, app: &mut App, area: Rect) {
    let Some(m) = &app.login else { return };
    let provider = crate::providers::by_id(&m.provider_id)
        .copied()
        .unwrap_or(*crate::providers::default_provider());
    let count = super::app::login_method_choices(&provider, m.can_import).len();
    let want = (count * 3 + 6 + usize::from(m.error.is_some())) as u16;
    let rect = fit_modal_rect(area, 64, want, 44, 8);
    f.render_widget(Clear, rect);
    f.render_widget(
        Block::default().style(Style::default().bg(theme::SURFACE_2())),
        rect,
    );
    let phase = modal_phase(app);
    let scoped = m.fallback_key;
    let title = if m.manage_auth {
        format!(" 🔐 {} · choose credential source ", provider.name)
    } else if scoped {
        format!(" ↻ {} · required credentials ", provider.name)
    } else {
        format!(" 🔑 {} · how to sign in ", provider.name)
    };
    draw_modal_frame(
        f,
        rect,
        phase,
        theme::INDIGO(),
        &title,
        None,
        " ↑↓/wheel · PgUp/PgDn · ↵ choose · esc/✕ back ",
    );
    let inner = modal_inner(rect);
    let close = Rect {
        x: rect.x + rect.width.saturating_sub(5),
        y: rect.y,
        width: 3,
        height: 1,
    };
    let mut hit = super::app::PickerHit {
        frame: rect,
        close,
        body: inner,
        scope: Rect::default(),
        rows: Vec::new(),
        rail: Rect::default(),
    };
    let options: Vec<(&str, String)> = super::app::login_method_choices(&provider, m.can_import)
        .into_iter()
        .map(|choice| match choice {
            super::app::LoginMethodChoice::Browser => (
                "Sign in with browser",
                "OAuth / device code / SSO, stored per provider".into(),
            ),
            super::app::LoginMethodChoice::ApiKey => (
                "Enter or replace API key",
                format!("provider env: {}", provider.env_key),
            ),
            super::app::LoginMethodChoice::Import => (
                "Use existing CLI or OMP credential",
                "first-party CLI first, then `omp token`; explicit choice clears a prior block"
                    .into(),
            ),
        })
        .collect();
    let mut lines: Vec<Line> = vec![
        Line::from(Span::styled(
            format!("  {}", provider.note),
            theme::style_faint(),
        )),
        Line::default(),
    ];
    let detailed = inner.height as usize >= options.len() * 3 + 2;
    let stride = if detailed { 3 } else { 1 };
    let page = (inner.height.saturating_sub(2) as usize / stride).max(1);
    let start = selection_window_start(options.len(), m.method_sel, page);
    for (i, (title, sub)) in options.iter().enumerate().skip(start).take(page) {
        let selected = m.method_sel == i;
        let marker = if selected { "❯ " } else { "  " };
        let title_style = if selected {
            Style::default()
                .fg(theme::ON_ACCENT_FG())
                .bg(theme::NUR_GOLD())
                .add_modifier(Modifier::BOLD)
        } else {
            Style::default()
                .fg(theme::FG())
                .add_modifier(Modifier::BOLD)
        };
        let sub_style = if selected {
            Style::default().fg(theme::BLUE_100()).bg(theme::NUR_GOLD())
        } else {
            theme::style_faint()
        };
        let option_row = lines.len() as u16;
        if option_row < inner.height {
            hit.rows.push((
                i,
                Rect {
                    x: inner.x,
                    y: inner.y + option_row,
                    width: inner.width,
                    height: if detailed { 2 } else { 1 },
                },
            ));
        }
        lines.push(Line::from(Span::styled(
            format!("{marker}{title}"),
            title_style,
        )));
        if detailed {
            lines.push(Line::from(Span::styled(format!("    {sub}"), sub_style)));
            lines.push(Line::default());
        }
    }
    if let Some(e) = &m.error {
        lines.push(Line::from(Span::styled(
            format!("  {e}"),
            theme::style_error(),
        )));
    }
    f.render_widget(
        Paragraph::new(lines).style(Style::default().bg(theme::SURFACE_2())),
        inner,
    );
    if let Some(login) = &mut app.login {
        login.hit = hit;
    }
}

/// Jev engine slots: one row per engine the judgment layer can run on, the
/// residence of its key (env / saved / config / file / loopback), a ● on the
/// slot in use, and a ✕ button wherever Nur owns the credential.
fn draw_login_jev_slots(f: &mut Frame, app: &mut App, area: Rect) {
    let Some(m) = &app.login else { return };
    let slots = m.jev_slots.clone();
    let sel = m.jev_sel;
    // One status row under the list: a pending shared-slot removal asks for
    // confirmation there; otherwise it carries the last error.
    let armed = slots
        .get(sel)
        .filter(|slot| m.jev_remove_armed.as_deref() == Some(slot.id.as_str()))
        .and_then(|slot| slot.shared_with)
        .map(|provider| {
            format!("also removes {provider}'s saved key - press Delete or ✕ again to confirm")
        });
    let status = match (&armed, &m.error) {
        (Some(text), _) => Some((text.clone(), theme::style_warn())),
        (None, Some(error)) => Some((error.clone(), theme::style_error())),
        (None, None) => None,
    };
    let count = slots.len().max(1);
    let want = (count * 3 + 6 + usize::from(status.is_some())) as u16;
    let rect = fit_modal_rect(area, 80, want, 48, 8);
    f.render_widget(Clear, rect);
    f.render_widget(
        Block::default().style(Style::default().bg(theme::SURFACE_2())),
        rect,
    );
    let phase = modal_phase(app);
    let in_use = slots.iter().find(|s| s.in_use).map(|s| s.name.clone());
    let title = match &in_use {
        Some(name) => format!(" ⚡ Jev engines · judging with {name} "),
        None => " ⚡ Jev engines · no engine active ".to_string(),
    };
    draw_modal_frame(
        f,
        rect,
        phase,
        theme::INDIGO(),
        &title,
        None,
        " ↑↓ · ↵ add/replace key · del/✕ remove · ^R refresh · esc back ",
    );
    let inner = modal_inner(rect);
    let close = Rect {
        x: rect.x + rect.width.saturating_sub(5),
        y: rect.y,
        width: 3,
        height: 1,
    };
    let mut hit = super::app::PickerHit {
        frame: rect,
        close,
        body: inner,
        scope: Rect::default(),
        rows: Vec::new(),
        rail: Rect::default(),
    };
    let mut buttons: Vec<(usize, Rect)> = Vec::new();
    let intro_w = (inner.width as usize).saturating_sub(2);
    let mut lines: Vec<Line> = vec![
        Line::from(Span::styled(
            format!(
                "  {}",
                truncate(
                    "which engine judges for the harness, and where its key lives",
                    intro_w
                )
            ),
            theme::style_faint(),
        )),
        Line::default(),
    ];
    if slots.is_empty() {
        lines.push(Line::from(Span::styled(
            "  reading slots…".to_string(),
            theme::style_faint(),
        )));
    }
    // The detailed layout ends in a spacer row that the status line can take
    // over; the compact one has no spare row, so one is held back for it.
    let status_rows = usize::from(status.is_some());
    let detailed = inner.height as usize >= slots.len() * 3 + 2;
    let stride = if detailed { 3 } else { 1 };
    let list_rows =
        (inner.height as usize).saturating_sub(2 + if detailed { 0 } else { status_rows });
    let page = (list_rows / stride).max(1);
    let start = selection_window_start(slots.len(), sel, page);
    // Fixed button column so the ✕ lines up and stays clickable.
    const BUTTON_W: u16 = 3;
    let text_w = (inner.width as usize).saturating_sub(BUTTON_W as usize + 3);
    // The head is padded to `text_w`, then one gap column, then the button:
    // the hit rect has to start exactly where the glyph is drawn.
    let button_x = inner.x + text_w as u16 + 1;
    // Name column shrinks on narrow terminals so the residence stays visible.
    let name_w = (text_w / 2).clamp(12, 24);
    for (i, slot) in slots.iter().enumerate().skip(start).take(page) {
        let selected = sel == i;
        let marker = if selected { "❯ " } else { "  " };
        let dot = if slot.in_use { "● " } else { "○ " };
        let title_style = if selected {
            Style::default()
                .fg(theme::ON_ACCENT_FG())
                .bg(theme::NUR_GOLD())
                .add_modifier(Modifier::BOLD)
        } else {
            Style::default()
                .fg(theme::FG())
                .add_modifier(Modifier::BOLD)
        };
        let sub_style = if selected {
            Style::default().fg(theme::BLUE_100()).bg(theme::NUR_GOLD())
        } else {
            theme::style_faint()
        };
        let row = lines.len() as u16;
        if row < inner.height {
            hit.rows.push((
                i,
                Rect {
                    x: inner.x,
                    y: inner.y + row,
                    width: text_w as u16 + 1,
                    height: if detailed { 2 } else { 1 },
                },
            ));
        }
        let removable = slot.residence.removable();
        let button = if removable { "[✕]" } else { "   " };
        if removable && row < inner.height {
            buttons.push((
                i,
                Rect {
                    x: button_x,
                    y: inner.y + row,
                    width: BUTTON_W,
                    height: 1,
                },
            ));
        }
        let mut residence = slot.residence.label();
        if let (Some(provider), crate::typesafe::residence::Residence::Store(_)) =
            (slot.shared_with, &slot.residence)
        {
            // Deleting this entry signs that provider out too; say so on the
            // row itself, since compact layouts drop the detail line.
            residence.push_str(&format!(" · shared with {provider}"));
        }
        let head = format!(
            "{marker}{dot}{:<name_w$} {residence}",
            truncate(&slot.name, name_w),
        );
        let head = format!("{:<text_w$}", truncate(&head, text_w));
        let button_style = if selected {
            Style::default()
                .fg(theme::ON_ACCENT_FG())
                .bg(theme::NUR_GOLD())
                .add_modifier(Modifier::BOLD)
        } else {
            theme::style_error()
        };
        lines.push(Line::from(vec![
            Span::styled(head, title_style),
            Span::styled(" ".to_string(), title_style),
            Span::styled(button.to_string(), button_style),
        ]));
        if detailed {
            let mut sub = slot.detail.clone();
            if let Some(shared) = slot.shared_with {
                sub.push_str(&format!(" · same key as {shared}"));
            }
            if let Some(hint) = slot.residence.manual_hint() {
                sub.push_str(&format!(" · {hint}"));
            }
            // The detail row has no button, so it may run under the ✕ column.
            let sub_w = (inner.width as usize).saturating_sub(8);
            lines.push(Line::from(Span::styled(
                format!("      {}", truncate(&sub, sub_w)),
                sub_style,
            )));
            lines.push(Line::default());
        }
    }
    if let Some((text, style)) = &status {
        if detailed && lines.len() >= inner.height as usize {
            // Take over the trailing spacer rather than fall off the frame.
            lines.pop();
        }
        lines.push(Line::from(Span::styled(
            format!(
                "  {}",
                truncate(text, inner.width.saturating_sub(4) as usize)
            ),
            *style,
        )));
    }
    f.render_widget(
        Paragraph::new(lines).style(Style::default().bg(theme::SURFACE_2())),
        inner,
    );
    if let Some(login) = &mut app.login {
        login.hit = hit;
        login.jev_buttons = buttons;
        login.vis_page = page;
    }
}

/// Browser / device-code wait (Hugging Face–style URL + short code).
fn draw_login_browser(f: &mut Frame, app: &mut App, area: Rect) {
    let Some(m) = &app.login else { return };
    let provider = crate::providers::by_id(&m.provider_id)
        .copied()
        .unwrap_or(*crate::providers::default_provider());
    let want: u16 = if m.error.is_some() { 14 } else { 13 };
    let rect = fit_modal_rect(area, 72, want, 48, 8);
    f.render_widget(Clear, rect);
    f.render_widget(
        Block::default().style(Style::default().bg(theme::SURFACE_2())),
        rect,
    );
    let phase = modal_phase(app);
    let spin = if theme::blink_on(app.spinner_epoch.elapsed()) {
        "◐"
    } else {
        "◑"
    };
    let title = if m.fallback_key {
        format!(
            " {spin} ↻ {} · provider-scoped browser sign-in ",
            provider.name
        )
    } else {
        format!(" {spin} {} · browser sign-in ", provider.name)
    };
    draw_modal_frame(
        f,
        rect,
        phase,
        theme::INDIGO(),
        &title,
        None,
        "  esc/✕ cancel  ·  paste code + ↵ if prompted  ",
    );
    let inner = modal_inner(rect);
    let col = (inner.width as usize).saturating_sub(4);
    let mut lines: Vec<Line> = vec![
        Line::from(Span::styled(
            format!("  {}", m.browser_status),
            Style::default().fg(theme::BLUE_100()),
        )),
        Line::default(),
    ];
    if !m.browser_user_code.is_empty() {
        lines.push(Line::from(vec![
            Span::styled("  code  ".to_string(), theme::style_faint()),
            Span::styled(
                m.browser_user_code.clone(),
                Style::default()
                    .fg(theme::ON_ACCENT_FG())
                    .bg(theme::NUR_GOLD())
                    .add_modifier(Modifier::BOLD),
            ),
        ]));
        lines.push(Line::default());
    }
    // Manual OAuth paste buffer (Claude headless / busy-port path).
    if !m.buf.is_empty() || m.browser_user_code.contains("paste") {
        let shown = if m.buf.is_empty() {
            "…".to_string()
        } else {
            field_tail(&m.buf, col.saturating_sub(10))
        };
        lines.push(Line::from(vec![
            Span::styled("  paste  ".to_string(), theme::style_faint()),
            Span::styled(
                shown,
                Style::default()
                    .fg(theme::FG())
                    .add_modifier(Modifier::BOLD),
            ),
        ]));
        lines.push(Line::default());
    }
    if !m.browser_url.is_empty() {
        lines.push(Line::from(Span::styled(
            "  open in browser:".to_string(),
            theme::style_faint(),
        )));
        lines.push(Line::from(Span::styled(
            format!("  {}", truncate(&m.browser_url, col)),
            Style::default()
                .fg(theme::FG())
                .add_modifier(Modifier::UNDERLINED),
        )));
        lines.push(Line::default());
    }
    lines.push(Line::from(Span::styled(
        "  Complete sign-in in the browser. This window updates when you're done.".to_string(),
        theme::style_faint(),
    )));
    if let Some(e) = &m.error {
        lines.push(Line::default());
        lines.push(Line::from(Span::styled(
            format!("  {e}"),
            theme::style_error(),
        )));
    }
    draw_login_form(f, app, rect, lines);
}

/// Form content keeps wheel/page navigation and close behavior aligned with Escape.
fn draw_login_form(f: &mut Frame, app: &mut App, rect: Rect, lines: Vec<Line<'static>>) {
    let inner = modal_inner(rect);
    let Some(login) = &mut app.login else { return };
    login.form_rows = lines.len();
    login.form_scroll = login
        .form_scroll
        .min(lines.len().saturating_sub(inner.height as usize));
    login.hit = super::app::PickerHit {
        frame: rect,
        body: inner,
        close: Rect::new(rect.right().saturating_sub(5), rect.y, 3, 1),
        ..Default::default()
    };
    f.render_widget(
        Paragraph::new(lines)
            .scroll((login.form_scroll.min(u16::MAX as usize) as u16, 0))
            .style(Style::default().bg(theme::SURFACE_2())),
        inner,
    );
    if inner.height > 0 {
        login.hit.rows = vec![(0, inner)];
        draw_picker_scrollbar(
            f,
            &mut login.hit,
            login.form_rows,
            login.form_scroll,
            inner.height as usize,
        );
    }
}

/// Stage 1 — scrollable, filterable provider list.
/// Scroll/select contract matches `draw_session_picker`: one entry per ↑↓/wheel
/// notch (`step` / `wheel_step`), click row to select, second click confirms.
fn draw_login_picker(f: &mut Frame, app: &mut App, area: Rect) {
    let count = app.login.as_ref().map(|m| m.count()).unwrap_or(0);
    let rect = picker_rect(area, 74, count, 1, 2);
    f.render_widget(Clear, rect);
    f.render_widget(
        Block::default().style(Style::default().bg(theme::SURFACE_2())),
        rect,
    );
    let phase = modal_phase(app);

    let total = app.login.as_ref().map(|m| m.count()).unwrap_or(0);
    let manage = app
        .login
        .as_ref()
        .map(|m| m.manage_failover)
        .unwrap_or(false);
    let manage_auth = app.login.as_ref().map(|m| m.manage_auth).unwrap_or(false);
    let title = if manage_auth {
        format!(" 🔐 auth vault · {total} providers ")
    } else if manage {
        format!(
            " ↻ manage failover  ·  {} in chain ",
            app.cfg.fallback_providers.len()
        )
    } else {
        format!(" 🔑 choose a provider  ·  {total} ")
    };
    let hint = if manage_auth {
        " ↑↓ · ↵ add/replace · del remove · type filter · esc/✕ "
    } else if manage {
        " ↑↓ · space toggle · alt+p privacy · type filter · esc/✕ "
    } else {
        " ↑↓/wheel · ↵ choose · type filter · esc/✕ "
    };
    draw_modal_frame(f, rect, phase, theme::INDIGO(), &title, None, hint);
    let inner = modal_inner(rect);

    let close = Rect {
        x: rect.x + rect.width.saturating_sub(5),
        y: rect.y,
        width: 3,
        height: 1,
    };
    let mut hit = super::app::PickerHit {
        frame: rect,
        close,
        body: inner,
        scope: Rect::default(),
        rows: Vec::new(),
        rail: Rect::default(),
    };

    // Filter line (2 rows) + provider list below — same one-step scroll as sessions.
    const FILTER_ROWS: usize = 2;
    let list_h = (inner.height as usize).saturating_sub(FILTER_ROWS).max(1);
    // One screen row per provider (no separator stride — still one-step select).
    let vis_rows = list_h.max(1);

    let (filter, mut sel, mut start) = {
        let m = app.login.as_ref().unwrap();
        (m.filter.clone(), m.sel, m.scroll)
    };

    if let Some(m) = &mut app.login {
        m.vis_page = vis_rows;
        m.clamp_scroll();
        sel = m.sel;
        start = m.scroll;
    }

    let mut caret = filter;
    if theme::blink_on(app.spinner_epoch.elapsed()) {
        caret.push('▉');
    }
    let mut lines: Vec<Line> = vec![
        Line::from(vec![
            Span::styled("  search  ".to_string(), theme::style_faint()),
            Span::styled(
                field_tail(&caret, inner.width.saturating_sub(10) as usize),
                Style::default()
                    .fg(theme::BLUE_100())
                    .add_modifier(Modifier::BOLD),
            ),
        ]),
        Line::default(),
    ];

    let picks = app.login.as_ref().map(|m| m.filtered()).unwrap_or_default();
    let col = (inner.width as usize).saturating_sub(4);

    if total == 0 {
        lines.push(Line::from(Span::styled(
            "  no providers match".to_string(),
            theme::style_faint(),
        )));
        f.render_widget(
            Paragraph::new(lines).style(Style::default().bg(theme::SURFACE_2())),
            inner,
        );
        if let Some(m) = &mut app.login {
            m.hit = hit;
            m.vis_page = 1;
        }
        return;
    }

    for (i, p) in picks.iter().enumerate().skip(start).take(vis_rows) {
        let selected = i == sel;
        let marker = if selected { "❯ " } else { "  " };
        let name_style = if selected {
            Style::default()
                .fg(theme::ON_ACCENT_FG())
                .bg(theme::NUR_GOLD())
                .add_modifier(Modifier::BOLD)
        } else {
            Style::default().fg(theme::FG())
        };
        let note_style = if selected {
            Style::default().fg(theme::BLUE_100()).bg(theme::NUR_GOLD())
        } else {
            theme::style_faint()
        };
        // Browser/OAuth badge sits immediately after the name (not after the
        // note) so truncate() never clips the 🌐 off narrow terminals.
        let oauth_badge = if p.browser_auth { " 🌐" } else { "" };
        let name_col = format!("{}{oauth_badge}", p.name);
        let priv_tag = crate::providers::effective_privacy(&app.cfg.provider_privacy, p.id).tag();
        let priv_badge = if priv_tag.is_empty() {
            String::new()
        } else {
            format!("  [{priv_tag}]")
        };
        let fb = app
            .cfg
            .fallback_providers
            .iter()
            .position(|x| x == p.id)
            .map(|i| format!("  ↻#{}", i + 1))
            .unwrap_or_default();
        // Pad name+badge as a unit so notes still align roughly.
        let auth = app
            .login
            .as_ref()
            .and_then(|modal| modal.auth_summaries.get(p.id))
            .map(String::as_str)
            .unwrap_or("add credential");
        let text = if manage_auth {
            format!("{marker}{name_col:<25} {auth}")
        } else {
            format!("{marker}{name_col:<25} {}{priv_badge}{fb}", p.note)
        };
        let style = if selected { name_style } else { note_style };
        // Sidecar entries (the Jev boost layer) get their own border so they
        // read as a different kind of thing: a credential that upgrades every
        // provider, not another model you can chat with.
        if crate::providers::is_sidecar_provider(p.id) {
            let bar = Style::default()
                .fg(if selected {
                    theme::ON_ACCENT_FG()
                } else {
                    theme::BLUE_100()
                })
                .add_modifier(Modifier::BOLD);
            // The Jev row always shows its live state (engine in use and where
            // its key sits): it is the only row whose credential can come from
            // several slots, so the static note would say nothing useful.
            let jev = p.id == crate::providers::TYPESAFE_PROVIDER.id
                && app
                    .login
                    .as_ref()
                    .is_some_and(|modal| modal.auth_summaries.contains_key(p.id));
            let body = if manage_auth || jev {
                format!("{name_col:<25} {auth}")
            } else {
                format!("{name_col:<25} {}{priv_badge}", p.note)
            };
            lines.push(Line::from(vec![
                Span::styled(if selected { "❯▌" } else { " ▌" }, bar),
                Span::styled(truncate(&body, col.saturating_sub(6)), style),
                Span::styled(" ▐", bar),
            ]));
        } else {
            lines.push(Line::from(Span::styled(truncate(&text, col), style)).style(style));
        }

        // Hit row: absolute index i, screen y under filter header.
        let drawn = i - start;
        let row_y = inner.y + FILTER_ROWS as u16 + drawn as u16;
        if row_y < inner.y + inner.height {
            hit.rows.push((
                i,
                Rect {
                    x: inner.x,
                    y: row_y,
                    width: inner.width,
                    height: 1,
                },
            ));
        }
    }

    f.render_widget(
        Paragraph::new(lines).style(Style::default().bg(theme::SURFACE_2())),
        inner,
    );
    draw_picker_scrollbar(f, &mut hit, total, start, vis_rows);
    if let Some(m) = &mut app.login {
        m.hit = hit;
    }
}

// ── model chooser (`/model`) ─────────────────────────────────────────────────
/// Live model picker — same scroll/select/filter contract as the provider
/// picker. Shows the active provider's `/models` list; type to filter (or to
/// enter a custom id), ↵ to switch.
fn draw_model_picker(f: &mut Frame, app: &mut App, area: Rect) {
    let count = app.model_picker.as_ref().map(|m| m.count()).unwrap_or(0);
    let rect = picker_rect(area, 74, count, 1, 2);
    f.render_widget(Clear, rect);
    f.render_widget(
        Block::default().style(Style::default().bg(theme::SURFACE_2())),
        rect,
    );
    let phase = modal_phase(app);

    let (provider_name, total, loading) = app
        .model_picker
        .as_ref()
        .map(|m| (m.provider_name.clone(), m.count(), m.loading))
        .unwrap_or_default();
    let title = if loading {
        format!(" ⧗ {provider_name} models  ·  loading… ")
    } else {
        format!(" ◆ {provider_name} models  ·  {total} ")
    };
    draw_modal_frame(
        f,
        rect,
        phase,
        theme::INDIGO(),
        &title,
        None,
        " ↑↓/wheel  ·  ↵ switch  ·  type to filter / custom id  ·  esc/✕  ",
    );
    let inner = modal_inner(rect);

    let close = Rect {
        x: rect.x + rect.width.saturating_sub(5),
        y: rect.y,
        width: 3,
        height: 1,
    };
    let mut hit = super::app::PickerHit {
        frame: rect,
        close,
        body: inner,
        scope: Rect::default(),
        rows: Vec::new(),
        rail: Rect::default(),
    };

    // Filter line (2 rows) + list below — one screen row per model.
    const FILTER_ROWS: usize = 2;
    let list_h = (inner.height as usize).saturating_sub(FILTER_ROWS).max(1);
    let vis_rows = list_h.max(1);

    let (filter, current, error, provider_id, mut sel, mut start) = {
        let m = app.model_picker.as_ref().unwrap();
        (
            m.filter.clone(),
            m.current.clone(),
            m.error.clone(),
            m.provider_id.clone(),
            m.sel,
            m.scroll,
        )
    };

    if let Some(m) = &mut app.model_picker {
        m.vis_page = vis_rows;
        m.clamp_scroll();
        sel = m.sel;
        start = m.scroll;
    }

    let mut caret = filter.clone();
    if theme::blink_on(app.spinner_epoch.elapsed()) {
        caret.push('▉');
    }
    let mut lines: Vec<Line> = vec![
        Line::from(vec![
            Span::styled("  filter  ".to_string(), theme::style_faint()),
            Span::styled(
                field_tail(&caret, inner.width.saturating_sub(10) as usize),
                Style::default()
                    .fg(theme::BLUE_100())
                    .add_modifier(Modifier::BOLD),
            ),
        ]),
        Line::default(),
    ];

    let picks = app
        .model_picker
        .as_ref()
        .map(|m| m.filtered().into_iter().cloned().collect::<Vec<_>>())
        .unwrap_or_default();
    let col = (inner.width as usize).saturating_sub(4);

    // Empty states: loading, fetch error, or no filter match.
    if picks.is_empty() {
        let msg = if loading && provider_id == "factory" {
            // Cold start only: once captured, the catalog is cached per binary.
            "  asking droid for its catalog… (first run of a new build takes ~15 s)".to_string()
        } else if loading {
            "  fetching models from provider…".to_string()
        } else if let Some(e) = &error {
            format!("  couldn't list models · {e}")
        } else {
            "  no models match — type an id + ↵ to switch".to_string()
        };
        lines.push(Line::from(Span::styled(
            truncate(&msg, col),
            theme::style_faint(),
        )));
        if error.is_some() && !filter.trim().is_empty() {
            lines.push(Line::from(Span::styled(
                truncate(&format!("  ↵ switch to \"{}\"", filter.trim()), col),
                Style::default().fg(theme::BLUE_100()),
            )));
        }
        f.render_widget(
            Paragraph::new(lines).style(Style::default().bg(theme::SURFACE_2())),
            inner,
        );
        if let Some(m) = &mut app.model_picker {
            m.hit = hit;
            m.vis_page = 1;
        }
        return;
    }

    for (i, id) in picks.iter().enumerate().skip(start).take(vis_rows) {
        let selected = i == sel;
        let is_current = *id == current;
        let marker = if selected { "❯ " } else { "  " };
        let badge = if is_current { "  ● active" } else { "" };
        // Friendly alias suffix (e.g. `x-preview-f-free · Ox Alpha Free`) so
        // models stay recognizable under their canonical wire ids. The suffix
        // reserves its width; the id truncates first.
        let alias = if provider_id == "opencode" {
            crate::providers::opencode_model_alias(id)
        } else if provider_id == "nous" {
            crate::providers::nous_model_alias(id)
        } else {
            None
        };
        let suffix = alias.map(|a| format!(" · {a}"));
        let suffix_w = suffix
            .as_ref()
            .map(|s| UnicodeWidthStr::width(s.as_str()))
            .unwrap_or(0);
        let text = format!("{marker}{id}{badge}");
        let style = if selected {
            Style::default()
                .fg(theme::ON_ACCENT_FG())
                .bg(theme::NUR_GOLD())
                .add_modifier(Modifier::BOLD)
        } else if is_current {
            Style::default()
                .fg(theme::BLUE_100())
                .add_modifier(Modifier::BOLD)
        } else {
            Style::default().fg(theme::FG())
        };
        let mut spans = vec![Span::styled(
            truncate(&text, col.saturating_sub(suffix_w)),
            style,
        )];
        if let Some(s) = suffix {
            spans.push(Span::styled(s, theme::style_faint()));
        }
        lines.push(Line::from(spans));

        let drawn = i - start;
        let row_y = inner.y + FILTER_ROWS as u16 + drawn as u16;
        if row_y < inner.y + inner.height {
            hit.rows.push((
                i,
                Rect {
                    x: inner.x,
                    y: row_y,
                    width: inner.width,
                    height: 1,
                },
            ));
        }
    }

    f.render_widget(
        Paragraph::new(lines).style(Style::default().bg(theme::SURFACE_2())),
        inner,
    );
    draw_picker_scrollbar(f, &mut hit, total, start, vis_rows);
    if let Some(m) = &mut app.model_picker {
        m.hit = hit;
    }
}

// ── runtime theme chooser (`/theme`) ────────────────────────────────────────
fn draw_theme_picker(f: &mut Frame, app: &mut App, area: Rect) {
    let count = app.theme_picker.as_ref().map(|p| p.count()).unwrap_or(0);
    let rect = picker_rect(area, 72, count, 1, 2);
    f.render_widget(Clear, rect);
    f.render_widget(
        Block::default().style(Style::default().bg(theme::SURFACE_2())),
        rect,
    );
    let phase = modal_phase(app);
    let onboarding = app
        .theme_picker
        .as_ref()
        .map(|p| p.onboarding)
        .unwrap_or(false);
    let title = if onboarding {
        " ✦ Choose your Nur look "
    } else {
        " ✦ Theme "
    };
    draw_modal_frame(
        f,
        rect,
        phase,
        theme::NUR_GOLD(),
        title,
        None,
        " ↑↓ preview · PgUp/Dn · type filter · ↵ save · esc/✕ ",
    );
    let inner = modal_inner(rect);
    let close = Rect {
        x: rect.x + rect.width.saturating_sub(5),
        y: rect.y,
        width: 3,
        height: 1,
    };
    let hit = super::app::PickerHit {
        frame: rect,
        close,
        body: inner,
        scope: Rect::default(),
        rows: Vec::new(),
        rail: Rect::default(),
    };

    // Graphics-protocol gradient preview of the highlighted theme (kitty /
    // sixel / iTerm2 / halfblocks). Rendered above the list; on text-only
    // terminals the swatch dots below remain the whole preview.
    //
    // The preview's on-screen height comes from ratatui-image itself
    // (`size_for`), NOT a hardcoded row count: a 96x24 px ramp is only ~2-3
    // cell rows tall, so reserving 5 left a bare unpainted band across the
    // middle of the modal — the "cuts off halfway" glitch.
    #[cfg(not(feature = "image-peek"))]
    let preview_rows: u16 = 0;
    #[cfg(feature = "image-peek")]
    let mut preview_rows: u16 = 0;
    #[cfg(feature = "image-peek")]
    if app.cfg.theme_setup.inline_images && inner.height >= 10 && inner.width >= 30 {
        let sel_id = app
            .theme_picker
            .as_ref()
            .map(|p| p.chosen())
            .unwrap_or("gold");
        if let Some(png) = theme::theme_preview_png(sel_id) {
            // Borrow dance: provider lookup needs &mut app; copy the id first.
            if let Some(proto) = app.theme_preview_protocol(&png) {
                let offer = Rect {
                    x: inner.x + 1,
                    y: inner.y,
                    width: inner.width.saturating_sub(2),
                    // Cap the offer so the list always keeps >= 8 visible rows.
                    height: inner.height.saturating_sub(9).max(2),
                };
                let actual = proto.size_for(ratatui_image::Resize::Scale(None), offer.into());
                // Cap at 3: the ramp is a garnish, the list is the point.
                preview_rows = actual.height.min(offer.height).min(3);
            }
        }
    }
    #[cfg(feature = "image-peek")]
    if preview_rows > 0 {
        // Paint the gap row + preview background so no bare cells sit between
        // the ramp and the first list row.
        let preview = Rect {
            x: inner.x + 1,
            y: inner.y,
            width: inner.width.saturating_sub(2),
            height: preview_rows,
        };
        // Clear drops stale graphics, but leaves the terminal's default
        // background: repaint the modal surface, or the band beside the ramp
        // shows as a dark stripe (glaring on the light themes).
        f.render_widget(Clear, preview);
        f.render_widget(
            Block::default().style(Style::default().bg(theme::SURFACE_2())),
            preview,
        );
        let sel_id = app
            .theme_picker
            .as_ref()
            .map(|p| p.chosen())
            .unwrap_or("gold");
        if let Some(png) = theme::theme_preview_png(sel_id) {
            if let Some(proto) = app.theme_preview_protocol(&png) {
                f.render_stateful_widget(ratatui_image::StatefulImage::default(), preview, proto);
            }
        }
    }

    let list = theme_list_rect(inner, preview_rows);
    draw_theme_choices(
        f,
        app.theme_picker.as_mut().unwrap(),
        list,
        hit,
        app.cfg.theme.as_deref().unwrap_or("gold"),
        onboarding,
    );
}

fn theme_list_rect(inner: Rect, preview_rows: u16) -> Rect {
    let top = if preview_rows > 0 {
        preview_rows.saturating_add(1)
    } else {
        0
    };
    let top = top.min(inner.height);
    Rect::new(inner.x, inner.y + top, inner.width, inner.height - top)
}

fn draw_theme_choices(
    f: &mut Frame,
    picker: &mut super::app::ThemePicker,
    inner: Rect,
    mut hit: super::app::PickerHit,
    saved: &str,
    onboarding: bool,
) {
    const HEADER_ROWS: usize = 2;
    let vis_rows = inner.height.saturating_sub(HEADER_ROWS as u16) as usize;
    picker.vis_page = vis_rows.max(1);
    picker.clamp_scroll();
    let (sel, start) = (picker.sel, picker.scroll);
    let list_y = inner.y;
    let mut lines = vec![
        Line::from(Span::styled(
            format!(
                "  search  {}",
                field_tail(
                    &format!("{}▉", picker.filter),
                    inner.width.saturating_sub(10) as usize
                )
            ),
            theme::style_tool(),
        )),
        Line::from(Span::styled(
            if onboarding {
                "  Choose a palette before signing in."
            } else {
                "  Live preview; Enter saves, Esc restores."
            },
            theme::style_faint(),
        )),
    ];
    let choices = picker.filtered();
    if choices.is_empty() {
        lines.push(Line::from(Span::styled(
            "  No themes match. Ctrl+U clears search.",
            theme::style_faint(),
        )));
    }
    let col = (inner.width as usize).saturating_sub(3);

    for (idx, (id, label)) in choices.iter().enumerate().skip(start).take(vis_rows) {
        let is_selected = idx == sel;
        let is_saved = *id == saved;
        let row_bg = if is_selected {
            theme::NUR_GOLD()
        } else {
            theme::SURFACE_2()
        };
        let text_style = if is_selected {
            Style::default()
                .fg(theme::ON_ACCENT_FG())
                .bg(row_bg)
                .add_modifier(Modifier::BOLD)
        } else if is_saved {
            Style::default()
                .fg(theme::NUR_GOLD_SKY())
                .bg(row_bg)
                .add_modifier(Modifier::BOLD)
        } else {
            Style::default().fg(theme::FG()).bg(row_bg)
        };
        let marker = if is_selected { " ❯ " } else { "   " };
        let badge = if is_saved { "  ● saved" } else { "" };
        let preview = theme::theme_preview(id).unwrap_or([
            theme::NUR_GOLD_SKY(),
            theme::NUR_GOLD(),
            theme::NUR_GOLD_DEEP(),
        ]);
        let mut spans = vec![Span::styled(marker, text_style)];
        for color in preview {
            spans.push(Span::styled("●", Style::default().fg(color).bg(row_bg)));
        }
        spans.push(Span::styled(
            truncate(&format!("  {label}{badge}"), col.saturating_sub(6)),
            text_style,
        ));
        lines.push(Line::from(spans).style(text_style));

        let drawn = idx - start;
        let row_y = list_y + HEADER_ROWS as u16 + drawn as u16;
        if row_y < inner.y + inner.height {
            hit.rows.push((
                idx,
                Rect {
                    x: inner.x,
                    y: row_y,
                    width: inner.width,
                    height: 1,
                },
            ));
        }
    }

    // Pad to the full inner height so every row carries the SURFACE_2 bg —
    // otherwise the area below the last theme renders as an unpainted band
    // (and with transparency on, not at all).
    let inner_rows = inner.height as usize;
    while lines.len() < inner_rows {
        lines.push(Line::from(Span::raw(String::new())));
    }
    f.render_widget(
        Paragraph::new(lines).style(Style::default().bg(theme::SURFACE_2())),
        inner,
    );
    draw_picker_scrollbar(f, &mut hit, picker.count(), start, vis_rows);
    picker.hit = hit;
}

// ── plugin marketplace (`/plugins`) ──────────────────────────────────────────
/// Same scroll/select/filter contract as the provider picker.
fn draw_plugin_picker(f: &mut Frame, app: &mut App, area: Rect) {
    let count = app.plugin_picker.as_ref().map(|m| m.count()).unwrap_or(0);
    let rect = picker_rect(area, 78, count, 1, 5);
    f.render_widget(Clear, rect);
    f.render_widget(
        Block::default().style(Style::default().bg(theme::SURFACE_2())),
        rect,
    );
    let phase = modal_phase(app);

    let (total, busy, installed_n) = app
        .plugin_picker
        .as_ref()
        .map(|m| {
            (
                m.count(),
                m.busy,
                m.rows.iter().filter(|r| r.installed).count(),
            )
        })
        .unwrap_or_default();
    let title = if busy {
        " ⬡ plugins  ·  working… ".to_string()
    } else {
        format!(" ⬡ plugins  ·  {total} shown  ·  {installed_n} installed ")
    };
    draw_modal_frame(
        f,
        rect,
        phase,
        theme::INDIGO(),
        &title,
        None,
        " ↑↓/wheel · PgUp/Dn · ↵ install/toggle · type filter · esc/✕ ",
    );
    let inner = modal_inner(rect);

    let close = Rect {
        x: rect.x + rect.width.saturating_sub(5),
        y: rect.y,
        width: 3,
        height: 1,
    };
    let mut hit = super::app::PickerHit {
        frame: rect,
        close,
        body: inner,
        scope: Rect::default(),
        rows: Vec::new(),
        rail: Rect::default(),
    };

    const FILTER_ROWS: usize = 2;
    let list_h = (inner.height as usize)
        .saturating_sub(FILTER_ROWS + 3)
        .max(1);
    let vis_rows = list_h.max(1);

    let (filter, status, mut sel, mut start) = {
        let m = app.plugin_picker.as_ref().unwrap();
        (m.filter.clone(), m.status.clone(), m.sel, m.scroll)
    };

    if let Some(m) = &mut app.plugin_picker {
        m.vis_page = vis_rows;
        m.clamp_scroll();
        sel = m.sel;
        start = m.scroll;
    }

    let mut caret = filter;
    if theme::blink_on(app.spinner_epoch.elapsed()) {
        caret.push('▉');
    }
    let mut lines: Vec<Line> = vec![
        Line::from(vec![
            Span::styled("  search  ".to_string(), theme::style_faint()),
            Span::styled(
                field_tail(&caret, inner.width.saturating_sub(10) as usize),
                Style::default()
                    .fg(theme::BLUE_100())
                    .add_modifier(Modifier::BOLD),
            ),
        ]),
        Line::default(),
    ];

    let picks = app
        .plugin_picker
        .as_ref()
        .map(|m| m.filtered().into_iter().cloned().collect::<Vec<_>>())
        .unwrap_or_default();
    let col = (inner.width as usize).saturating_sub(4);

    if picks.is_empty() {
        lines.push(Line::from(Span::styled(
            "  no plugins match".to_string(),
            theme::style_faint(),
        )));
    } else {
        for (i, p) in picks.iter().enumerate().skip(start).take(vis_rows) {
            let selected = i == sel;
            let marker = if selected { "❯ " } else { "  " };
            let badge = p.status_badge();
            // name (pad) · category · status
            let at = if p.commit.is_empty() {
                String::new()
            } else {
                format!(" @ {}", p.commit)
            };
            let text = format!(
                "{marker}{:<16} {:<12} {badge}{at}",
                truncate(&p.name, 16),
                truncate(&p.category, 14),
            );
            let style = if selected {
                Style::default()
                    .fg(theme::ON_ACCENT_FG())
                    .bg(theme::NUR_GOLD())
                    .add_modifier(Modifier::BOLD)
            } else if p.enabled {
                Style::default()
                    .fg(theme::BLUE_100())
                    .add_modifier(Modifier::BOLD)
            } else {
                Style::default().fg(theme::FG())
            };
            lines.push(Line::from(Span::styled(truncate(&text, col), style)).style(style));

            let drawn = i - start;
            let row_y = inner.y + FILTER_ROWS as u16 + drawn as u16;
            if row_y < inner.y + inner.height {
                hit.rows.push((
                    i,
                    Rect {
                        x: inner.x,
                        y: row_y,
                        width: inner.width,
                        height: 1,
                    },
                ));
            }
        }
    }

    // Footer: description of selection + status
    if let Some(p) = picks.get(sel) {
        let hint = format!(
            "  {}  ·  {}",
            p.action_hint(),
            truncate(&p.description, col.saturating_sub(16))
        );
        while lines.len() < FILTER_ROWS + vis_rows {
            lines.push(Line::default());
        }
        lines.push(Line::default());
        lines.push(Line::from(Span::styled(
            truncate(&hint, col),
            theme::style_faint(),
        )));
    }
    if let Some(s) = status {
        lines.push(Line::from(Span::styled(
            truncate(&format!("  {s}"), col),
            if busy {
                Style::default().fg(theme::BLUE_100())
            } else {
                theme::style_faint()
            },
        )));
    }

    f.render_widget(
        Paragraph::new(lines).style(Style::default().bg(theme::SURFACE_2())),
        inner,
    );
    draw_picker_scrollbar(f, &mut hit, total, start, vis_rows);
    if let Some(m) = &mut app.plugin_picker {
        m.hit = hit;
    }
}

/// Stage 2 — masked key entry for the chosen provider.
fn draw_login_key(f: &mut Frame, app: &mut App, area: Rect) {
    let Some(m) = &app.login else { return };
    let provider = crate::providers::by_id(&m.provider_id)
        .copied()
        .unwrap_or(*crate::providers::default_provider());
    // A sidecar's hint takes two rows: the title already names it, and one
    // row cannot hold what it serves plus its env var at the modal's width.
    let hint_rows: u16 = if crate::providers::is_sidecar_provider(provider.id) {
        2
    } else {
        1
    };
    let want: u16 = hint_rows + if m.error.is_some() { 11 } else { 10 };
    let rect = fit_modal_rect(area, 64, want, 44, 8);
    f.render_widget(Clear, rect);
    f.render_widget(
        Block::default().style(Style::default().bg(theme::SURFACE_2())),
        rect,
    );
    let phase = modal_phase(app);
    let sidecar = crate::providers::is_sidecar_provider(provider.id);
    let jev_slot = m
        .jev_slot
        .as_ref()
        .and_then(|id| m.jev_slots.iter().find(|s| &s.id == id));
    let title = if let Some(slot) = jev_slot {
        format!(" ⚡ Jev · {} key ", slot.name)
    } else if sidecar {
        // Not an error and not the active model: a credential that lifts every
        // provider, so it gets its own framing rather than the generic key modal.
        format!(
            " ⚡ {} · {} ",
            provider.name,
            crate::providers::sidecar_role(provider.id).key_title
        )
    } else if m.fallback_key {
        format!(" ↻ {} · provider-scoped key ", provider.name)
    } else {
        format!(" 🔑 {} ", provider.name)
    };
    draw_modal_frame(
        f,
        rect,
        phase,
        theme::INDIGO(),
        &title,
        None,
        " ↵ save · Ctrl+V paste · PgUp/Dn scroll · esc/✕ back ",
    );
    let inner = modal_inner(rect);

    let field_w = (inner.width as usize).saturating_sub(4).max(8);
    let dots = m.buf.chars().count().min(field_w.saturating_sub(1));
    let mut field = "•".repeat(dots);
    if theme::blink_on(app.spinner_epoch.elapsed()) {
        field.push('▉');
    }
    let key_hint = if let Some(slot) = jev_slot {
        use crate::typesafe::residence::Residence;
        // Must agree with `client::api_key`: config and env are read before
        // the store, so a saved key only replaces a saved key.
        let read_first = slot.store_key_is_read(&app.cfg.typesafe);
        vec![
            format!("{} · {}", slot.name, slot.detail),
            match &slot.residence {
                Residence::Absent => {
                    "saved under this engine's own slot, isolated from the others".to_string()
                }
                other if read_first => format!("replaces the current {}", other.label()),
                other => format!(
                    "saved as a fallback - the current {} is read first and keeps winning",
                    other.label()
                ),
            },
        ]
    } else if sidecar {
        vec![
            format!(
                "{}, not your active model",
                crate::providers::sidecar_role(provider.id).serves
            ),
            format!("or set {} instead of saving a key", provider.env_key),
        ]
    } else if provider.id == "factory" {
        vec![
            "Factory API key (fk-…)  ·  optional".into(),
            "or sign in once with `droid` and leave this empty".into(),
        ]
    } else if provider.key_optional {
        vec![format!("{} API key  (optional for local)", provider.name)]
    } else {
        vec![format!(
            "{} API key  ·  env {}",
            provider.name, provider.env_key
        )]
    };
    let mut lines: Vec<Line> = key_hint
        .into_iter()
        .map(|hint| Line::from(Span::styled(format!("  {hint}"), theme::style_faint())))
        .collect();
    lines.extend([
        Line::default(),
        Line::from(vec![
            Span::raw("  ".to_string()),
            Span::styled(
                format!("{field:<field_w$}"),
                Style::default()
                    .fg(theme::BLUE_100())
                    .bg(theme::SURFACE())
                    .add_modifier(Modifier::BOLD),
            ),
        ]),
        Line::default(),
        Line::from(vec![
            Span::raw("  ".to_string()),
            Span::styled(
                format!("{} chars", m.buf.chars().count()),
                theme::style_faint(),
            ),
            Span::styled(
                if m.fallback_key {
                    "   ·   saved as this provider's selected credential".to_string()
                } else {
                    "   ·   stored only in ~/.nur/auth.json".to_string()
                },
                theme::style_faint(),
            ),
        ]),
        Line::from(vec![
            Span::raw("  ".to_string()),
            Span::styled(
                if provider.default_model.is_empty() {
                    format!("endpoint {}", provider.base_url)
                } else {
                    format!("model {}  ·  {}", provider.default_model, provider.base_url)
                },
                theme::style_faint(),
            ),
        ]),
    ]);
    if let Some(e) = &m.error {
        lines.push(Line::default());
        lines.push(Line::from(vec![
            Span::raw("  ".to_string()),
            Span::styled(truncate(e, field_w), theme::style_error()),
        ]));
    }
    draw_login_form(f, app, rect, lines);
}

/// The secret modal: name, masked value. Same chrome, field and type as the
/// `/login` key stage, so entering a credential looks the same everywhere.
fn draw_secret(f: &mut Frame, app: &mut App, area: Rect) {
    use super::app::{SecretField, SecretOrigin};
    let Some(m) = &app.secret else { return };
    let want: u16 = if m.error.is_some() { 13 } else { 12 };
    let rect = fit_modal_rect(area, 64, want, 44, 8);
    f.render_widget(Clear, rect);
    f.render_widget(
        Block::default().style(Style::default().bg(theme::SURFACE_2())),
        rect,
    );
    let phase = modal_phase(app);
    let (title, hint, footer) = match &m.origin {
        SecretOrigin::Command => (
            " 🔒 New secret ".to_string(),
            "set in every shell command · the model sees the name only".to_string(),
            " ↵ save · tab next field · Ctrl+V paste · esc/✕ cancel ",
        ),
        SecretOrigin::Pasted { kind, .. } => (
            format!(" 🔒 {kind} in your message "),
            "your message goes out with the name in its place".to_string(),
            " ↵ save and send · tab next field · esc/✕ back to editing ",
        ),
        SecretOrigin::Request { purpose, .. } => (
            " 🔒 The agent needs a secret ".to_string(),
            if purpose.is_empty() {
                "it gets the name back, never the value".to_string()
            } else {
                purpose.clone()
            },
            " ↵ save · Ctrl+V paste · esc/✕ decline ",
        ),
    };
    draw_modal_frame(f, rect, phase, theme::INDIGO(), &title, None, footer);
    let inner = modal_inner(rect);
    let label_w = 7usize.min(inner.width as usize / 3);
    let field_w = (inner.width as usize).saturating_sub(4 + label_w).max(1);
    let cursor = theme::blink_on(app.spinner_epoch.elapsed());
    let field_style = |focused: bool| {
        if focused {
            Style::default()
                .fg(theme::BLUE_100())
                .bg(theme::SURFACE())
                .add_modifier(Modifier::BOLD)
        } else {
            Style::default().fg(theme::FG()).bg(theme::SURFACE())
        }
    };
    let field_line = |label: &str, text: String, focused: bool| {
        let mut text = text;
        if focused && cursor {
            text.push('▉');
        }
        Line::from(vec![
            Span::styled(format!("  {label:<label_w$}"), theme::style_faint()),
            Span::styled(
                format!("{:<field_w$}", field_tail(&text, field_w)),
                field_style(focused),
            ),
        ])
    };
    let dots = "•".repeat(m.value.chars().count().min(field_w.saturating_sub(1)));
    let mut meta = format!(
        "{} chars  ·  stored only in ~/.nur/secrets.json",
        m.value.chars().count()
    );
    if m.replaces() {
        meta = format!(
            "{} chars  ·  replaces the saved ${}",
            m.value.chars().count(),
            m.name
        );
    }
    // Keep both fields reachable when a terminal is short. Decorative rows
    // yield space before fields or validation errors are allowed to clip.
    let compact = inner.height < 7;
    let name_row = if compact { 0 } else { 2 };
    let value_row = if compact { 1 } else { 4 };
    let mut lines: Vec<Line> = Vec::new();
    if !compact {
        lines.push(Line::from(Span::styled(
            format!(
                "  {}",
                truncate(&hint, inner.width.saturating_sub(4) as usize)
            ),
            theme::style_faint(),
        )));
        lines.push(Line::default());
    }
    lines.push(field_line(
        "name",
        m.name.clone(),
        m.field == SecretField::Name,
    ));
    if !compact {
        lines.push(Line::default());
    }
    lines.push(field_line("value", dots, m.field == SecretField::Value));
    if !compact {
        lines.push(Line::default());
        lines.push(Line::from(Span::styled(
            format!(
                "  {}",
                truncate(&meta, inner.width.saturating_sub(4) as usize)
            ),
            theme::style_faint(),
        )));
    }
    if let Some(e) = &m.error {
        lines.push(Line::default());
        lines.push(Line::from(vec![
            Span::raw("  ".to_string()),
            Span::styled(truncate(e, field_w + label_w), theme::style_error()),
        ]));
    }
    let row = |i: u16| Rect::new(inner.x, inner.y + i, inner.width, 1);
    if let Some(m) = &mut app.secret {
        m.hit = super::app::SecretHit {
            frame: rect,
            close: Rect::new(rect.right().saturating_sub(5), rect.y, 3, 1),
            name_row: row(name_row),
            value_row: row(value_row),
            // The footer's save label is an action, just like Enter.
            save: Rect::new(rect.x + 5, rect.bottom().saturating_sub(1), 4, 1),
        };
    }
    f.render_widget(
        Paragraph::new(lines).style(Style::default().bg(theme::SURFACE_2())),
        inner,
    );
}

/// Stage 3 (OpenAI-compatible only) — optional base-URL override. Prefilled
/// with the default host; ↵ accepts, edit to point at a custom endpoint.
fn draw_login_baseurl(f: &mut Frame, app: &mut App, area: Rect) {
    let Some(m) = &app.login else { return };
    let provider = crate::providers::by_id(&m.provider_id)
        .copied()
        .unwrap_or(*crate::providers::default_provider());
    let want: u16 = if m.error.is_some() { 12 } else { 11 };
    let rect = fit_modal_rect(area, 72, want, 48, 8);
    f.render_widget(Clear, rect);
    f.render_widget(
        Block::default().style(Style::default().bg(theme::SURFACE_2())),
        rect,
    );
    let phase = modal_phase(app);
    draw_modal_frame(
        f,
        rect,
        phase,
        theme::INDIGO(),
        &format!(" 🌐 {} · endpoint ", provider.name),
        None,
        " ↵ accept · Ctrl+V paste · PgUp/Dn scroll · esc/✕ back ",
    );
    let inner = modal_inner(rect);
    let field_w = (inner.width as usize).saturating_sub(4).max(8);

    let mut field: String = m.buf.chars().collect();
    if theme::blink_on(app.spinner_epoch.elapsed()) {
        field.push('▉');
    }
    let shown = field_tail(&field, field_w);
    let mut lines: Vec<Line> = vec![
        Line::from(Span::styled(
            format!(
                "  {} base URL  ·  OpenAI-compatible endpoint",
                provider.name
            ),
            theme::style_faint(),
        )),
        Line::default(),
        Line::from(vec![
            Span::raw("  ".to_string()),
            Span::styled(
                format!("{shown:<field_w$}"),
                Style::default()
                    .fg(theme::BLUE_100())
                    .bg(theme::SURFACE())
                    .add_modifier(Modifier::BOLD),
            ),
        ]),
        Line::default(),
        Line::from(vec![
            Span::raw("  ".to_string()),
            Span::styled(
                format!("default {}", provider.base_url),
                theme::style_faint(),
            ),
        ]),
        Line::from(vec![
            Span::raw("  ".to_string()),
            Span::styled(
                "↵ at the default = no override  ·  saved to config".to_string(),
                theme::style_faint(),
            ),
        ]),
    ];
    if let Some(e) = &m.error {
        lines.push(Line::default());
        lines.push(Line::from(vec![
            Span::raw("  ".to_string()),
            Span::styled(truncate(e, field_w), theme::style_error()),
        ]));
    }
    draw_login_form(f, app, rect, lines);
}

// ── sessions picker (`/sessions` · `/resume`) ────────────────────
// Thick custom frame, rotating border accents + entry separators, entry-stable scroll.
fn draw_session_picker(f: &mut Frame, app: &mut App, area: Rect) {
    if app.picker.is_none() {
        return;
    }
    let phase = (app.spinner_epoch.elapsed().as_millis() / theme::SPINNER_MS) as usize;
    let spin = theme::SPINNER[phase % theme::SPINNER.len()];

    // Snapshot list data so we can mutate picker hit/scroll freely.
    let (total, this_cwd_only, foreign_only, mut sel, mut start) = {
        let p = app.picker.as_ref().unwrap();
        let total = p.visible().len();
        (total, p.this_cwd_only, p.foreign_only, p.idx, p.scroll)
    };

    let rect = picker_rect(area, 82, total, 3, 0);
    f.render_widget(Clear, rect);
    f.render_widget(
        Block::default().style(Style::default().bg(theme::SURFACE_2())),
        rect,
    );

    let scope_label = if this_cwd_only { "here" } else { "all" };
    // Two windows, one modal: `c` switches between them, so each footer names
    // the *other* one.
    let (title, footer) = if foreign_only {
        (
            format!(" {spin}  takeover · import  ·  {total} "),
            " ↑↓/wheel  ·  ↵ import & resume  ·  tab scope  ·  c sessions  ·  esc/✕ ",
        )
    } else {
        (
            format!(" {spin}  sessions  ·  {total} "),
            " ↑↓/wheel  ·  ↵ open  ·  tab scope  ·  c takeover  ·  esc/✕ ",
        )
    };
    // Both windows default to every workspace and narrow with Tab.
    let right = Some(scope_label);
    draw_modal_frame(f, rect, phase, theme::NUR_GOLD(), &title, right, footer);

    let pad = 2u16;
    let inner = Rect {
        x: rect.x.saturating_add(pad),
        y: rect.y.saturating_add(pad),
        width: rect.width.saturating_sub(pad * 2),
        height: rect.height.saturating_sub(pad * 2),
    };

    let close = Rect {
        x: rect.x + rect.width.saturating_sub(5),
        y: rect.y,
        width: 3,
        height: 1,
    };
    let scope = Rect {
        x: close.x.saturating_sub(8),
        y: rect.y,
        width: 7,
        height: 1,
    };

    let mut hit = super::app::PickerHit {
        frame: rect,
        close,
        body: inner,
        scope,
        rows: Vec::new(),
        rail: Rect::default(),
    };

    if total == 0 {
        let (empty, hint) = if foreign_only {
            (
                "  no Claude/Codex/Cursor/Grok sessions  ·  ",
                "tab scope · c sessions",
            )
        } else {
            ("  nothing here  ·  ", "tab scope · c takeover")
        };
        f.render_widget(
            Paragraph::new(Line::from(vec![
                Span::styled(empty.to_string(), theme::style_faint()),
                Span::styled(hint.to_string(), theme::style_tool()),
            ]))
            .style(Style::default().bg(theme::SURFACE_2())),
            inner,
        );
        if let Some(p) = &mut app.picker {
            p.hit = hit;
            p.vis_page = 1;
        }
        return;
    }

    const CONTENT: usize = 2;
    const SEP: usize = 1;
    let stride = CONTENT + SEP;
    let body_h = inner.height as usize;
    let vis_rows = (body_h / stride).max(1);

    if let Some(p) = &mut app.picker {
        p.vis_page = vis_rows;
        p.clamp_scroll();
        sel = p.idx;
        start = p.scroll;
    }

    let col_w = (inner.width as usize).saturating_sub(4).max(20);
    let rows_snapshot: Vec<super::app::SessionRow> = app
        .picker
        .as_ref()
        .unwrap()
        .visible()
        .into_iter()
        .cloned()
        .collect();

    let mut lines: Vec<Line> = Vec::new();
    for (drawn, (i, r)) in rows_snapshot
        .iter()
        .enumerate()
        .skip(start)
        .take(vis_rows)
        .enumerate()
    {
        let selected = i == sel;
        let bg = if selected {
            theme::NUR_GOLD()
        } else {
            theme::SURFACE_2()
        };
        let prompt_fg = if selected { theme::BG() } else { theme::FG() };
        let meta_fg = if selected {
            theme::BLUE_100()
        } else {
            theme::FAINT()
        };
        let marker = if selected { "❯ " } else { "  " };

        let row_y = inner.y + (drawn as u16 * stride as u16);
        if row_y + 1 < inner.y + inner.height {
            hit.rows.push((
                i,
                Rect {
                    x: inner.x,
                    y: row_y,
                    width: inner.width,
                    height: CONTENT as u16,
                },
            ));
        }

        let mut prow: Vec<Span> = vec![Span::styled(
            marker.to_string(),
            Style::default()
                .fg(if selected {
                    theme::BG()
                } else {
                    theme::NUR_GOLD()
                })
                .bg(bg)
                .add_modifier(Modifier::BOLD),
        )];
        // Category tag for chagent imports (Claude/Codex/Cursor/Grok).
        let tag_w = if r.is_foreign() {
            let tag = format!("{} ", crate::agent::chagent::tool_label(&r.source));
            let w = tag.chars().count();
            prow.push(Span::styled(
                tag,
                Style::default()
                    .fg(if selected { theme::BG() } else { theme::WARN() })
                    .bg(bg)
                    .add_modifier(Modifier::BOLD),
            ));
            w
        } else {
            0
        };
        prow.push(Span::styled(
            truncate(&r.preview, col_w.saturating_sub(tag_w)),
            Style::default()
                .fg(prompt_fg)
                .bg(bg)
                .add_modifier(if selected {
                    Modifier::BOLD
                } else {
                    Modifier::empty()
                }),
        ));
        lines.push(Line::from(prow));

        let short = &r.id[..8.min(r.id.len())];
        let place = if this_cwd_only {
            String::new()
        } else {
            format!("  ·  {}", image_cell_caption_path(&r.cwd))
        };
        let here = if r.here && !this_cwd_only {
            "  ·  here"
        } else {
            ""
        };
        let meta = if r.is_foreign() {
            // Not yet imported — no native msg/token/cost stats exist.
            format!(
                "    {}  ·  ↵ imports into a nur session{place}  ·  {short}",
                r.when,
            )
        } else {
            let cost = if r.cost > 0.0 {
                format!("  ·  ${:.3}", r.cost)
            } else {
                String::new()
            };
            format!(
                "    {}  ·  {} msgs  ·  {} tok{cost}{place}{here}  ·  {short}",
                r.when,
                r.messages,
                fmt_num(r.tokens),
            )
        };
        lines.push(Line::from(Span::styled(
            truncate(&meta, col_w + 2),
            Style::default().fg(meta_fg).bg(bg),
        )));
        lines.push(picker_separator_line(inner.width as usize, phase, i));
    }

    f.render_widget(
        Paragraph::new(lines).style(Style::default().bg(theme::SURFACE_2())),
        inner,
    );

    draw_picker_scrollbar(f, &mut hit, total, start, vis_rows);
    if let Some(p) = &mut app.picker {
        p.hit = hit;
    }
}

// ── update-available modal (parity with session/login/model pickers + click-to-peek) ──
fn draw_update_modal(f: &mut Frame, app: &mut App, area: Rect) {
    let Some(modal) = &app.update_modal else {
        return;
    };
    let phase = modal_phase(app);
    let current = modal.current.clone();
    let remote = modal.remote.clone();

    // Modal size: similar to login picker, with parity chrome
    let rect = fit_modal_rect(area, 64, 12, 48, 8);
    f.render_widget(Clear, rect);
    f.render_widget(
        Block::default().style(Style::default().bg(theme::SURFACE_2())),
        rect,
    );

    let title = " Update available ";
    let right = Some(remote.as_str());
    let footer = " ↵ update now · esc dismiss · outside/✕ close ";
    draw_modal_frame(f, rect, phase, theme::NUR_GOLD(), title, right, footer);

    let pad = 2u16;
    let inner = Rect {
        x: rect.x.saturating_add(pad),
        y: rect.y.saturating_add(pad),
        width: rect.width.saturating_sub(pad * 2),
        height: rect.height.saturating_sub(pad * 2),
    };

    let close = Rect {
        x: rect.x + rect.width.saturating_sub(5),
        y: rect.y,
        width: 3,
        height: 1,
    };

    let update_btn = Rect {
        x: inner.x,
        y: inner.y + inner.height.saturating_sub(2),
        width: inner.width.min(18),
        height: inner.height.min(1),
    };

    // Save hit-test geometry
    if let Some(u) = &mut app.update_modal {
        u.hit = super::app::UpdateHit {
            frame: rect,
            close,
            update_btn,
        };
    }

    // Content
    let mut lines: Vec<Line> = Vec::new();
    lines.push(Line::default());
    lines.push(Line::from(vec![
        Span::styled("  Current: ".to_string(), theme::style_faint()),
        Span::styled(
            format!("v{current}"),
            Style::default()
                .fg(theme::FG())
                .add_modifier(Modifier::BOLD),
        ),
        Span::styled("  →  ".to_string(), theme::style_faint()),
        Span::styled(
            format!("v{remote}"),
            Style::default()
                .fg(theme::NUR_GOLD())
                .add_modifier(Modifier::BOLD),
        ),
    ]));
    lines.push(Line::default());
    lines.push(Line::from(Span::styled(
        "  A new version was installed in the background.".to_string(),
        theme::style_status(),
    )));
    lines.push(Line::from(Span::styled(
        "  Restart to apply, or press Enter to update now.".to_string(),
        theme::style_faint(),
    )));
    lines.push(Line::default());
    let button = Line::from(vec![Span::styled(
        "  ▶ Update now  ",
        Style::default()
            .fg(theme::NUR_GOLD())
            .bg(theme::SURFACE_2())
            .add_modifier(Modifier::BOLD | Modifier::UNDERLINED),
    )]);
    // Render inner
    f.render_widget(
        Paragraph::new(lines).style(Style::default().bg(theme::SURFACE_2())),
        Rect::new(
            inner.x,
            inner.y,
            inner.width,
            inner.height.saturating_sub(2),
        ),
    );
    f.render_widget(Paragraph::new(button), update_btn);
}

/// Thick double-line frame with a traveling border accent (phase).
/// Shared ornate modal chrome (double border, traveling accent, inner hairline,
/// title + footer). Every dialog in the TUI is drawn through this so the picker,
/// command palette, and approval modal share one look. `hue` tints the border
/// (per-tool colour for approvals, Meta blue elsewhere); `right_label` draws the
/// `[label]` cluster used by sessions. Dialogs advertising ✕ get a visible close button.
fn draw_modal_frame(
    f: &mut Frame,
    rect: Rect,
    phase: usize,
    hue: Color,
    title: &str,
    right_label: Option<&str>,
    footer: &str,
) {
    let phase = if theme::reduced_motion() { 0 } else { phase };
    let buf = f.buffer_mut();
    let border = Style::default().fg(hue).bg(theme::SURFACE_2());
    // Traveling accent head cycles the aurora ring so every modal edge shimmers.
    let accent = Style::default()
        .fg(theme::aurora_at(phase as f64 / 40.0))
        .bg(theme::SURFACE_2())
        .add_modifier(Modifier::BOLD);
    let dim = Style::default().fg(theme::BORDER()).bg(theme::SURFACE_2());
    let title_s = Style::default()
        .fg(hue)
        .bg(theme::SURFACE_2())
        .add_modifier(Modifier::BOLD);
    let mute = Style::default().fg(theme::MUTED()).bg(theme::SURFACE_2());

    let x0 = rect.x;
    let y0 = rect.y;
    let x1 = rect.x + rect.width.saturating_sub(1);
    let y1 = rect.y + rect.height.saturating_sub(1);
    if rect.width < 6 || rect.height < 4 {
        return;
    }

    // Corners (thick double)
    buf[(x0, y0)].set_char('╔').set_style(border);
    buf[(x1, y0)].set_char('╗').set_style(border);
    buf[(x0, y1)].set_char('╚').set_style(border);
    buf[(x1, y1)].set_char('╝').set_style(border);

    // Perimeter length for traveling accent
    let top_len = rect.width.saturating_sub(2) as usize;
    let side_len = rect.height.saturating_sub(2) as usize;
    let peri = top_len
        .saturating_mul(2)
        .saturating_add(side_len.saturating_mul(2))
        .max(1);
    let head = phase % peri;

    // Top / bottom edges
    for i in 0..top_len {
        let x = x0 + 1 + i as u16;
        let on = i == head || i == (head + peri / 3) % peri;
        let st = if on { accent } else { border };
        buf[(x, y0)].set_char('═').set_style(st);
        let bi = top_len + side_len + (top_len - 1 - i);
        let on_b = bi % peri == head || bi % peri == (head + peri / 3) % peri;
        buf[(x, y1)]
            .set_char('═')
            .set_style(if on_b { accent } else { border });
    }
    // Sides
    for i in 0..side_len {
        let y = y0 + 1 + i as u16;
        let ri = top_len + i;
        let li = top_len + side_len + top_len + (side_len - 1 - i);
        let on_r = ri % peri == head;
        let on_l = li % peri == head;
        buf[(x1, y)]
            .set_char('║')
            .set_style(if on_r { accent } else { border });
        buf[(x0, y)]
            .set_char('║')
            .set_style(if on_l { accent } else { border });
    }

    // Inner hairline (thicker feel)
    if rect.width > 4 && rect.height > 4 {
        let ix0 = x0 + 1;
        let iy0 = y0 + 1;
        let ix1 = x1 - 1;
        let iy1 = y1 - 1;
        buf[(ix0, iy0)].set_char('┌').set_style(dim);
        buf[(ix1, iy0)].set_char('┐').set_style(dim);
        buf[(ix0, iy1)].set_char('└').set_style(dim);
        buf[(ix1, iy1)].set_char('┘').set_style(dim);
        for x in (ix0 + 1)..ix1 {
            buf[(x, iy0)].set_char('─').set_style(dim);
            buf[(x, iy1)].set_char('─').set_style(dim);
        }
        for y in (iy0 + 1)..iy1 {
            buf[(ix0, y)].set_char('│').set_style(dim);
            buf[(ix1, y)].set_char('│').set_style(dim);
        }
    }

    // Use terminal-cell widths for emoji / wide glyphs; labels cannot overwrite close.
    let show_close = footer.contains('✕') || right_label.is_some();
    let close_x = rect.right().saturating_sub(if show_close { 5 } else { 2 });
    let right = right_label
        .map(|label| format!(" [{label}] "))
        .unwrap_or_default();
    let right_width = UnicodeWidthStr::width(right.as_str()) as u16;
    let right_x = close_x.saturating_sub(right_width).max(x0 + 2);
    buf.set_stringn(
        x0 + 2,
        y0,
        title,
        right_x.saturating_sub(x0 + 2) as usize,
        title_s,
    );
    buf.set_stringn(
        right_x,
        y0,
        &right,
        close_x.saturating_sub(right_x) as usize,
        mute,
    );
    if show_close {
        buf.set_stringn(
            close_x,
            y0,
            " ✕ ",
            3,
            Style::default()
                .fg(theme::ERROR())
                .bg(theme::SURFACE_2())
                .add_modifier(Modifier::BOLD),
        );
    }
    buf.set_stringn(
        x0 + 2,
        y1,
        footer,
        rect.width.saturating_sub(4) as usize,
        Style::default().fg(theme::FAINT()).bg(theme::SURFACE_2()),
    );
}

/// The content rect inside a `draw_modal_frame` (2-cell padding, matching the picker).
/// Row rects for the prompt context menu, clamped to what actually fits.
///
/// `Frame::render_widget` does not clip — a rect below the buffer panics inside
/// `Paragraph`'s renderer. On a short terminal `modal_inner` collapses to zero
/// height while its `y` still sits near the bottom of the frame, so the row loop
/// has to be bounded by the available height rather than by the number of
/// actions. Dropping rows that do not fit is right: the menu is unusable at that
/// size anyway, and a truncated menu beats a crash.
fn ctx_menu_row_rects(frame: Rect) -> Vec<Rect> {
    let inner = modal_inner(frame);
    if inner.width == 0 {
        return Vec::new();
    }
    let rows = (inner.height as usize).min(super::app::CTX_ACTIONS.len());
    (0..rows)
        .map(|i| Rect::new(inner.x, inner.y + i as u16, inner.width, 1))
        .collect()
}

fn modal_inner(rect: Rect) -> Rect {
    let pad = 2u16;
    Rect {
        x: rect.x.saturating_add(pad),
        y: rect.y.saturating_add(pad),
        width: rect.width.saturating_sub(pad * 2),
        height: rect.height.saturating_sub(pad * 2),
    }
}

fn selection_window_start(count: usize, selected: usize, page: usize) -> usize {
    selected
        .saturating_add(1)
        .saturating_sub(page.max(1))
        .min(count.saturating_sub(page.max(1)))
}

/// Content-sized list dialogs use available height without leaving empty fixed panels.
fn picker_rect(area: Rect, width: u16, count: usize, stride: usize, extra: usize) -> Rect {
    let content = count
        .max(1)
        .saturating_mul(stride)
        .saturating_add(extra + 4);
    let height = content.min(u16::MAX as usize) as u16;
    fit_modal_rect(area, width, height, 36, 8)
}

/// Colours for one scrollbar rail: thumb, track and the cell background.
struct RailPalette {
    thumb: Color,
    track: Color,
    bg: Color,
}

/// Paint one rail cell from its subcell coverage. The thumb's bottom edge is
/// an inverted cell (background glyph over thumb colour) so both edges land
/// on exact eighths; see [`ScrollMetrics::glyph`].
fn paint_rail_cell(
    buf: &mut ratatui::buffer::Buffer,
    x: u16,
    y: u16,
    glyph: Option<super::scrollbar::Glyph>,
    p: &RailPalette,
) {
    let cell = &mut buf[(x, y)];
    match glyph {
        Some(g) if g.inverted => {
            cell.set_char(g.ch)
                .set_style(Style::default().fg(p.bg).bg(p.thumb));
        }
        Some(g) => {
            cell.set_char(g.ch)
                .set_style(Style::default().fg(p.thumb).bg(p.bg));
        }
        None => {
            cell.set_char('│')
                .set_style(Style::default().fg(p.track).bg(p.bg));
        }
    }
}

/// Proportional rail in a modal's inner frame, outside the row click targets.
/// Same fractional thumb as the transcript so every scrollbar in the TUI reads
/// the same; publishes `hit.rail` so a press or drag on it scrolls the list
/// (see `App::modal_rail_mouse`).
fn draw_picker_scrollbar(
    f: &mut Frame,
    hit: &mut super::app::PickerHit,
    total: usize,
    start: usize,
    page: usize,
) {
    hit.rail = Rect::default();
    if total <= page || hit.rows.is_empty() || hit.frame.width < 6 {
        return;
    }
    let first = hit.rows.first().unwrap().1.y;
    let last = hit
        .rows
        .last()
        .unwrap()
        .1
        .bottom()
        .min(hit.frame.bottom().saturating_sub(2));
    let height = last.saturating_sub(first);
    if height == 0 {
        return;
    }
    let x = hit.frame.right() - 2;
    hit.rail = Rect::new(x, first, 1, height);
    let metrics = ScrollMetrics::new(total, page, start, height);
    let palette = RailPalette {
        thumb: theme::dim(theme::NUR_GOLD(), 0.2),
        track: theme::dim(theme::BORDER(), 0.3),
        bg: theme::SURFACE_2(),
    };
    for row in 0..height {
        paint_rail_cell(
            f.buffer_mut(),
            x,
            first + row,
            metrics.glyph(row as usize),
            &palette,
        );
    }
}

/// Fit a modal inside the current terminal, relaxing its preferred minimums
/// when the window is smaller than the design target. Every overlay must stay
/// inside the frame so a resize immediately produces a visible, usable modal.
fn fit_modal_rect(area: Rect, desired_w: u16, desired_h: u16, min_w: u16, min_h: u16) -> Rect {
    let max_w = area.width.saturating_sub(2).max(1).min(area.width);
    let max_h = area.height.saturating_sub(2).max(1).min(area.height);
    let width = desired_w.min(max_w).max(min_w.min(max_w));
    let height = desired_h.min(max_h).max(min_h.min(max_h));
    Rect {
        x: area.x + area.width.saturating_sub(width) / 2,
        y: area.y + area.height.saturating_sub(height) / 2,
        width,
        height,
    }
}

fn constrain_rect(area: Rect, rect: Rect) -> Rect {
    let max_w = area.width.saturating_sub(2).max(1).min(area.width);
    let max_h = area.height.saturating_sub(2).max(1).min(area.height);
    let width = rect.width.min(max_w);
    let height = rect.height.min(max_h);
    Rect {
        x: rect.x.max(area.x).min(area.right().saturating_sub(width)),
        y: rect.y.max(area.y).min(area.bottom().saturating_sub(height)),
        width,
        height,
    }
}

/// Modal animation phase (drives the traveling border accent), shared by all dialogs.
fn modal_phase(app: &App) -> usize {
    (app.spinner_epoch.elapsed().as_millis() / theme::SPINNER_MS) as usize
}

/// Soft rotating separator between session rows.
fn picker_separator_line(width: usize, phase: usize, row_i: usize) -> Line<'static> {
    if width == 0 {
        return Line::default();
    }
    let glyphs = ['·', '─', '·', '·', '─', '·'];
    let mut s = String::with_capacity(width);
    s.push_str("  ");
    let w = width.saturating_sub(2);
    for i in 0..w {
        let g = glyphs[(i + phase + row_i * 2) % glyphs.len()];
        s.push(g);
    }
    Line::from(Span::styled(
        s,
        Style::default().fg(theme::BORDER()).bg(theme::SURFACE_2()),
    ))
}

/// Size the per-cell wrap cache to the transcript, keeping what is still valid.
///
/// Only a **width** change invalidates everything - wrapping is width-bound. A
/// length change must not: cells are appended several times a second during a
/// turn (every tool start/end, thought, message, note), and clearing on length
/// meant the entire transcript was re-wrapped and re-rendered each time, a
/// hitch that grew with session length rather than staying flat.
///
/// Growing in place is safe because the per-cell key check downstream forces a
/// recompute for any index whose content no longer matches - including every
/// index that shifted after a removal.
fn fit_wrap_cache(
    cached_width: &mut u16,
    keys: &mut Vec<u64>,
    parts: &mut Vec<Vec<Line<'static>>>,
    inner_w: u16,
    cells_len: usize,
) {
    if *cached_width != inner_w {
        *cached_width = inner_w;
        keys.clear();
        parts.clear();
    }
    keys.resize(cells_len, 0);
    parts.resize_with(cells_len, Vec::new);
}

fn visible_rows(top: usize, height: usize, total: usize) -> std::ops::Range<usize> {
    top.min(total)..top.saturating_add(height).min(total)
}

fn compact_tool_line(
    name: &str,
    args: &str,
    duration: Option<Duration>,
    width: usize,
    out: &mut Vec<Line<'static>>,
) {
    let time = duration.map(theme::fmt_duration).unwrap_or_default();
    let suffix = format!(" · {time} · click to peek");
    let available = width.saturating_sub(name.len() + suffix.len() + 6);
    out.push(Line::from(vec![
        Span::styled("▸ ", Style::default().fg(theme::dim(theme::FG(), 0.2))),
        Span::styled("✓ ", theme::style_success()),
        Span::styled(name.to_string(), Style::default().fg(theme::FG())),
        Span::styled(
            format!(" {}", truncate(&summarize_args(name, args), available)),
            Style::default().fg(theme::dim(theme::FG(), 0.2)),
        ),
        Span::styled(suffix, Style::default().fg(theme::dim(theme::FG(), 0.2))),
    ]));
}

// ── transcript ─────────────────────────────────────────────────────────────
fn draw_transcript(f: &mut Frame, app: &mut App, area: Rect) {
    // Wide scrollbar rail (2 cols) so drag is easy to grab.
    let sb_w: u16 = 2;
    // Every card's frame takes an edge and a padding column on each side, then
    // the rail. Rows wrap to exactly the content width between the frames;
    // the frames are painted around it afterwards (`cards`).
    let inner_w = area.width.saturating_sub(sb_w + 2 * cards::SIDE).max(10);
    // Spinner frame bucket so animated cells re-wrap only when the glyph changes.
    let spin_i = (app.spinner_epoch.elapsed().as_millis() / theme::SPINNER_MS) as u64;
    // Per-cell wrap cache: finished rows are stable; live thinking/tools/stream
    // only recompute when content or spinner frame changes.
    let palette = (theme::current(), theme::transparent());
    if app.wrap_cache_palette != Some(palette) {
        app.wrap_cache_palette = Some(palette);
        app.wrap_cache_keys.clear();
        app.wrap_cache_parts.clear();
        app.wrap_cache_links.clear();
        app.wrap_cache_frames.clear();
        app.prose_cache_keys.clear();
        app.prose_cache_parts.clear();
    }
    // Prose is laid out against the width too (tables fit it), so a resize
    // must rebuild it, not just re-wrap it.
    if app.wrap_cache_width != inner_w {
        app.prose_cache_keys.clear();
        app.prose_cache_parts.clear();
    }
    fit_wrap_cache(
        &mut app.wrap_cache_width,
        &mut app.wrap_cache_keys,
        &mut app.wrap_cache_parts,
        inner_w,
        app.cells.len(),
    );

    app.wrap_cache_links.resize_with(app.cells.len(), Vec::new);
    app.wrap_cache_frames
        .resize(app.cells.len(), cards::CardFrame::default());
    app.prose_cache_keys.resize(app.cells.len(), 0);
    app.prose_cache_parts.resize_with(app.cells.len(), Vec::new);
    // Cache finished cell layout, then index rows without cloning styled text.
    // Only visible rows need link discovery, filesystem checks and hit testing.
    let mut row_index = super::row_index::RowIndex::default();
    let mut prompts = Vec::new();
    let mut prompt_cells = Vec::new();
    let mut current = None;
    let mut plain_dirty = app.plain_lines.is_empty();
    let content_changed = app.wrap_cache_revision != app.transcript_revision;
    #[cfg(feature = "image-peek")]
    let latex_changed = {
        let generation = super::latex::cache_revision();
        let changed = app.wrap_cache_latex != generation;
        app.wrap_cache_latex = generation;
        changed
    };
    #[cfg(not(feature = "image-peek"))]
    let latex_changed = false;
    // An inline image finished rendering (or the picker arrived): the cells
    // that draw images re-wrap from their reserved rows to the pixels.
    // Only cells still showing a reserved block re-wrap when a render lands
    // (a finished picture keeps its rows even after the cache evicts it), so
    // a long session's pictures cannot keep each other decoding; every
    // picture cell re-wraps when the inline settings change.
    #[cfg(feature = "image-peek")]
    let (images_changed, image_settings_changed) = {
        let generation = crate::terminal_image::cache_revision();
        let settings = crate::terminal_image::settings_revision();
        let changed = (
            app.wrap_cache_images != generation,
            app.wrap_cache_image_settings != settings,
        );
        app.wrap_cache_images = generation;
        app.wrap_cache_image_settings = settings;
        changed
    };
    #[cfg(not(feature = "image-peek"))]
    let (images_changed, image_settings_changed) = (false, false);
    let content_changed = content_changed || latex_changed;
    app.wrap_cache_revision = app.transcript_revision;
    for (cell_idx, cell) in app.cells.iter().enumerate() {
        if matches!(cell, Cell::Image { queued: true, .. }) {
            continue;
        }
        if let Cell::User(text) = cell {
            if !prompts.is_empty() {
                let row = row_index.len();
                row_index.push(None, 1, Some(prompts.len()), 0);
                if plain_dirty || row >= app.plain_lines.len() {
                    app.plain_lines.truncate(row);
                    app.plain_lines.push(String::new());
                }
            }
            prompts.push(text);
            prompt_cells.push(cell_idx);
            current = Some(prompts.len() - 1);
        }
        let first_row = row_index.len();
        let animated = matches!(
            cell,
            Cell::Banner
                | Cell::Assistant {
                    streaming: true,
                    ..
                }
                | Cell::Thinking { active: true, .. }
                | Cell::Tool { ok: None, .. }
                | Cell::Graph { live: true, .. }
                | Cell::Swarm { .. }
                | Cell::Queued { .. }
                | Cell::Resume { settled: None, .. }
        );
        let mut key = if content_changed
            || animated
            || app.wrap_cache_keys.get(cell_idx).copied().unwrap_or(0) == 0
        {
            cell_wrap_key(cell, spin_i, &app.session_id)
        } else {
            app.wrap_cache_keys[cell_idx]
        };
        if app.startup_pending() && matches!(cell, Cell::Queued { .. }) {
            key ^= 0x1f43_dba8_096e_7201;
        }
        let latex_refresh = (latex_changed
            && matches!(cell, Cell::Assistant { text, .. }
            if text.contains("$$") || text.contains("\\[")))
            || (draws_inline_images(cell)
                && (image_settings_changed
                    || (images_changed
                        && app
                            .wrap_cache_parts
                            .get(cell_idx)
                            .is_some_and(|parts| parts.iter().any(is_reserved_row)))));
        // A tool joining or leaving a tool run moves its frame edges without
        // changing its content.
        let (top, bottom) = cards::edges(&app.cells, cell_idx);
        let cached = app.wrap_cache_frames[cell_idx];
        let need = latex_refresh
            || (cached.top, cached.bottom) != (top, bottom)
            || app.wrap_cache_keys.get(cell_idx).copied() != Some(key)
            || app
                .wrap_cache_parts
                .get(cell_idx)
                .map(|p| p.is_empty() && key != 0)
                .unwrap_or(true);
        if need {
            let old_rows = app.wrap_cache_parts[cell_idx].len();
            let (mut w, mut links) = if matches!(
                cell,
                Cell::Assistant {
                    streaming: false,
                    ..
                }
            ) {
                if latex_refresh || app.prose_cache_keys[cell_idx] != key {
                    let mut source = Vec::new();
                    cell_lines(app, cell, cell_idx, inner_w as usize, &mut source);
                    app.prose_cache_keys[cell_idx] = key;
                    app.prose_cache_parts[cell_idx] = source;
                }
                wrap::wrap_lines_with_links(&app.prose_cache_parts[cell_idx], inner_w)
            } else {
                let mut cell_out = Vec::new();
                cell_lines(app, cell, cell_idx, inner_w as usize, &mut cell_out);
                app.prose_cache_keys[cell_idx] = 0;
                app.prose_cache_parts[cell_idx].clear();
                wrap::wrap_lines_with_links(&cell_out, inner_w)
            };
            app.wrap_cache_frames[cell_idx] = if cards::is_framed(cell) {
                cards::fit_rows(&mut w, &mut links, top, bottom);
                cards::CardFrame {
                    hue: cards::frame_hue(cell),
                    top,
                    bottom,
                }
            } else {
                cards::CardFrame::default()
            };
            app.wrap_cache_links[cell_idx] = links;
            if old_rows != w.len() || first_row + w.len() > app.plain_lines.len() {
                plain_dirty = true;
            } else if !plain_dirty {
                // A color/spinner change must not invalidate every finished row.
                for (plain, styled) in app.plain_lines[first_row..first_row + w.len()]
                    .iter_mut()
                    .zip(&w)
                {
                    let next = line_to_plain(styled);
                    if *plain != next {
                        *plain = next;
                    }
                }
            }
            if let Some(slot) = app.wrap_cache_parts.get_mut(cell_idx) {
                *slot = w;
            }
            if let Some(k) = app.wrap_cache_keys.get_mut(cell_idx) {
                *k = key;
            }
        }
        let lines = &app.wrap_cache_parts[cell_idx];
        row_index.push(
            Some(cell_idx),
            lines.len(),
            current,
            if matches!(cell, Cell::User(_)) { 3 } else { 0 },
        );
        if plain_dirty || row_index.len() > app.plain_lines.len() {
            app.plain_lines.truncate(first_row);
            app.plain_lines.extend(lines.iter().map(line_to_plain));
        }
    }
    app.plain_lines.truncate(row_index.len());
    let total = row_index.len();
    let viewport = area.height;

    // The body always fills the viewport; the sticky prompt banner is a pure
    // overlay on its first STICKY_H rows. Scroll range, line↔row mapping and
    // scrollbar geometry therefore never change as the banner comes and goes,
    // which is what kept the thumb jumping two rows mid-drag when the body
    // used to shrink to make room for it.
    const STICKY_H: u16 = 2;
    let body_y = area.y;
    let body_h = viewport;

    // Publish metrics for PageUp/Home + scrollbar drag.
    app.view_h = body_h;
    app.view_total = total;

    let max_scroll = total.saturating_sub(body_h as usize);
    // Scrolled back to read, the top row keeps its text while output streams
    // in below or a card above reflows: the offset from the bottom grows by
    // whatever arrived. Only a reader who has not scrolled since the last
    // frame is held - the wheel, keys and their glide move the view freely.
    if let Some(anchor) = app.scroll_anchor.take() {
        if app.scroll_from_bottom > 0 && app.scroll_from_bottom == anchor.scroll_from_bottom {
            if let Some(row) = super::row_index::settle(&row_index, &app.plain_lines, &anchor) {
                let held = max_scroll.saturating_sub(row.min(max_scroll));
                if held != app.scroll_from_bottom {
                    let shift = held as isize - app.scroll_from_bottom as isize;
                    app.scroll_target = (app.scroll_target as isize + shift).max(0) as usize;
                    app.scroll_from_bottom = held;
                }
            }
        }
    }
    if app.scroll_from_bottom > max_scroll {
        app.scroll_from_bottom = max_scroll;
    }
    let top = max_scroll.saturating_sub(app.scroll_from_bottom);
    app.transcript_top = top;
    app.scroll_anchor = (app.scroll_from_bottom > 0)
        .then(|| row_index.anchor_at(top))
        .flatten()
        .map(|(cell, offset)| super::row_index::ScrollAnchor {
            cell,
            offset,
            scroll_from_bottom: app.scroll_from_bottom,
            text: app.plain_lines.get(top).cloned().unwrap_or_default(),
        });

    // The banner shows when the prompt owning the first *uncovered* row has
    // its header above that row (it may sit under the banner itself: the
    // header then hands over to its sticky copy without the content moving).
    let vis_lo = (top + STICKY_H as usize).min(row_index.len());
    let vis_hi = (top + body_h as usize).min(row_index.len());
    let sticky_oi = row_index.sticky_owner(vis_lo, vis_hi);
    let sticky: Option<String> = sticky_oi.map(|oi| prompts[oi].to_string());
    let sticky_cell = sticky_oi.and_then(|oi| prompt_cells.get(oi).copied());
    // Hide the banner while drag-selecting so the rows under it stay readable
    // and the pointer never flips between "on text" and "over the banner".
    let sticky_h = if sticky.is_some() && app.select_anchor.is_none() && !app.selecting {
        STICKY_H
    } else {
        0
    };
    let sticky = if sticky_h > 0 { sticky } else { None };

    let text_w = inner_w;

    let total_rows = row_index.len();
    app.hit_headers.resize(total_rows, None);
    app.line_cells.resize(total_rows, None);
    app.line_cell_all.resize(total_rows, None);
    app.hit_click_to_peek.resize(total_rows, None);
    app.hit_expand_phrase.resize(total_rows, None);
    app.hit_queue_actions.resize_with(total_rows, Vec::new);
    app.hit_urls.resize_with(total_rows, Vec::new);
    app.hit_paths.resize_with(total_rows, Vec::new);
    app.hit_swarm_panes.resize_with(total_rows, Vec::new);
    let mut visible = Vec::with_capacity(body_h as usize);
    let mut visible_edges = Vec::with_capacity(body_h as usize);
    let elapsed = app.spinner_epoch.elapsed();
    let mut banner_on_screen = false;
    for abs_i in visible_rows(top, body_h as usize, total_rows) {
        let (cell_idx, i) = row_index.row(abs_i);
        visible_edges.push(cell_idx.and_then(|c| {
            let card = app.wrap_cache_frames[c];
            Some((card.edge(i, app.wrap_cache_parts[c].len())?, card.hue?))
        }));
        let Some(cell_idx) = cell_idx else {
            app.hit_headers[abs_i] = None;
            app.line_cells[abs_i] = None;
            app.line_cell_all[abs_i] = None;
            app.hit_click_to_peek[abs_i] = None;
            app.hit_expand_phrase[abs_i] = None;
            app.hit_queue_actions[abs_i].clear();
            app.hit_urls[abs_i].clear();
            app.hit_paths[abs_i].clear();
            app.hit_swarm_panes[abs_i].clear();
            visible.push(turn_separator(
                inner_w as usize,
                theme::ambient_time(elapsed),
            ));
            continue;
        };
        let cell = &app.cells[cell_idx];
        banner_on_screen |= matches!(cell, Cell::Banner);
        let mut line = app.wrap_cache_parts[cell_idx][i].clone();
        let collapsible = cell.is_collapsible();
        let peekable = cell.is_peekable();
        let swarm_pane_rows = if let Cell::Swarm { detail, .. } = cell {
            Some(swarm_card_pane_hits(&app.session_id, inner_w as usize, *detail))
        } else {
            None
        };
        // First non-empty line of a collapsible card is the click target.
        let empty = line
            .spans
            .iter()
            .all(|s| s.content.chars().all(|c| c.is_whitespace()));
        let is_header = collapsible
            && app.wrap_cache_parts[cell_idx][..i]
                .iter()
                .all(|line| line.spans.iter().all(|span| span.content.trim().is_empty()))
            && !empty;
        let plain = line_to_plain(&line);
        // Exact hitbox for the words "click to peek" (display columns).
        let ctp = if is_header {
            if let Some(byte_i) = plain.find("click to peek") {
                let start = UnicodeWidthStr::width(&plain[..byte_i]);
                let end = start + UnicodeWidthStr::width("click to peek");
                Some((cell_idx, start, end))
            } else {
                None
            }
        } else {
            None
        };
        // Expand / collapse phrase on header (and "… · ▸ expands" body hint).
        let exp = {
            let phrases = ["▸ expands", "▾ collapse", "click ▾ to collapse", "▸ expand"];
            let mut found = None;
            for p in phrases {
                if let Some(byte_i) = plain.find(p) {
                    let start = UnicodeWidthStr::width(&plain[..byte_i]);
                    let end = start + UnicodeWidthStr::width(p);
                    found = Some((cell_idx, start, end));
                    break;
                }
            }
            found
        };
        // Queued follow-up actions: steer / cut in / dismiss; resume card
        // chips: auto-continue toggle / continue now.
        let mut qa: Vec<(usize, usize, usize, u8)> = Vec::new();
        if matches!(cell, Cell::Resume { settled: None, .. }) {
            use super::app::resume::{ACTION_NOW, ACTION_TOGGLE};
            for (label, action) in [
                ("auto-continue on", ACTION_TOGGLE),
                ("auto-continue off", ACTION_TOGGLE),
                ("continue now", ACTION_NOW),
            ] {
                if let Some(byte_i) = plain.find(label) {
                    let start = UnicodeWidthStr::width(&plain[..byte_i]);
                    let end = start + UnicodeWidthStr::width(label);
                    qa.push((cell_idx, start, end, action));
                }
            }
        }
        if matches!(cell, Cell::Queued { .. }) {
            if let Some(byte_i) = plain.find("steer") {
                let start = UnicodeWidthStr::width(&plain[..byte_i]);
                let end = start + UnicodeWidthStr::width("steer");
                qa.push((cell_idx, start, end, 0u8)); // inject mid-turn
            }
            if let Some(byte_i) = plain.find("cut in") {
                let start = UnicodeWidthStr::width(&plain[..byte_i]);
                let end = start + UnicodeWidthStr::width("cut in");
                qa.push((cell_idx, start, end, 3u8)); // cancel + front
            }
            if let Some(byte_i) = plain.find("dismiss") {
                let start = UnicodeWidthStr::width(&plain[..byte_i]);
                let end = start + UnicodeWidthStr::width("dismiss");
                qa.push((cell_idx, start, end, 1u8));
            }
        }
        // Only visible rows discover links; unchanged rows reuse bounded metadata.
        let (mut urls, mut paths) = app.link_cache.get(&app.cwd, &plain);
        if let Some(links) = app
            .wrap_cache_links
            .get(cell_idx)
            .and_then(|rows| rows.get(i))
        {
            for (lo, hi, target) in links {
                urls.retain(|(start, end, _)| end <= lo || start >= hi);
                paths.retain(|(start, end, _, _)| end <= lo || start >= hi);
                if target.starts_with("http://") || target.starts_with("https://") {
                    urls.push((*lo, *hi, target.to_string()));
                } else if let Some((_, _, path, kind)) = app
                    .link_cache
                    .destination(&app.cwd, target)
                    .1
                    .into_iter()
                    .next()
                {
                    paths.push((*lo, *hi, path, kind));
                }
            }
        }
        if !paths.is_empty() {
            let hue = theme::DIR();
            for (lo, hi, _p, kind) in &paths {
                if *kind == crate::open_uri::PathKind::Dir {
                    paint_columns_fg(&mut line, *lo, *hi, hue);
                }
            }
        }
        // Swarm-card pane hits for this row (card row i → pane row i-2).
        let sp: Vec<(u64, usize, usize)> = if let Some(rows) = &swarm_pane_rows {
            i.checked_sub(2)
                .and_then(|pane_row| rows.get(pane_row))
                .cloned()
                .unwrap_or_default()
        } else {
            Vec::new()
        };
        app.hit_headers[abs_i] = if is_header { Some(cell_idx) } else { None };
        app.line_cells[abs_i] = if peekable && !empty {
            Some(cell_idx)
        } else {
            None
        };
        app.line_cell_all[abs_i] = if !empty { Some(cell_idx) } else { None };
        app.hit_click_to_peek[abs_i] = ctp;
        app.hit_expand_phrase[abs_i] = exp;
        app.hit_queue_actions[abs_i] = qa;
        app.hit_urls[abs_i] = urls;
        app.hit_paths[abs_i] = paths;
        app.hit_swarm_panes[abs_i] = sp;
        visible.push(if let Some(range) = app.selection {
            apply_selection_style(line, abs_i, range)
        } else {
            line
        });
    }
    app.transcript_rows = row_index;
    app.banner_on_screen = banner_on_screen;

    // The body is the content rect inside the frames: hitboxes, selection and
    // copy all work in its columns, untouched by the chrome around it.
    let body_rect = Rect {
        x: area.x + cards::SIDE,
        y: body_y,
        width: text_w,
        height: body_h,
    };
    app.transcript_body = body_rect;
    f.render_widget(
        Paragraph::new(visible).style(theme::style_canvas()),
        body_rect,
    );
    let frame_w = text_w + 2 * cards::SIDE;
    for (row, frame) in visible_edges.into_iter().enumerate() {
        if let Some((edge, hue)) = frame {
            let outer = Rect::new(area.x, body_y + row as u16, frame_w, 1);
            cards::paint_row(f.buffer_mut(), outer, edge, hue);
        }
    }

    // Inline pictures: pixels over their half-block rows where the terminal
    // speaks kitty or sixel (half-blocks alone everywhere else).
    #[cfg(feature = "image-peek")]
    {
        let clear_from = if sticky.is_some() { vis_lo } else { top };
        let plans = plan_inline_overlays(app, body_rect, top, clear_from);
        app.inline_overlays = plans;
    }

    if let Some(prompt) = sticky {
        let banner = Rect {
            x: area.x,
            y: area.y,
            width: area.width.saturating_sub(sb_w),
            height: sticky_h.min(body_h),
        };
        draw_sticky_banner(f, &prompt, banner);
        // Publish so right/double-click on the header opens that prompt's
        // menu and transcript hit-tests ignore the rows it covers.
        app.sticky_banner = banner;
        app.sticky_cell = sticky_cell;
    } else {
        app.sticky_banner = Rect::default();
        app.sticky_cell = None;
    }

    // Draggable scrollbar on the right edge of the transcript, spanning the
    // whole viewport so its geometry is independent of the banner.
    let track = Rect {
        x: area.right().saturating_sub(sb_w),
        y: body_y,
        width: sb_w,
        height: body_h,
    };
    app.scrollbar_track = track;
    draw_scrollbar(f, app, track, top, total, body_h);

    // Floating "↓ N · End" chip — click jumps to latest (hit-tested in App).
    if app.scroll_from_bottom > 0 && body_h > 0 {
        let tag = format!(" ↓ {} · End ", app.scroll_from_bottom);
        let w = tag.width() as u16;
        let r = Rect {
            x: area.right().saturating_sub(w + sb_w + 1),
            y: area.bottom().saturating_sub(1),
            width: w.min(area.width.saturating_sub(sb_w)),
            height: 1,
        };
        app.jump_chip = r;
        f.render_widget(
            Paragraph::new(Span::styled(
                tag,
                Style::default()
                    .fg(theme::ON_ACCENT_FG())
                    .bg(theme::NUR_GOLD())
                    .add_modifier(Modifier::BOLD),
            )),
            r,
        );
    } else {
        app.jump_chip = Rect::default();
    }
}

/// Which prompt (if any) should be pinned above the viewport.
///
/// The prompt owning the topmost visible line — but only when that prompt's own
/// lines have scrolled off. If you can already see the prompt, pinning a copy of
/// it would just be noise.
#[cfg(test)]
fn sticky_owner(
    owner: &[Option<usize>],
    is_prompt_head: &[bool],
    vis_lo: usize,
    vis_hi: usize,
) -> Option<usize> {
    let oi = (*owner.get(vis_lo)?)?;
    let visible_on_screen = (vis_lo..vis_hi).any(|i| is_prompt_head[i] && owner[i] == Some(oi));
    if visible_on_screen {
        None
    } else {
        Some(oi)
    }
}

/// Compact sticky prompt label above the transcript. The whole rect, including
/// padding, is the right/double-click hitbox for the prompt's context menu.
fn draw_sticky_banner(f: &mut Frame, prompt: &str, area: Rect) {
    f.render_widget(Clear, area);
    f.render_widget(Block::default().style(theme::style_surface()), area);
    let text = truncate(
        &prompt.replace('\n', " "),
        area.width.saturating_sub(10) as usize,
    );
    f.render_widget(
        Paragraph::new(Line::from(vec![
            Span::styled(
                " ❯ you  ",
                Style::default()
                    .fg(theme::FG())
                    .add_modifier(Modifier::BOLD),
            ),
            Span::styled(text, theme::style_user()),
        ])),
        area,
    );
}

/// Vertical scrollbar with a fractional (1/8-cell) thumb, hover and drag
/// states. Geometry comes from [`ScrollMetrics`] (tui-scrollbar-style subcell
/// math) so the thumb glides instead of jumping whole rows; drag is handled in
/// `App::on_mouse` with a grab offset so the thumb never leaps to the pointer.
fn draw_scrollbar(f: &mut Frame, app: &App, track: Rect, top: usize, total: usize, viewport: u16) {
    if track.height == 0 || track.width == 0 {
        return;
    }
    let m = ScrollMetrics::new(total, viewport as usize, top, track.height);
    let scrollable = m.max_offset() > 0;
    let active = app.scrollbar_hover || app.scrollbar_drag;

    // One quiet lane: a muted thumb at rest so the rail reads as chrome, not
    // content; it lights up on hover and again while dragging. The rail keeps
    // one width in every state - the old hover-widening made the thumb pop
    // between one and two columns under the pointer.
    let palette = RailPalette {
        thumb: if app.scrollbar_drag {
            theme::NUR_GOLD_SKY()
        } else if app.scrollbar_hover {
            theme::NUR_GOLD()
        } else {
            theme::dim(theme::NUR_GOLD(), 0.35)
        },
        track: if !scrollable {
            theme::dim(theme::BORDER(), 0.6)
        } else if active {
            theme::BORDER()
        } else {
            theme::dim(theme::BORDER(), 0.4)
        },
        bg: theme::BG(),
    };

    let buf = f.buffer_mut();
    let lane_x = track.x + track.width.saturating_sub(1); // rail (right col)
    let gap_x = track.x; // breathing space between the cards and the rail
    for row in 0..track.height {
        let y = track.y + row;
        if track.width >= 2 {
            buf[(gap_x, y)]
                .set_char(' ')
                .set_style(Style::default().bg(palette.bg));
        }
        paint_rail_cell(buf, lane_x, y, m.glyph(row as usize), &palette);
    }
}

/// Compose the assistant's prose block: markdown → themed lines, every logical
/// line carrying the 2-column transcript gutter (`● ` on the first, two spaces
/// on the rest).
///
/// Kept separate from [`cell_lines`] so the prose pipeline (markdown → gutter →
/// wrap) can be rendered and inspected on its own - see the theme-preview
/// harness in this module's tests.
fn assistant_prose_lines(text: &str, width: usize) -> Vec<Line<'static>> {
    // The 2-column gutter below comes off the body width tables lay out in.
    let md = markdown::render_markdown_at(text, theme::style_assistant(), width.saturating_sub(2));
    let bullet = theme::SEAFOAM();
    md.into_iter()
        .enumerate()
        .map(|(i, mut l)| {
            let prefix = if i == 0 {
                Span::styled("● ".to_string(), Style::default().fg(bullet))
            } else {
                Span::raw("  ".to_string())
            };
            l.spans.insert(0, prefix);
            l
        })
        .collect()
}

/// Re-colour display columns `[lo, hi)` of an already-wrapped line, splitting
/// spans as needed. Columns (not char indices) because the hitboxes are in
/// display columns, so wide glyphs earlier in the line stay aligned.
fn paint_columns_fg(line: &mut Line<'static>, lo: usize, hi: usize, fg: Color) {
    if hi <= lo {
        return;
    }
    let spans = std::mem::take(&mut line.spans);
    let mut out: Vec<Span<'static>> = Vec::with_capacity(spans.len() + 2);
    let mut col = 0usize;
    let mut buf = String::new();
    let mut buf_style: Option<Style> = None;
    for span in spans {
        for ch in span.content.chars() {
            let w = UnicodeWidthChar::width(ch).unwrap_or(0);
            let painted = col < hi && col + w > lo;
            let style = if painted {
                span.style.fg(fg)
            } else {
                span.style
            };
            if buf_style != Some(style) {
                if let Some(prev) = buf_style {
                    out.push(Span::styled(std::mem::take(&mut buf), prev));
                }
                buf_style = Some(style);
            }
            buf.push(ch);
            col += w;
        }
    }
    if let Some(style) = buf_style {
        if !buf.is_empty() {
            out.push(Span::styled(buf, style));
        }
    }
    line.spans = out;
}

fn cell_lines(app: &App, cell: &Cell, cell_idx: usize, width: usize, out: &mut Vec<Line<'static>>) {
    let tick = app.spinner_epoch.elapsed();
    let flash = app
        .expand_flash
        .as_ref()
        .filter(|(i, t)| *i == cell_idx && t.elapsed().as_millis() < theme::SETTLE_MS)
        .map(|(_, t)| theme::settle_progress(t.elapsed(), theme::SETTLE_MS));
    match cell {
        Cell::Banner => banner_lines(app, out),
        Cell::User(text) => user_prompt_card(text, width, out),
        Cell::Image { path, label, .. } => image_cell_lines(path, label, width, out),
        Cell::Assistant { text, streaming } => {
            out.push(Line::default());
            let bullet = theme::SEAFOAM();
            if text.trim().is_empty() && *streaming {
                out.push(Line::from(vec![
                    Span::styled("● ".to_string(), Style::default().fg(bullet)),
                    Span::styled(
                        theme::pulse_frame(tick).to_string(),
                        Style::default().fg(theme::CYAN()),
                    ),
                ]));
            }
            out.extend(assistant_prose_lines(text, width));
            #[cfg(feature = "image-peek")]
            if crate::tui::latex::first_cached_png(text).is_some() {
                out.push(Line::from(vec![
                    Span::raw("  ".to_string()),
                    Span::styled(
                        "equation rendered · click answer to peek image".to_string(),
                        theme::style_faint(),
                    ),
                ]));
            }
            if *streaming {
                if let Some(last) = out.last_mut() {
                    if theme::blink_on(tick) {
                        last.spans.push(Span::styled(
                            "█".to_string(),
                            Style::default()
                                .fg(theme::ON_ACCENT_FG())
                                .bg(theme::SEAFOAM())
                                .add_modifier(Modifier::BOLD),
                        ));
                    } else {
                        last.spans.push(Span::styled(
                            "▏".to_string(),
                            Style::default().fg(theme::SEAFOAM()),
                        ));
                    }
                }
            }
        }
        Cell::Thinking {
            text,
            active,
            started,
            duration,
            expanded,
        } => {
            out.push(Line::default());
            let live = *active;
            let dur_label = if live {
                theme::fmt_elapsed_live(started.elapsed())
            } else {
                duration
                    .map(theme::fmt_duration)
                    .unwrap_or_else(|| "—".into())
            };
            // Always show a real chevron when finished; spinner only while active.
            let chevron = if live {
                theme::spinner_frame(tick)
            } else if *expanded {
                theme::CHEVRON_EXPANDED
            } else {
                theme::CHEVRON_COLLAPSED
            };
            let head_hue = if flash.is_some() {
                theme::BLUE_100()
            } else if live {
                theme::VIOLET()
            } else {
                theme::MUTED()
            };
            let lines_n = text.lines().filter(|l| !l.trim().is_empty()).count();
            let mut head = vec![
                Span::styled(
                    format!("{chevron} "),
                    Style::default().fg(head_hue).add_modifier(Modifier::BOLD),
                ),
                Span::styled(
                    "thought".to_string(),
                    Style::default()
                        .fg(if live {
                            theme::VIOLET()
                        } else {
                            theme::MUTED()
                        })
                        .add_modifier(if live {
                            Modifier::ITALIC
                        } else {
                            Modifier::empty()
                        }),
                ),
                Span::raw(" ".to_string()),
                // High-contrast duration chip — impossible to miss.
                Span::styled(
                    if live {
                        format!(" {dur_label} ")
                    } else {
                        format!(" took {dur_label} ")
                    },
                    theme::style_duration_chip(live),
                ),
            ];
            if !*expanded {
                head.push(Span::styled(
                    if lines_n > 0 {
                        format!("  ·  {lines_n} lines · click to peek · ▸ expands")
                    } else {
                        "  ·  click to peek · ▸ expands".to_string()
                    },
                    Style::default().fg(theme::FAINT()),
                ));
            } else {
                head.push(Span::styled(
                    "  ·  click ▾ to collapse".to_string(),
                    Style::default().fg(theme::FAINT()),
                ));
            }
            out.push(Line::from(head));

            // Completely collapsed by default: header only. Body only when expanded.
            if *expanded {
                if text.is_empty() {
                    out.push(Line::from(vec![
                        Span::raw("  ".to_string()),
                        Span::styled(
                            if live {
                                format!("{} thinking…", theme::pulse_frame(tick))
                            } else {
                                "(empty)".into()
                            },
                            theme::style_thinking_violet(),
                        ),
                    ]));
                } else {
                    for l in text.lines() {
                        out.push(Line::from(vec![
                            Span::raw("  ".to_string()),
                            Span::styled(l.to_string(), theme::style_thinking_violet()),
                        ]));
                    }
                }
            }
        }
        Cell::Tool {
            name,
            args,
            result,
            ok,
            started,
            duration,
            expanded,
        } => {
            if *ok == Some(true) && !*expanded {
                compact_tool_line(name, args, *duration, width, out);
                #[cfg(feature = "image-peek")]
                for (i, path) in tool_image_paths(app, name, args, result).iter().enumerate() {
                    if i > 0 {
                        out.push(Line::from(Span::raw("\u{2800}")));
                    }
                    inline_image_rows(path, width, out);
                }
                return;
            }
            out.push(Line::default());
            let hue = theme::tool_color(name);
            let running = ok.is_none();
            // Edit tools render a green/red diff (from the tool args) right in
            // the transcript card — visible collapsed, full when expanded.
            let diff: Option<Vec<String>> = if is_edit_tool(name) {
                Some(approval_preview(name, args))
            } else {
                None
            };
            let counts = diff.as_ref().map(|d| diff_counts(d));
            let dur_label = if running {
                theme::fmt_elapsed_live(started.elapsed())
            } else {
                duration
                    .map(theme::fmt_duration)
                    .unwrap_or_else(|| "—".into())
            };
            let chevron = if running {
                theme::spinner_frame(tick)
            } else if *expanded {
                theme::CHEVRON_EXPANDED
            } else {
                theme::CHEVRON_COLLAPSED
            };
            let status_glyph = match ok {
                None => None,
                Some(true) => Some(("✓", theme::SUCCESS())),
                Some(false) => Some(("✗", theme::ERROR())),
            };
            let chev_hue = if flash.is_some() {
                theme::BLUE_100()
            } else if running {
                hue
            } else {
                theme::MUTED()
            };
            let mut head_spans = vec![Span::styled(
                format!("{chevron} "),
                Style::default().fg(chev_hue).add_modifier(Modifier::BOLD),
            )];
            if let Some((g, c)) = status_glyph {
                head_spans.push(Span::styled(format!("{g} "), Style::default().fg(c)));
            }
            head_spans.push(Span::styled(
                name.clone(),
                Style::default().fg(hue).add_modifier(Modifier::BOLD),
            ));
            head_spans.push(Span::styled(
                format!("  {}", summarize_args(name, args)),
                theme::style_faint(),
            ));
            head_spans.push(Span::styled(
                format!("  ·  {}", theme::tool_family(name)),
                Style::default().fg(theme::FAINT()),
            ));
            head_spans.push(Span::raw(" ".to_string()));
            head_spans.push(Span::styled(
                if running {
                    format!(" {dur_label} ")
                } else {
                    format!(" took {dur_label} ")
                },
                theme::style_duration_chip(running),
            ));
            // +adds / -dels chips for edit tools (green / red, like a PR).
            if let Some((add, del)) = counts {
                head_spans.push(Span::raw("  ".to_string()));
                head_spans.push(Span::styled(
                    format!(" +{add} "),
                    Style::default()
                        .fg(theme::ON_ACCENT_FG())
                        .bg(theme::SUCCESS())
                        .add_modifier(Modifier::BOLD),
                ));
                head_spans.push(Span::styled(
                    format!(" -{del} "),
                    Style::default()
                        .fg(theme::ON_ACCENT_FG())
                        .bg(theme::ERROR())
                        .add_modifier(Modifier::BOLD),
                ));
            }
            if !*expanded {
                // Always expose "click to peek" so write/edit cards open a
                // full-content dialogue (hit-test looks for that exact phrase).
                let extra = if diff.is_some() {
                    "  ·  click to peek · ▸ expands".to_string()
                } else {
                    match result {
                        Some(r) => {
                            let n = r.lines().filter(|l| !l.trim().is_empty()).count();
                            if n > 0 {
                                format!("  ·  {n} lines · click to peek · ▸ expands")
                            } else {
                                "  ·  click to peek · ▸ expands".into()
                            }
                        }
                        None => "  ·  click to peek · ▸ expands".into(),
                    }
                };
                head_spans.push(Span::styled(extra, Style::default().fg(theme::FAINT())));
            } else {
                head_spans.push(Span::styled(
                    "  ·  click to peek · ▾ collapse".to_string(),
                    Style::default().fg(theme::FAINT()),
                ));
            }
            out.push(Line::from(head_spans));

            // Body. Edit tools → green/red diff bands:
            //   collapsed: compact (path + a few lines) so ▸ expand is obvious
            //   expanded: full change (capped for huge writes; peek for rest)
            // Other tools → result text only when expanded.
            if let Some(diff) = &diff {
                // Prefer full content when expanded (not the short approval cap).
                let body_lines: Vec<String> = if *expanded {
                    transcript_edit_diff(name, args)
                } else {
                    diff.clone()
                };
                // Collapsed: path + a few hunk rows (so ▸ expand is obvious).
                // Expanded: full change up to 120 lines (peek for the rest).
                let show = if *expanded {
                    body_lines.len().min(120)
                } else {
                    body_lines.len().min(4)
                };
                for l in body_lines.iter().take(show) {
                    out.push(diff_line(l, 2, width));
                }
                if body_lines.len() > show {
                    let more = body_lines.len() - show;
                    let hint = if *expanded {
                        format!("… +{more} more · click to peek for full file")
                    } else {
                        format!("… +{more} more · ▸ expands · peek for full")
                    };
                    out.push(Line::from(vec![
                        Span::raw("  ".to_string()),
                        Span::styled(hint, theme::style_faint()),
                    ]));
                }
                // Outcome under the card.
                // Failed (e.g. old_string miss): clean failure line — not a TUI bug;
                // the model tried an edit that didn't match the file.
                // Success when expanded: show the short "edited path (N replacements)" note
                // so expand/collapse is always visibly different even on tiny hunks.
                match ok {
                    Some(false) => {
                        if let Some(r) = result {
                            let first = r.lines().find(|l| !l.trim().is_empty()).unwrap_or("");
                            let clean = strip_tool_error_prefix(first);
                            out.push(Line::from(vec![
                                Span::raw("  ".to_string()),
                                Span::styled("✗ ".to_string(), theme::style_error()),
                                Span::styled(
                                    truncate(&format!("failed · {clean}"), width.saturating_sub(6)),
                                    theme::style_error(),
                                ),
                            ]));
                        }
                    }
                    Some(true) if *expanded => {
                        if let Some(r) = result {
                            let first = r.lines().find(|l| !l.trim().is_empty()).unwrap_or("");
                            if !first.is_empty() {
                                out.push(Line::from(vec![
                                    Span::raw("  ".to_string()),
                                    Span::styled("✓ ".to_string(), theme::style_success()),
                                    Span::styled(
                                        truncate(first, width.saturating_sub(6)),
                                        theme::style_faint(),
                                    ),
                                ]));
                            }
                        }
                    }
                    _ => {}
                }
            } else if *expanded {
                match result {
                    None => out.push(Line::from(vec![
                        Span::raw("  ".to_string()),
                        Span::styled(
                            format!("{} running", theme::pulse_frame(tick)),
                            Style::default().fg(hue),
                        ),
                    ])),
                    Some(r) => {
                        let all: Vec<&str> = r.lines().filter(|l| !l.trim().is_empty()).collect();
                        let body = theme::style_tool_result(name);
                        let gutter = Style::default().fg(theme::dim(hue, 0.45));
                        if all.is_empty() {
                            out.push(Line::from(vec![
                                Span::raw("  ".to_string()),
                                Span::styled("(no output)".to_string(), theme::style_faint()),
                            ]));
                        } else {
                            // Full output when expanded so drag-select / copy can
                            // grab shell commands and long tool results (wrap
                            // handles width — do not truncate away copyable text).
                            // A printed table too wide to fit is laid out like
                            // an answer's table instead, so wrapping never
                            // folds its rows into each other.
                            // File reads and edits are numbered source, not
                            // printed tables, and stay exactly as read.
                            let avail = width.saturating_sub(4).max(1);
                            let blocks = if matches!(theme::tool_family(name), "read" | "edit") {
                                all.iter().map(|l| tool_tables::Block::Raw(l)).collect()
                            } else {
                                tool_tables::segment(&all, avail)
                            };
                            let mut rows: Vec<Vec<Span<'static>>> = Vec::new();
                            for block in blocks {
                                match block {
                                    // Shell output keeps ANSI colours (cargo, git,
                                    // ls); default base is family-tinted for non-ANSI.
                                    tool_tables::Block::Raw(l) => {
                                        rows.push(ansi::line_to_spans(l, body))
                                    }
                                    tool_tables::Block::Table(md) => rows.extend(
                                        markdown::render_markdown_at(&md, body, avail)
                                            .into_iter()
                                            .map(|line| line.spans),
                                    ),
                                }
                            }
                            for (i, row) in rows.into_iter().enumerate() {
                                let prefix = if i == 0 { "└ " } else { "  " };
                                let mut spans = vec![
                                    Span::raw("  ".to_string()),
                                    Span::styled(prefix.to_string(), gutter),
                                ];
                                spans.extend(row);
                                out.push(Line::from(spans));
                            }
                        }
                    }
                }
            }
        }
        Cell::TurnDone {
            duration,
            thought,
            interrupted,
        } => {
            out.push(Line::default());
            let (glyph, label) = if *interrupted {
                ("◼", "turn cancelled")
            } else {
                ("✓", "turn")
            };
            let d = theme::fmt_duration(*duration);
            let th = theme::fmt_duration(*thought);
            let mut spans = vec![
                Span::styled(
                    format!("{glyph} "),
                    Style::default()
                        .fg(if *interrupted {
                            theme::WARN()
                        } else {
                            theme::SUCCESS()
                        })
                        .add_modifier(Modifier::BOLD),
                ),
                Span::styled(label.to_string(), Style::default().fg(theme::MUTED())),
                Span::raw(" ".to_string()),
                Span::styled(format!(" took {d} "), theme::style_turn_chip(*interrupted)),
            ];
            // Always post thought timer at end of finished output.
            spans.push(Span::raw(" ".to_string()));
            spans.push(Span::styled(
                format!(" thought {th} "),
                theme::style_thought_chip(),
            ));
            spans.push(Span::styled(
                "  ·  click to peek".to_string(),
                Style::default().fg(theme::FAINT()),
            ));
            out.push(Line::from(spans));
        }
        Cell::Info { text, tone } => {
            out.push(Line::default());
            let hue = tone.color();
            for (i, l) in text.lines().enumerate() {
                let (prefix, style) = if i == 0 {
                    // First line carries the tone: glyph + colour + emphasis.
                    (
                        format!("{} ", tone.glyph()),
                        Style::default().fg(hue).add_modifier(Modifier::BOLD),
                    )
                } else {
                    ("  ".to_string(), theme::style_status())
                };
                out.push(Line::from(vec![
                    Span::styled(prefix, Style::default().fg(hue)),
                    Span::styled(l.to_string(), style),
                ]));
            }
        }
        Cell::Queued { text, .. } => {
            out.push(Line::default());
            let hue = theme::WARN();
            // Preview (one line) so the card stays compact.
            let preview: String = text.chars().take(72).collect();
            let ellip = if text.chars().count() > 72 { "…" } else { "" };
            out.push(Line::from(vec![
                Span::styled(
                    "⏳ ".to_string(),
                    Style::default().fg(hue).add_modifier(Modifier::BOLD),
                ),
                Span::styled(
                    if app.startup_pending() {
                        "queued for startup  "
                    } else {
                        "queued follow-up  "
                    }
                    .to_string(),
                    Style::default().fg(hue).add_modifier(Modifier::BOLD),
                ),
                Span::styled(format!("{preview}{ellip}"), theme::style_status()),
            ]));
            if app.startup_pending() {
                out.push(Line::from(vec![
                    Span::raw("  "),
                    Span::styled(
                        "dismiss",
                        Style::default()
                            .fg(theme::MUTED())
                            .add_modifier(Modifier::UNDERLINED),
                    ),
                    Span::styled(
                        "  ·  runs when preparation finishes · keep typing below",
                        theme::style_faint(),
                    ),
                ]));
                return;
            }
            out.push(Line::from(vec![
                Span::raw("  ".to_string()),
                Span::styled(
                    "steer".to_string(),
                    Style::default()
                        .fg(theme::ON_ACCENT_FG())
                        .bg(theme::NUR_GOLD())
                        .add_modifier(Modifier::BOLD),
                ),
                Span::styled("  ·  ".to_string(), theme::style_faint()),
                Span::styled(
                    "cut in".to_string(),
                    Style::default()
                        .fg(theme::ON_ACCENT_FG())
                        .bg(theme::WARN())
                        .add_modifier(Modifier::BOLD),
                ),
                Span::styled("  ·  ".to_string(), theme::style_faint()),
                Span::styled(
                    "dismiss".to_string(),
                    Style::default()
                        .fg(theme::MUTED())
                        .add_modifier(Modifier::UNDERLINED),
                ),
                Span::styled(
                    "  ·  leave alone = after this turn · steer = inject now (tools keep running) · cut in cancels"
                        .to_string(),
                    theme::style_faint(),
                ),
            ]));
        }
        Cell::Graph { lines, live } => {
            out.push(Line::default());
            let hue = theme::NUR_GOLD();
            let head = if *live {
                "◈ execution graph · live"
            } else {
                "◈ execution graph"
            };
            out.push(Line::from(Span::styled(
                head.to_string(),
                Style::default().fg(hue).add_modifier(Modifier::BOLD),
            )));
            for l in lines {
                // Status glyphs already baked into the line text; render as-is so
                // the tree keeps its shape. Dim connector/label rows a touch.
                out.push(Line::from(Span::styled(l.clone(), theme::style_status())));
            }
        }
        Cell::Swarm { live, detail } => swarm_card(&app.session_id, width, *live, *detail, tick, out),
        Cell::Error(text) => {
            out.push(Line::default());
            for (i, l) in text.lines().enumerate() {
                let prefix = if i == 0 { "✗ " } else { "  " };
                out.push(Line::from(vec![
                    Span::styled(prefix.to_string(), theme::style_error()),
                    Span::styled(l.to_string(), theme::style_error()),
                ]));
            }
        }
        Cell::Resume {
            plan,
            armed,
            settled,
        } => resume_card(plan, *armed, settled.as_deref(), width, out),
    }
}

/// The resume card (`app::resume`): what stopped and when it goes on, the
/// provider's words, and the two chips while it waits. Styled like the queued
/// card: the toggle is the one accent, the other action is a quiet link.
fn resume_card(
    plan: &crate::agent::resume::Plan,
    armed: bool,
    settled: Option<&str>,
    width: usize,
    out: &mut Vec<Line<'static>>,
) {
    out.push(Line::default());
    let hue = theme::WARN();
    let head = super::app::resume::resume_headline(plan, armed, settled);
    let (glyph, head_style) = if settled.is_some() {
        ("↻ ", theme::style_status())
    } else {
        ("⏸ ", Style::default().fg(hue).add_modifier(Modifier::BOLD))
    };
    out.push(Line::from(vec![
        Span::styled(glyph.to_string(), Style::default().fg(hue)),
        Span::styled(head, head_style),
    ]));
    if settled.is_some() {
        return;
    }
    out.push(Line::from(Span::styled(
        format!("  {}", truncate(&plan.reason, width.saturating_sub(4))),
        theme::style_faint(),
    )));
    let toggle = if armed {
        Span::styled(
            "auto-continue on".to_string(),
            Style::default()
                .fg(theme::ON_ACCENT_FG())
                .bg(theme::NUR_GOLD())
                .add_modifier(Modifier::BOLD),
        )
    } else {
        Span::styled(
            "auto-continue off".to_string(),
            Style::default()
                .fg(theme::MUTED())
                .add_modifier(Modifier::UNDERLINED),
        )
    };
    out.push(Line::from(vec![
        Span::raw("  ".to_string()),
        toggle,
        Span::styled("  ·  ".to_string(), theme::style_faint()),
        Span::styled(
            "continue now".to_string(),
            Style::default()
                .fg(theme::MUTED())
                .add_modifier(Modifier::UNDERLINED),
        ),
    ]));
}

// ── subagent swarm card ──────────────────────────────────────────────────

/// Sparkline ramp for the per-agent activity trace (index = intensity 0..8).
const PULSE_RAMP: [char; 9] = [' ', '▁', '▂', '▃', '▄', '▅', '▆', '▇', '█'];

/// Smallest pane that still reads: glyph + kind + a few words of task.
const MIN_PANE_W: u16 = 26;
/// Rows per pane: top border, task, tool, trace + stats, bottom border.
const PANE_H: u16 = 5;
/// Detail mode adds one row for the status line under the tool.
const PANE_H_DETAIL: u16 = 6;
/// Panes drawn at once; the rest are summarised in the footer.
const MAX_PANES: usize = 8;
/// Canvas rows the grid may grow to. This is a *height budget*, not a pane
/// count: a narrow terminal fits fewer columns, so it shows fewer panes rather
/// than turning into a tall stack that swallows a short window.
const MAX_CARD_ROWS: usize = 12;
/// Below this the framed grid is dropped for a one-line-per-agent list — two
/// columns of border chrome are not worth it on a very narrow terminal.
const COMPACT_BELOW: usize = MIN_PANE_W as usize + 2;
/// Agents listed in compact mode.
const MAX_COMPACT: usize = 6;

/// Colour + glyph for a run state. Running agents share the gold chrome hue;
/// finished ones settle into the transcript's success/error palette so a wall
/// of panes reads at a glance.
fn run_look(state: crate::agent::swarm::RunState, tick: Duration) -> (Color, String) {
    use crate::agent::swarm::RunState as S;
    match state {
        S::Running => (theme::NUR_GOLD(), theme::spinner_frame(tick).to_string()),
        S::Done => (theme::SUCCESS(), "✓".into()),
        S::Failed => (theme::ERROR(), "✗".into()),
        S::Cancelled => (theme::WARN(), "◼".into()),
    }
}

/// Compact token count: 4200 → `4.2k`.
fn fmt_tokens(n: u64) -> String {
    if n >= 1_000_000 {
        format!("{:.1}M", n as f64 / 1_000_000.0)
    } else if n >= 1_000 {
        format!("{:.1}k", n as f64 / 1_000.0)
    } else {
        n.to_string()
    }
}

/// Render the activity trace into `width` characters, newest at the right.
/// A running agent's trace breathes: the newest sample pulses with the tick so
/// a stalled pane is visibly different from a busy one.
fn pulse_line(pulse: &[u8], width: usize, running: bool, tick: Duration) -> String {
    if width == 0 {
        return String::new();
    }
    let tail: Vec<u8> = pulse.iter().rev().take(width).rev().copied().collect();
    let mut s: String = std::iter::repeat_n(' ', width.saturating_sub(tail.len()))
        .chain(tail.iter().map(|v| PULSE_RAMP[(*v as usize).min(8)]))
        .collect();
    if running && !s.is_empty() {
        // Replace the last cell with a breathing head.
        let head = theme::pulse_frame(tick);
        s.pop();
        s.push_str(head);
    }
    s
}

/// `/swarm` — the subagent table as a tiled grid of live panes.
///
/// Layout comes from [`grid`]: zones in percent space, snapped to character
/// rects that tile the card exactly, then each pane is painted into one shared
/// [`grid::Canvas`] so borders stay aligned no matter how the terminal is
/// sized.
fn swarm_card(
    session: &str,
    width: usize,
    live: bool,
    detail: bool,
    tick: Duration,
    out: &mut Vec<Line<'static>>,
) {
    use crate::agent::swarm::{self, RunState};

    let runs = swarm::snapshot_for(session);
    // Never draw wider than the viewport: the card must shrink with the window,
    // not spill and wrap. Below one legible pane it drops the frames entirely.
    let w = width.max(4);
    let compact = w < COMPACT_BELOW;

    let running = runs.iter().filter(|r| r.state == RunState::Running).count();
    let done = runs.iter().filter(|r| r.state == RunState::Done).count();
    let failed = runs
        .iter()
        .filter(|r| matches!(r.state, RunState::Failed | RunState::Cancelled))
        .count();
    let tokens: u64 = runs.iter().map(|r| r.tokens).sum();

    out.push(Line::default());

    // Header strip: title + as many rollup chips as fit, widest-value first.
    let mut chips: Vec<(String, Color)> = Vec::new();
    if running > 0 {
        chips.push((format!("{running} running"), theme::NUR_GOLD_SKY()));
    }
    if done > 0 {
        chips.push((format!("{done} done"), theme::SUCCESS()));
    }
    if failed > 0 {
        chips.push((format!("{failed} ended early"), theme::ERROR()));
    }
    if tokens > 0 {
        chips.push((format!("Σ {} tok", fmt_tokens(tokens)), theme::MUTED()));
    }
    let title = clip_to(
        if live {
            "◈ swarm · live"
        } else {
            "◈ swarm"
        },
        w,
    );
    let mut header = vec![Span::styled(
        title.clone(),
        Style::default()
            .fg(theme::NUR_GOLD())
            .add_modifier(Modifier::BOLD),
    )];
    let sep = if compact { " · " } else { "  ·  " };
    let mut used = UnicodeWidthStr::width(title.as_str());
    for (text, color) in chips {
        let need = sep.len() + UnicodeWidthStr::width(text.as_str());
        if used + need > w {
            break;
        }
        used += need;
        header.push(Span::styled(sep.to_string(), theme::style_faint()));
        header.push(Span::styled(text, Style::default().fg(color)));
    }
    out.push(clip_line(Line::from(header), w));

    if runs.is_empty() {
        let hint = if compact {
            "  no subagents yet"
        } else {
            "  no subagents yet — the agent tool populates this as it fans out"
        };
        out.push(Line::from(Span::styled(
            clip_to(hint, w),
            theme::style_faint(),
        )));
        return;
    }

    // Newest first: an in-flight agent should never be pushed off the grid by
    // finished history.
    let mut ordered = runs;
    ordered.sort_by_key(|r| (r.state != RunState::Running, std::cmp::Reverse(r.id)));

    if compact {
        let overflow = ordered.len().saturating_sub(MAX_COMPACT);
        ordered.truncate(MAX_COMPACT);
        for run in &ordered {
            out.push(compact_row(run, w, tick));
        }
        out.push(Line::from(Span::styled(
            clip_to(&swarm_footer(overflow, live, true), w),
            theme::style_faint(),
        )));
        return;
    }

    // A narrow window fits fewer columns, so it also shows fewer panes — the
    // card stays a card instead of becoming a tall stack of one-wide boxes.
    let pane_h = if detail { PANE_H_DETAIL } else { PANE_H };
    let fit_columns = (w / MIN_PANE_W as usize).max(1);
    let fit_rows = (MAX_CARD_ROWS / pane_h as usize).max(1);
    let max_panes = MAX_PANES.min(fit_columns * fit_rows);
    let overflow = ordered.len().saturating_sub(max_panes);
    ordered.truncate(max_panes);

    let layout = grid::layout_for(ordered.len(), w as u16, MIN_PANE_W);
    let Some(zones) = grid::model_to_zones(&layout) else {
        return;
    };
    let height = layout.rows as u16 * pane_h;
    let area = Rect {
        x: 0,
        y: 0,
        width: w as u16,
        height,
    };
    let rects = grid::zones_to_rects(&zones, area);

    let mut canvas = grid::Canvas::new(w, height as usize);
    for (run, rect) in ordered.iter().zip(rects.iter()) {
        draw_pane(&mut canvas, *rect, run, detail, tick);
    }
    out.extend(canvas.into_lines());

    out.push(Line::from(Span::styled(
        clip_to(&swarm_footer(overflow, live, false), w),
        theme::style_faint(),
    )));
}

// ── sidegraph panel (right sidebar) ──────────────────────────────────────
// The current query as a live flow graph: root prompt box, then boxed steps
// (thinking / tool / answering / steer / queued / done) on a connector line,
// with live subagent fan-out under agent boxes. The model is cheap (derived
// from transcript cells); the renderer re-reads the swarm registry each
// frame so agent children animate live.

/// Per-line swarm-card pane hit-boxes: for each rendered card row (relative to
/// the card's first line), the run ids and column ranges of the panes that
/// occupy that row. Mirrors `swarm_card`'s own layout so a double-click on a
/// pane opens the matching kid peek. Returns rows indexed from the card's first
/// emitted line (the leading blank line = row 0).
pub fn swarm_card_pane_hits(session: &str, width: usize, detail: bool) -> Vec<Vec<(u64, usize, usize)>> {
    use crate::agent::swarm::RunState;
    let w = width.max(4);
    let compact = w < COMPACT_BELOW;
    // PERF-D: `running_count()` is a cheap lock-scan; only pay for the full
    // `snapshot()` clone when there is actually a run to place a hit-box on.
    if crate::agent::swarm::running_count_for(session) == 0 && crate::agent::swarm::snapshot_len_for(session) == 0 {
        return Vec::new();
    }
    let runs = crate::agent::swarm::snapshot_for(session);
    // Card layout: row 0 = blank, row 1 = header, then body, then footer.
    // We emit a Vec per body-relative row; the caller offsets by +2 (blank+header).
    let mut rows: Vec<Vec<(u64, usize, usize)>> = Vec::new();
    if runs.is_empty() {
        return rows;
    }
    let mut ordered = runs;
    ordered.sort_by_key(|r| (r.state != RunState::Running, std::cmp::Reverse(r.id)));

    if compact {
        let shown = ordered.len().min(MAX_COMPACT);
        for run in ordered.iter().take(shown) {
            // One row per run, spanning the whole width.
            rows.push(vec![(run.id, 0, w)]);
        }
        return rows;
    }

    let pane_h = if detail { PANE_H_DETAIL } else { PANE_H };
    let fit_columns = (w / MIN_PANE_W as usize).max(1);
    let fit_rows = (MAX_CARD_ROWS / pane_h as usize).max(1);
    let max_panes = MAX_PANES.min(fit_columns * fit_rows);
    ordered.truncate(max_panes);

    let layout = grid::layout_for(ordered.len(), w as u16, MIN_PANE_W);
    let Some(zones) = grid::model_to_zones(&layout) else {
        return rows;
    };
    let height = layout.rows as u16 * pane_h;
    let area = Rect {
        x: 0,
        y: 0,
        width: w as u16,
        height,
    };
    let rects = grid::zones_to_rects(&zones, area);
    rows.resize(height as usize, Vec::new());
    for (run, rect) in ordered.iter().zip(rects.iter()) {
        let y0 = rect.y as usize;
        let y1 = (rect.y + rect.height).min(height) as usize;
        let lo = rect.x as usize;
        let hi = (rect.x + rect.width) as usize;
        for r in rows.iter_mut().take(y1).skip(y0) {
            r.push((run.id, lo, hi));
        }
    }
    rows
}

fn draw_sidegraph_panel(f: &mut Frame, app: &mut App, area: Rect) {
    let live = app.sidegraph_live;
    let tick = app.spinner_epoch.elapsed();
    let border_hue = if app.sidegraph_drag_border {
        theme::NUR_GOLD_SKY()
    } else if live {
        theme::NUR_GOLD()
    } else {
        theme::FAINT()
    };

    let running = app
        .sidegraph_model
        .as_ref()
        .map(|m| m.running)
        .unwrap_or(false);
    let step_count = app
        .sidegraph_model
        .as_ref()
        .map(|m| m.nodes.len())
        .unwrap_or(0);
    let mut title = vec![Span::styled(
        format!(" ◈ sidegraph ({step_count}) "),
        Style::default()
            .fg(theme::NUR_GOLD())
            .add_modifier(Modifier::BOLD),
    )];
    if live {
        title.push(Span::styled(
            "● live".to_string(),
            Style::default().fg(theme::NUR_GOLD_SKY()),
        ));
        if running {
            title.push(Span::styled(
                format!(" {}", theme::spinner_frame(tick)),
                Style::default().fg(theme::NUR_GOLD_SKY()),
            ));
        }
    } else {
        title.push(Span::styled("◼ frozen".to_string(), theme::style_faint()));
    }

    let hint = if app.sidegraph_drag_border {
        " ↔ resizing panel ".to_string()
    } else if app.sidegraph_drag_canvas {
        " ✥ panning canvas ".to_string()
    } else if app.sidegraph_zoom > 0 {
        format!(
            " zoom: {} · Ctrl+wheel · drag to pan ",
            app.sidegraph_zoom_label()
        )
    } else if app.sidegraph_scroll_x > 0 || app.sidegraph_scroll > 0 || app.sidegraph_user_panned {
        // Show an x/y reading so users can gauge where they are on the canvas.
        // x = horizontal pan from the left edge; y = vertical offset up from the
        // live edge (0 = latest cards at the bottom).
        format!(
            " panned x:{} y:{} · dbl/rgt-click empty to reset ",
            app.sidegraph_scroll_x, app.sidegraph_scroll
        )
    } else {
        " drag to pan · Ctrl+wheel zoom · rgt-click box=peek · empty=reset ".to_string()
    };
    let footer = clip_to(&hint, area.width as usize);

    let block = Block::default()
        .borders(Borders::ALL)
        .border_type(BorderType::Rounded)
        .border_style(Style::default().fg(border_hue))
        .style(theme::style_canvas())
        .title(Line::from(title))
        .title_bottom(Line::from(Span::styled(footer, theme::style_faint())));
    let inner = block.inner(area);
    f.render_widget(block, area);

    // ── canvas ───────────────────────────────────────────────────────────
    // The graph is stamped into a character grid rather than concatenated as
    // strings, so a box's width is set by coordinates and cannot drift from
    // its borders. Clipping happens only at paint time, which is what makes
    // horizontal panning reveal real content instead of a rendering overrun.
    //
    // PERF: rebuilding the forest + repainting the whole canvas every frame is
    // O(cells) and, at spinner cadence on a long transcript, dragged the whole
    // CLI. We now fingerprint the inputs (model node states, swarm run states,
    // panel width, zoom, and — only while something is live — the spinner tick)
    // and reuse the cached `Line`s + hit-boxes when nothing that affects the
    // pixels changed. Panning/scrolling never invalidates the cache; it only
    // changes the scroll offsets applied at render time.
    let iw = inner.width as usize;
    let zoom = app.sidegraph_zoom;
    // Track whether the cache was rebuilt this frame — used below to keep the
    // viewport stable when the user has panned (only adjust on content change).
    let dirty;
    if iw >= 8 && inner.height > 0 {
        let empty_model = crate::tui::app::SideGraphModel {
            query: String::new(),
            running: false,
            turn_started: std::time::Instant::now(),
            nodes: Vec::new(),
            nodes_fp: 0,
        };
        let model = app.sidegraph_model.as_ref().unwrap_or(&empty_model);

        let runs = crate::agent::swarm::snapshot_for(&app.session_id);
        // Spinner phase only matters when something is actually animating; when
        // idle we drop it from the fingerprint so a frozen graph never rebuilds.
        let any_live = running
            || model.nodes.iter().any(|n| {
                matches!(
                    n,
                    crate::tui::app::SgNode::Thinking { live: true, .. }
                        | crate::tui::app::SgNode::Tool {
                            state: crate::tui::app::SgState::Running,
                            ..
                        }
                )
            })
            || runs
                .iter()
                .any(|r| r.state == crate::agent::swarm::RunState::Running);
        let spin_phase = if any_live {
            theme::spinner_index(tick)
        } else {
            0
        };
        let fp = sidegraph_fingerprint(model, &runs, spin_phase);

        dirty = fp != app.sidegraph_cache_fp
            || iw as u16 != app.sidegraph_cache_w
            || zoom != app.sidegraph_cache_zoom;

        if dirty {
            let this_turn: Vec<_> = runs
                .iter()
                .filter(|r| {
                    r.started
                        .checked_duration_since(model.turn_started)
                        .is_some()
                })
                .cloned()
                .collect();

            let mut forest = sg_build_forest(model, &this_turn, tick, running);
            let canvas = sg_paint_forest_zoom(&mut forest, iw, zoom);
            let lines = canvas.to_lines();
            let max_line_w = lines.iter().map(|l| l.width() as u16).max().unwrap_or(0);

            // Rebuild hit-boxes alongside the cache (only when the forest changed).
            app.sidegraph_hits.clear();
            app.sidegraph_swarm_hits.clear();
            collect_sidegraph_hits(
                &forest,
                zoom,
                &mut app.sidegraph_hits,
                &mut app.sidegraph_swarm_hits,
            );

            app.sidegraph_cache_lines = lines;
            app.sidegraph_cache_fp = fp;
            app.sidegraph_cache_w = iw as u16;
            app.sidegraph_cache_zoom = zoom;
            app.sidegraph_cache_max_line_w = max_line_w;
        }
    } else {
        app.sidegraph_cache_lines.clear();
        app.sidegraph_cache_fp = 0;
        app.sidegraph_hits.clear();
        app.sidegraph_swarm_hits.clear();
        dirty = true;
    }

    let lines = &app.sidegraph_cache_lines;

    // Vertical scroll: measured from bottom when not panned, but sticky when user has panned.
    let total = lines.len() as u16;
    let view = inner.height;
    let max_scroll = total.saturating_sub(view);
    // Keep viewport stable if user has panned — new nodes appearing should not
    // shove the canvas out from under them. We only adjust scroll when the
    // content actually grew (cache was rebuilt this frame), not every frame —
    // otherwise prev_max_scroll == max_scroll and delta is always 0.
    if app.sidegraph_user_panned && app.sidegraph_prev_max_scroll > 0 && dirty {
        let delta = max_scroll.saturating_sub(app.sidegraph_prev_max_scroll);
        if delta > 0 && app.sidegraph_scroll > 0 {
            // Keep the same top by growing scroll with the content
            app.sidegraph_scroll = app.sidegraph_scroll.saturating_add(delta).min(max_scroll);
        }
    }
    app.sidegraph_max_scroll = max_scroll;
    if dirty {
        app.sidegraph_prev_max_scroll = max_scroll;
    }
    if app.sidegraph_scroll > max_scroll {
        app.sidegraph_scroll = max_scroll;
    }
    let top = max_scroll.saturating_sub(app.sidegraph_scroll);

    let max_line_w = app.sidegraph_cache_max_line_w;
    let max_pan_x = max_line_w.saturating_sub(inner.width);
    // Horizontal is absolute from left, so it is naturally stable when user panned.
    app.sidegraph_max_scroll_x = max_pan_x;
    if dirty {
        app.sidegraph_prev_max_scroll_x = max_pan_x;
    }
    if app.sidegraph_scroll_x > max_pan_x {
        app.sidegraph_scroll_x = max_pan_x;
    }

    // Clone only the visible window of cached lines into the Paragraph. Cloning
    // the whole cache each frame would defeat the point on a long graph; the
    // Paragraph's own scroll skips `top` rows, so we hand it the slice from
    // `top` onward (bounded by the viewport height) and render at offset 0.
    let start = top as usize;
    let vis: Vec<Line<'static>> = lines
        .iter()
        .skip(start)
        .take(view as usize)
        .cloned()
        .collect();
    // Paint every cell: without a canvas style, shorter/panned lines leave
    // leftover glyphs from the previous frame inside the panel.
    f.render_widget(
        Paragraph::new(vis)
            .style(theme::style_canvas())
            .scroll((0, app.sidegraph_scroll_x)),
        inner,
    );
    app.sidegraph_body = area;
    // Remember the scroll top the hit-boxes are valid against (they store canvas
    // coords; the mouse mapper subtracts this same `top`).
}

// ── sidegraph canvas primitives ──────────────────────────────────────────

/// Total width of a graph node box, borders included. Fixed, like the
/// reference: nodes are placed on the canvas, not stretched to the panel.
const SG_NODE_W: usize = 26;
/// Horizontal gap between parallel siblings in a fan-out.
const SG_GAP: usize = 3;
/// Text columns inside a node (two borders + one pad each side).
const SG_TEXT_W: usize = SG_NODE_W - 4;
/// Most parallel children drawn side by side before overflow is summarised.
const SG_MAX_KIDS: usize = 4;
/// Most wrapped detail rows kept per node.
const SG_MAX_DETAIL: usize = 7;

#[derive(Clone, Copy)]
struct SgPix {
    ch: char,
    style: Style,
}

/// A character grid the graph is drawn into.
struct SgCanvas {
    w: usize,
    h: usize,
    px: Vec<SgPix>,
}

impl SgCanvas {
    fn new(w: usize, h: usize) -> Self {
        Self {
            w,
            h,
            px: vec![
                SgPix {
                    ch: ' ',
                    style: theme::style_canvas(),
                };
                w * h
            ],
        }
    }

    fn put(&mut self, x: usize, y: usize, ch: char, style: Style) {
        if x < self.w && y < self.h {
            self.px[y * self.w + x] = SgPix { ch, style };
        }
    }

    fn text(&mut self, x: usize, y: usize, s: &str, style: Style) {
        let mut cx = x;
        for ch in s.chars() {
            let w = UnicodeWidthChar::width(ch).unwrap_or(0);
            if w == 0 {
                continue;
            }
            if cx + w > self.w {
                break;
            }
            self.put(cx, y, ch, style);
            // Blank continuation columns of wide glyphs (CJK, emoji) so they
            // are not emitted as extra spaces in `to_lines` - that used to
            // inflate line width, drift box borders, and leave tear artifacts.
            for pad in 1..w {
                self.put(cx + pad, y, '\0', style);
            }
            cx += w;
        }
    }

    fn vline(&mut self, x: usize, y0: usize, y1: usize, style: Style) {
        for y in y0..=y1 {
            self.put(x, y, '│', style);
        }
    }

    /// Collapse the grid into styled lines, merging runs of identical style
    /// and dropping trailing blanks so panning has an honest right edge.
    fn to_lines(&self) -> Vec<Line<'static>> {
        let mut out = Vec::with_capacity(self.h);
        for y in 0..self.h {
            let row = &self.px[y * self.w..(y + 1) * self.w];
            let end = row
                .iter()
                .rposition(|p| p.ch != ' ' && p.ch != '\0')
                .map(|i| i + 1)
                .unwrap_or(0);
            let mut spans: Vec<Span<'static>> = Vec::new();
            let mut cur = String::new();
            let mut cur_style: Option<Style> = None;
            for p in &row[..end] {
                if p.ch == '\0' {
                    continue; // continuation column of a wide glyph
                }
                match cur_style {
                    Some(s) if s == p.style => cur.push(p.ch),
                    Some(s) => {
                        spans.push(Span::styled(std::mem::take(&mut cur), s));
                        cur.push(p.ch);
                        cur_style = Some(p.style);
                    }
                    None => {
                        cur.push(p.ch);
                        cur_style = Some(p.style);
                    }
                }
            }
            if let (Some(s), false) = (cur_style, cur.is_empty()) {
                spans.push(Span::styled(cur, s));
            }
            out.push(Line::from(spans));
        }
        out
    }
}

/// Pick the box-drawing glyph for a junction from the directions it connects.
fn sg_junction(up: bool, down: bool, left: bool, right: bool) -> char {
    match (up, down, left, right) {
        (false, true, false, true) => '┌',
        (false, true, true, false) => '┐',
        (true, false, false, true) => '└',
        (true, false, true, false) => '┘',
        (true, true, false, true) => '├',
        (true, true, true, false) => '┤',
        (false, true, true, true) => '┬',
        (true, false, true, true) => '┴',
        (true, true, true, true) => '┼',
        (true, true, false, false) => '│',
        _ => '─',
    }
}

/// Word-wrap to `w` display columns, hard-splitting tokens that never fit.
fn sg_wrap(s: &str, w: usize) -> Vec<String> {
    let w = w.max(1);
    // Preserve leading indent (JSON `return {` blocks nest one level) and wrap
    // the remainder inside it, so continuation lines stay under their key.
    let indent_n = s.chars().take_while(|c| *c == ' ').count().min(w / 2);
    if indent_n > 0 {
        let pad = " ".repeat(indent_n);
        return sg_wrap(s.trim_start_matches(' '), w - indent_n)
            .into_iter()
            .map(|l| format!("{pad}{l}"))
            .collect();
    }
    let mut out = Vec::new();
    let mut cur = String::new();
    let mut cur_w = 0usize;
    for word in s.split_whitespace() {
        let ww = UnicodeWidthStr::width(word);
        if ww > w {
            if !cur.is_empty() {
                out.push(std::mem::take(&mut cur));
            }
            let mut chunk = String::new();
            let mut cw = 0usize;
            for ch in word.chars() {
                let cwidth = UnicodeWidthChar::width(ch).unwrap_or(1).max(1);
                if cw + cwidth > w && !chunk.is_empty() {
                    out.push(std::mem::take(&mut chunk));
                    cw = 0;
                }
                chunk.push(ch);
                cw += cwidth;
            }
            cur = chunk;
            cur_w = cw;
            continue;
        }
        if cur_w == 0 {
            cur = word.to_string();
            cur_w = ww;
        } else if cur_w + 1 + ww <= w {
            cur.push(' ');
            cur.push_str(word);
            cur_w += 1 + ww;
        } else {
            out.push(std::mem::take(&mut cur));
            cur = word.to_string();
            cur_w = ww;
        }
    }
    if !cur.is_empty() {
        out.push(cur);
    }
    if out.is_empty() {
        out.push(String::new());
    }
    out
}

/// One placed node. `kids` are parallel children (live subagents) that hang
/// side by side beneath this node and rejoin the spine below.
struct SgLay {
    glyph: String,
    glyph_hue: Color,
    title: String,
    dur: String,
    hue: Color,
    details: Vec<(String, Color)>,
    kids: Vec<SgLay>,
    double: bool,
    x: usize,
    y: usize,
    h: usize,
    cell_idx: Option<usize>,
    run_id: Option<u64>,
}

impl SgLay {
    fn new(
        glyph: &str,
        glyph_hue: Color,
        title: &str,
        dur: &str,
        hue: Color,
        raw: Vec<(String, Color)>,
    ) -> Self {
        Self::new_with_cell(glyph, glyph_hue, title, dur, hue, raw, None)
    }

    fn new_with_cell(
        glyph: &str,
        glyph_hue: Color,
        title: &str,
        dur: &str,
        hue: Color,
        raw: Vec<(String, Color)>,
        cell_idx: Option<usize>,
    ) -> Self {
        let mut details: Vec<(String, Color)> = Vec::new();
        for (text, c) in raw {
            for w in sg_wrap(&text, SG_TEXT_W) {
                details.push((w, c));
            }
        }
        if details.len() > SG_MAX_DETAIL {
            details.truncate(SG_MAX_DETAIL);
            details.push(("…".to_string(), theme::FAINT()));
        }
        let h = 3 + details.len();
        Self {
            glyph: glyph.to_string(),
            glyph_hue,
            title: title.to_string(),
            dur: dur.to_string(),
            hue,
            details,
            kids: Vec::new(),
            double: false,
            x: 0,
            y: 0,
            h,
            cell_idx,
            run_id: None,
        }
    }

    fn center(&self) -> usize {
        self.x + SG_NODE_W / 2
    }
}

/// Width the node and its parallel children occupy together.
fn sg_span_w(n: &SgLay) -> usize {
    if n.kids.is_empty() {
        SG_NODE_W
    } else {
        let k = n.kids.len();
        SG_NODE_W.max(k * SG_NODE_W + SG_GAP * (k - 1))
    }
}

/// Rows from this node's top border to the bottom of its fan-in rail.
fn sg_subtree_h(n: &SgLay) -> usize {
    if n.kids.is_empty() {
        n.h
    } else {
        let kh = n.kids.iter().map(|k| k.h).max().unwrap_or(0);
        n.h + 2 + kh + 1
    }
}

fn sg_draw_box(c: &mut SgCanvas, n: &SgLay) {
    let st = Style::default().fg(n.hue);
    let (tl, tr, bl, br, hz, vt) = if n.double {
        ('╔', '╗', '╚', '╝', '═', '║')
    } else {
        ('┌', '┐', '└', '┘', '─', '│')
    };
    let (x, y, w, h) = (n.x, n.y, SG_NODE_W, n.h);
    for i in 1..w - 1 {
        c.put(x + i, y, hz, st);
        c.put(x + i, y + h - 1, hz, st);
    }
    c.put(x, y, tl, st);
    c.put(x + w - 1, y, tr, st);
    c.put(x, y + h - 1, bl, st);
    c.put(x + w - 1, y + h - 1, br, st);
    for j in 1..h - 1 {
        c.put(x, y + j, vt, st);
        c.put(x + w - 1, y + j, vt, st);
    }

    // Duration rides in the bottom border, right-aligned.
    let dw = UnicodeWidthStr::width(n.dur.as_str());
    if dw > 0 && dw + 6 < w {
        let dx = x + w - 2 - dw;
        c.put(dx - 1, y + h - 1, ' ', st);
        c.text(dx, y + h - 1, &n.dur, theme::style_faint());
        c.put(dx + dw, y + h - 1, ' ', st);
    }

    // Header row: glyph carries state, title carries identity — two channels.
    let gw = UnicodeWidthStr::width(n.glyph.as_str()).max(1);
    c.text(x + 2, y + 1, &n.glyph, Style::default().fg(n.glyph_hue));
    let title = clip_to(&n.title, SG_TEXT_W.saturating_sub(gw + 1));
    c.text(
        x + 2 + gw + 1,
        y + 1,
        &title,
        Style::default().fg(n.hue).add_modifier(Modifier::BOLD),
    );

    for (i, (d, hue)) in n.details.iter().enumerate() {
        c.text(x + 2, y + 2 + i, d, Style::default().fg(*hue));
    }
}

// ── sidegraph forest: categorized trees ───────────────────────────────────────
// Many trees per category, live tools own tree delegated on completion.

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
enum SgCat {
    Main,
    Search,
    Edit,
    Exec,
    Agent,
    Knowledge,
    Other,
}

fn sg_cat_for_tool(name: &str) -> SgCat {
    match name {
        // search / read
        "read_file" | "list_dir" | "sgrep" | "ast_grep" | "grep" | "glob" | "git_status"
        | "git_diff" | "slop_scan" | "web_fetch" | "web_search" | "look" | "browser"
        | "terminal_browser" => SgCat::Search,
        // editing
        "write_file" | "edit_file" | "multi_edit" | "apply_patch" | "hashline_edit" => SgCat::Edit,
        // execution
        "bash" | "extract_frames" | "excalidraw" | "tldraw" => SgCat::Exec,
        // agent / delegation
        "agent" | "omp" | "fractal" | "enclave" => SgCat::Agent,
        // knowledge / memory / planning
        "graphify" | "graphjin" | "plur" | "ruflo" | "memory" | "skill" | "todo_write"
        | "submit_plan" | "akarso" | "executor" | "penecho" | "t3code" => SgCat::Knowledge,
        _ => SgCat::Other,
    }
}

fn sg_cat_hue(cat: SgCat) -> Color {
    match cat {
        SgCat::Main => theme::VIOLET(),

        SgCat::Search => theme::CYAN(),
        SgCat::Edit => theme::SUCCESS(),
        SgCat::Exec => theme::AMBER(),
        SgCat::Agent => theme::NUR_GOLD_SKY(),
        SgCat::Knowledge => theme::INDIGO(),
        SgCat::Other => theme::MUTED(),
    }
}

fn sg_cat_order(cat: SgCat) -> usize {
    match cat {
        SgCat::Main => 0,
        SgCat::Search => 1,
        SgCat::Edit => 2,
        SgCat::Exec => 3,
        SgCat::Agent => 4,
        SgCat::Knowledge => 5,
        SgCat::Other => 6,
    }
}

struct SgToolTrack {
    name: String,
    cat: SgCat,
    /// Category colour for the track's own links, so a column reads as
    /// search / edit / exec / … at a glance. Costs nothing per frame: the
    /// canvas is cached by fingerprint and this only changes a style.
    hue: Color,
    nodes: Vec<SgLay>,
}

struct SgForest {
    root: SgLay,
    main: Vec<SgLay>,
    live: Vec<SgLay>,
    tool_tracks: Vec<SgToolTrack>,
    back_edge: Option<(usize, usize)>,
}

fn track_content_width(nodes: &[SgLay]) -> usize {
    nodes.iter().map(sg_span_w).max().unwrap_or(SG_NODE_W)
}

fn sg_build_forest(
    model: &crate::tui::app::SideGraphModel,
    this_turn: &[crate::agent::swarm::AgentRun],
    tick: Duration,
    running: bool,
) -> SgForest {
    use crate::tui::app::{SgNode, SgState};
    use std::collections::HashMap;

    let rq = if model.query.is_empty() {
        "(no query yet — send a prompt)".to_string()
    } else {
        model.query.clone()
    };
    let mut root = SgLay::new(
        "■",
        theme::NUR_GOLD(),
        "root prompt",
        "",
        theme::CYAN(),
        vec![(rq, theme::style_status().fg.unwrap_or(theme::MUTED()))],
    );
    root.double = true;

    let mut main: Vec<SgLay> = Vec::new();
    let mut live: Vec<SgLay> = Vec::new();
    let mut map: HashMap<String, Vec<SgLay>> = HashMap::new();
    let mut last_thinking: Option<usize> = None;
    let mut back_edge: Option<(usize, usize)> = None;

    if model.nodes.is_empty() && running {
        main.push(SgLay::new(
            theme::spinner_frame(tick),
            theme::NUR_GOLD(),
            "thinking",
            "",
            theme::VIOLET(),
            Vec::new(),
        ));
    }

    let n_nodes = model.nodes.len();
    for (i, node) in model.nodes.iter().enumerate() {
        let is_last = i + 1 == n_nodes;
        match node {
            SgNode::Thinking {
                excerpt,
                live: l,
                started,
                duration,
                cell_idx,
            } => {
                let (glyph, ghue, dur) = if *l {
                    (
                        theme::spinner_frame(tick).to_string(),
                        theme::NUR_GOLD(),
                        theme::fmt_elapsed_live(started.elapsed()),
                    )
                } else {
                    (
                        "◇".to_string(),
                        theme::VIOLET(),
                        duration.map(theme::fmt_duration).unwrap_or_default(),
                    )
                };
                last_thinking = Some(main.len());
                main.push(SgLay::new_with_cell(
                    &glyph,
                    ghue,
                    "reasoning",
                    &dur,
                    theme::VIOLET(),
                    vec![(excerpt.clone(), theme::MUTED())],
                    Some(*cell_idx),
                ));
            }
            SgNode::Tool {
                name,
                args_formatted,
                result_formatted,
                state,
                started,
                duration,
                agent,
                cell_idx,
            } => {
                let (glyph, hue, dur) = match state {
                    SgState::Running => (
                        theme::spinner_frame(tick).to_string(),
                        theme::NUR_GOLD(),
                        theme::fmt_elapsed_live(started.elapsed()),
                    ),
                    SgState::Ok => (
                        "✓".to_string(),
                        theme::SUCCESS(),
                        duration.map(theme::fmt_duration).unwrap_or_default(),
                    ),
                    SgState::Failed => (
                        "✗".to_string(),
                        theme::ERROR(),
                        duration.map(theme::fmt_duration).unwrap_or_default(),
                    ),
                };
                let mut raw: Vec<(String, Color)> = args_formatted
                    .iter()
                    .map(|a| (a.clone(), theme::NUR_GOLD_SKY()))
                    .collect();
                if let Some(res) = result_formatted {
                    let rhue = if matches!(state, SgState::Failed) {
                        theme::ERROR()
                    } else {
                        theme::SUCCESS()
                    };
                    raw.extend(res.iter().map(|r| (r.clone(), rhue)));
                }
                let show_children = *agent
                    && !this_turn.is_empty()
                    && (is_last || matches!(state, SgState::Running));
                let mut lay =
                    SgLay::new_with_cell(&glyph, hue, name, &dur, hue, raw, Some(*cell_idx));
                if show_children {
                    let mut children = this_turn.to_vec();
                    children.sort_by_key(|r| {
                        (
                            r.state != crate::agent::swarm::RunState::Running,
                            std::cmp::Reverse(r.id),
                        )
                    });
                    let shown = SG_MAX_KIDS.min(children.len());
                    if children.len() > shown {
                        lay.details.push((
                            format!("… +{} more subagents", children.len() - shown),
                            theme::FAINT(),
                        ));
                        lay.h += 1;
                    }
                    for run in children.iter().take(shown) {
                        let (chue, cglyph) = run_look(run.state, tick);
                        let elapsed = if run.state == crate::agent::swarm::RunState::Running {
                            theme::fmt_elapsed_live(run.elapsed())
                        } else {
                            theme::fmt_duration(run.elapsed())
                        };
                        let mut kid_details: Vec<(String, Color)> = Vec::new();
                        kid_details.push((run.task.clone(), theme::MUTED()));
                        if let Some(t) = run.tool.as_deref() {
                            let short: String = t.chars().take(32).collect();
                            let ell = if t.chars().count() > 32 { "…" } else { "" };
                            kid_details.push((format!("⚒ {}{}", short, ell), chue));
                        }
                        if !run.activity.trim().is_empty() {
                            let act = run.activity.lines().next().unwrap_or("").trim();
                            if !act.is_empty() && act != run.task {
                                let clipped: String = act.chars().take(40).collect();
                                let ell = if act.chars().count() > 40 { "…" } else { "" };
                                kid_details.push((format!("{clipped}{ell}"), theme::FAINT()));
                            }
                        }
                        if run.tools_done > 0 || run.tokens > 0 {
                            let mut stats = format!("{}⚒", run.tools_done);
                            if run.tools_failed > 0 {
                                stats.push_str(&format!(" {}✗", run.tools_failed));
                            }
                            if run.tokens > 0 {
                                stats.push_str(&format!(" {} tok", run.tokens));
                            }
                            kid_details.push((stats, theme::FAINT()));
                        }
                        let mut kid = SgLay::new(
                            &cglyph.to_string(),
                            chue,
                            &format!("#{}·{}", run.id, run.kind),
                            &elapsed,
                            chue,
                            kid_details,
                        );
                        kid.run_id = Some(run.id);
                        lay.kids.push(kid);
                    }
                }
                if matches!(state, SgState::Running) {
                    live.push(lay);
                } else {
                    map.entry(name.clone()).or_default().push(lay);
                }
            }
            SgNode::Answering {
                text_excerpt,
                cell_idx,
            } => main.push(SgLay::new_with_cell(
                "✎",
                theme::CYAN(),
                "answering",
                "",
                theme::CYAN(),
                vec![(text_excerpt.clone(), theme::MUTED())],
                Some(*cell_idx),
            )),
            SgNode::Steer { text, cell_idx } => {
                if let Some(t) = last_thinking {
                    back_edge = Some((main.len(), t));
                }
                main.push(SgLay::new_with_cell(
                    "↻",
                    theme::WARN(),
                    "steer",
                    "",
                    theme::WARN(),
                    vec![(text.clone(), theme::MUTED())],
                    Some(*cell_idx),
                ));
            }
            SgNode::Queued { text } => main.push(SgLay::new(
                "↗",
                theme::MUTED(),
                "queued",
                "",
                theme::MUTED(),
                vec![(text.clone(), theme::MUTED())],
            )),
            SgNode::Done {
                duration,
                interrupted,
                cell_idx,
            } => {
                let (glyph, hue, status_str) = if *interrupted {
                    ("◼", theme::WARN(), "interrupted")
                } else {
                    ("✓", theme::SUCCESS(), "completed")
                };
                main.push(SgLay::new_with_cell(
                    glyph,
                    hue,
                    "turn",
                    &theme::fmt_duration(*duration),
                    hue,
                    vec![(status_str.to_string(), hue)],
                    Some(*cell_idx),
                ));
            }
            SgNode::Prompt { text, cell_idx } => {
                // Prompt nodes are double-bordered like root, titled "prompt"
                let mut lay = SgLay::new_with_cell(
                    "■",
                    theme::CYAN(),
                    "prompt",
                    "",
                    theme::CYAN(),
                    vec![(text.clone(), theme::MUTED())],
                    Some(*cell_idx),
                );
                lay.double = true;
                main.push(lay);
            }
        }
    }

    let mut tool_tracks: Vec<SgToolTrack> = map
        .into_iter()
        .map(|(name, nodes)| {
            let cat = sg_cat_for_tool(&name);
            SgToolTrack {
                name,
                cat,
                hue: sg_cat_hue(cat),
                nodes,
            }
        })
        .collect();
    // sort by category order then name to keep stable, grouped view
    tool_tracks.sort_by(|a, b| {
        sg_cat_order(a.cat)
            .cmp(&sg_cat_order(b.cat))
            .then_with(|| a.name.cmp(&b.name))
    });

    SgForest {
        root,
        main,
        live,
        tool_tracks,
        back_edge,
    }
}

/// Cheap change-detection fingerprint for the sidegraph render cache.
///
/// Covers everything that affects the painted pixels: each model node's kind +
/// state + duration + a short text hash, plus every swarm run's live-visible
/// fields, plus a spinner phase (the caller passes 0 when nothing is animating
/// so a frozen graph never rebuilds). Panning/scrolling is NOT included — those
/// only change the scroll offset applied at render time, never the canvas.
fn sidegraph_fingerprint(
    model: &crate::tui::app::SideGraphModel,
    runs: &[crate::agent::swarm::AgentRun],
    spin_phase: u8,
) -> u64 {
    use std::hash::{Hash, Hasher};
    let mut h = std::collections::hash_map::DefaultHasher::new();
    spin_phase.hash(&mut h);
    model.running.hash(&mut h);
    // PERF-B: fold in the precomputed structural fingerprint instead of
    // re-hashing every node each frame. `nodes_fp` is computed once per model
    // rebuild (per turn-event) in `build_sidegraph_model`, so this loop is now
    // O(1) w.r.t. session history — only the bounded swarm runs (≤ HISTORY_CAP)
    // are hashed live.
    model.nodes_fp.hash(&mut h);
    for r in runs {
        r.id.hash(&mut h);
        r.state.hash(&mut h);
        r.tool.as_deref().map(|t| t.len()).hash(&mut h);
        r.tool.hash(&mut h);
        r.activity.len().hash(&mut h);
        r.tools_done.hash(&mut h);
        r.tools_failed.hash(&mut h);
        r.tokens.hash(&mut h);
    }
    h.finish()
}

/// Collect click-to-peek hit-boxes from a painted forest. Node boxes map to a
/// transcript `cell_idx`; subagent kid boxes map to a swarm `run_id`. Coords are
/// in canvas space; the mouse mapper subtracts the current scroll to test them.
fn collect_sidegraph_hits(
    forest: &SgForest,
    zoom: u8,
    hits: &mut Vec<crate::tui::app::SideGraphHit>,
    swarm_hits: &mut Vec<crate::tui::app::SwarmHit>,
) {
    let box_h = |n: &SgLay| if zoom >= 1 { 1usize } else { n.h };
    let mut push = |nodes: &[SgLay]| {
        for n in nodes {
            if let Some(ci) = n.cell_idx {
                hits.push(crate::tui::app::SideGraphHit {
                    cell_idx: ci,
                    x: n.x,
                    y: n.y,
                    w: SG_NODE_W,
                    h: box_h(n),
                });
            }
            for kid in &n.kids {
                if let Some(rid) = kid.run_id {
                    swarm_hits.push(crate::tui::app::SwarmHit {
                        run_id: rid,
                        x: kid.x,
                        y: kid.y,
                        w: SG_NODE_W,
                        h: box_h(kid),
                    });
                }
            }
        }
    };
    push(&forest.main);
    push(&forest.live);
    for tt in &forest.tool_tracks {
        push(&tt.nodes);
    }
}

/// Zoom-aware paint. `zoom==0` paints the full detailed canvas; higher levels
/// compact each node to a single labelled row (`zoom==1`) or a glyph dot
/// (`zoom==2`) BEFORE layout, so the whole graph shrinks vertically — a form of
/// zoom-out that never touches the transcript, the window, or the model. Node
/// x/y are still assigned by the same layout so hit-testing stays correct.
fn sg_paint_forest_zoom(forest: &mut SgForest, panel_w: usize, zoom: u8) -> SgCanvas {
    if zoom == 0 {
        return sg_paint_forest(forest, panel_w);
    }
    // Compact every node in place: drop details, and at zoom 2 drop the title
    // text too (glyph + short id only). `h` recomputed so layout tightens.
    let compact = |n: &mut SgLay| {
        n.details.clear();
        if zoom >= 2 {
            // minimap: keep the glyph, shrink the title to its first token
            let first: String = n
                .title
                .split_whitespace()
                .next()
                .unwrap_or("")
                .chars()
                .take(6)
                .collect();
            n.title = first;
        }
        n.h = 3; // top border + single content row + bottom border
    };
    for n in forest.main.iter_mut() {
        compact(n);
        for k in n.kids.iter_mut() {
            compact(k);
        }
    }
    for n in forest.live.iter_mut() {
        compact(n);
        for k in n.kids.iter_mut() {
            compact(k);
        }
    }
    for tt in forest.tool_tracks.iter_mut() {
        for n in tt.nodes.iter_mut() {
            compact(n);
            for k in n.kids.iter_mut() {
                compact(k);
            }
        }
    }
    compact(&mut forest.root);
    sg_paint_forest(forest, panel_w)
}

fn sg_paint_forest(forest: &mut SgForest, panel_w: usize) -> SgCanvas {
    // v0.25.1 anchored layout:
    // - root + main (prompt/steer/thinking/answering/done) + live (active tool) share
    //   the same X anchor on the left. This keeps the active column's arrow
    //   fixed under root (or subsequent prompt/steer) and active box registered
    //   under that arrow, regardless of how many side tracks appear.
    // - tool tracks (grouped completed tools) extend to the right of the anchor.
    // - canvas grows to the right, never shifting the anchor.

    let main_w = if !forest.main.is_empty() {
        track_content_width(&forest.main)
    } else {
        0
    };
    let live_w = if !forest.live.is_empty() {
        track_content_width(&forest.live)
    } else {
        0
    };
    let central_w = main_w.max(live_w).max(SG_NODE_W);
    let tool_widths: Vec<usize> = forest
        .tool_tracks
        .iter()
        .map(|tt| track_content_width(&tt.nodes))
        .collect();

    let gap = SG_GAP + 1;
    let gutter = if forest.back_edge.is_some() { 16 } else { 1 };
    let anchor_x: usize = 2; // fixed left edge for the central column
                             // The central column's CENTER is the anchor point that root, main, and live
                             // all share. Fixing the center (not the left edge) keeps the root ┬, the
                             // fan-out rail, and every ▼ vertically aligned even when a fan-out node
                             // makes `central_w` wider than a single box (M2 fix: previously the root
                             // connector at cx_root=x+13 fell left of the rail span and drew into blank).
    let central_center = anchor_x + central_w / 2;

    // total width = central column + gaps + side tracks (+ right gutter)
    let side_total: usize =
        tool_widths.iter().sum::<usize>() + gap * tool_widths.len().saturating_sub(1);
    let total_needed = anchor_x
        + central_w
        + if !tool_widths.is_empty() { gap * 2 } else { 0 }
        + side_total
        + gutter
        + 2;
    let canvas_w = total_needed.max(panel_w);

    let canvas_h_estimate = {
        let mut h = 0usize;
        h += forest.root.h + 3;
        for n in &forest.main {
            h += sg_subtree_h(n) + 2;
        }
        for n in &forest.live {
            h += sg_subtree_h(n) + 2;
        }
        for tt in &forest.tool_tracks {
            let mut th = 0usize;
            for n in &tt.nodes {
                th += sg_subtree_h(n) + 2;
            }
            h = h.max(th);
        }
        h + 10
    };

    // place root centered on the shared central_center (not left-aligned)
    forest.root.x = central_center.saturating_sub(SG_NODE_W / 2);
    forest.root.y = 0;

    let rail_y = forest.root.y + forest.root.h;
    let first_y = rail_y + 2;

    // helper to layout a slice at fixed tx
    let layout_track = |nodes: &mut Vec<SgLay>, tx: usize, tw: usize, start_y: usize| -> usize {
        let tc = tx + tw / 2;
        let mut y = start_y;
        for n in nodes.iter_mut() {
            n.x = tc.saturating_sub(SG_NODE_W / 2);
            n.y = y;
            if !n.kids.is_empty() {
                let k = n.kids.len();
                let kids_w = k * SG_NODE_W + SG_GAP * (k - 1);
                let kleft = tc.saturating_sub(kids_w / 2);
                let ky = y + n.h + 2;
                let kh = n.kids.iter().map(|kd| kd.h).max().unwrap_or(0);
                for (i, kid) in n.kids.iter_mut().enumerate() {
                    kid.x = kleft + i * (SG_NODE_W + SG_GAP);
                    kid.y = ky;
                    kid.h = kh;
                }
            }
            y += sg_subtree_h(n) + 2;
        }
        y
    };

    // layout central spine: main then live stacked, sharing central_center
    let central_tx = central_center.saturating_sub(central_w / 2);
    let central_tw = central_w;
    let mut max_y = first_y;
    let mut main_end = first_y;
    if !forest.main.is_empty() {
        main_end = layout_track(&mut forest.main, central_tx, central_tw, first_y);
        max_y = max_y.max(main_end);
    }
    if !forest.live.is_empty() {
        let live_start = if forest.main.is_empty() {
            first_y
        } else {
            main_end
        };
        let live_end = layout_track(&mut forest.live, central_tx, central_tw, live_start);
        max_y = max_y.max(live_end);
    }

    // layout side tracks to the right of the central column's right edge
    let mut side_xs: Vec<usize> = Vec::new();
    let mut cur_x = central_tx + central_w + gap * 2;
    for w in &tool_widths {
        side_xs.push(cur_x);
        cur_x += *w + gap;
    }
    for (tt, &tx) in forest.tool_tracks.iter_mut().zip(side_xs.iter()) {
        let tw = track_content_width(&tt.nodes);
        let y_end = layout_track(&mut tt.nodes, tx, tw, first_y);
        max_y = max_y.max(y_end);
    }

    // build centers for rail
    let mut centers: Vec<usize> = Vec::new();
    let mut center_kinds: Vec<SgCat> = Vec::new();
    if !forest.main.is_empty() || !forest.live.is_empty() {
        centers.push(central_tx + central_tw / 2);
        center_kinds.push(SgCat::Main);
    }
    for (i, &sx) in side_xs.iter().enumerate() {
        let tw = tool_widths[i];
        centers.push(sx + tw / 2);
        center_kinds.push(forest.tool_tracks[i].cat);
    }

    let canvas_h = max_y
        .saturating_sub(1)
        .max(forest.root.h + 2)
        .max(canvas_h_estimate);
    let mut c = SgCanvas::new(canvas_w, canvas_h.max(1));
    let edge = theme::style_faint();

    // root box
    sg_draw_box(&mut c, &forest.root);
    let cx_root = forest.root.center();
    c.put(
        cx_root,
        forest.root.y + forest.root.h - 1,
        '┬',
        Style::default().fg(forest.root.hue),
    );

    // fan-out rail from root to all centers — but active column is anchored
    // directly under root, so its ▼ stays fixed.
    if !centers.is_empty() {
        let lc = *centers.first().unwrap();
        let rc = *centers.last().unwrap();
        for x in lc..=rc {
            let is_root = x == cx_root;
            let is_center = centers.contains(&x);
            let left = x > lc;
            let right = x < rc;
            let ch = sg_junction(is_root, is_center, left, right);
            c.put(x, rail_y, ch, edge);
        }
        // Each column's arrowhead carries its category colour; the rail stays faint.
        for (&tc, &kind) in centers.iter().zip(center_kinds.iter()) {
            c.put(tc, rail_y + 1, '▼', Style::default().fg(sg_cat_hue(kind)));
        }

        // draw central main then live (stacked same X)
        // `link` styles the vertical links between a column's own nodes: faint
        // on the central spine, the track colour on a tool track.
        let mut draw_nodes = |nodes: &[SgLay], tc: usize, link: Style| {
            for (i, n) in nodes.iter().enumerate() {
                sg_draw_box(&mut c, n);
                if !n.kids.is_empty() {
                    let lc_k = n.kids.first().map(|k| k.center()).unwrap_or(tc);
                    let rc_k = n.kids.last().map(|k| k.center()).unwrap_or(tc);
                    let kid_centers: Vec<usize> = n.kids.iter().map(|k| k.center()).collect();
                    c.put(tc, n.y + n.h - 1, '┬', Style::default().fg(n.hue));
                    let rail = n.y + n.h;
                    for x in lc_k..=rc_k {
                        let ch = sg_junction(x == tc, kid_centers.contains(&x), x > lc_k, x < rc_k);
                        c.put(x, rail, ch, edge);
                    }
                    for kid in &n.kids {
                        c.put(kid.center(), rail + 1, '▼', edge);
                        sg_draw_box(&mut c, kid);
                    }
                    let kb = n.kids.iter().map(|k| k.y + k.h - 1).max().unwrap_or(rail);
                    let fin_y = kb + 1;
                    for kid in &n.kids {
                        c.put(
                            kid.center(),
                            kid.y + kid.h - 1,
                            '┴',
                            Style::default().fg(kid.hue),
                        );
                    }
                    let continues = i + 1 < nodes.len();
                    for x in lc_k..=rc_k {
                        let ch = sg_junction(
                            kid_centers.contains(&x),
                            continues && x == tc,
                            x > lc_k,
                            x < rc_k,
                        );
                        c.put(x, fin_y, ch, edge);
                    }
                    if continues {
                        let next_y = nodes[i + 1].y;
                        if next_y > fin_y + 1 {
                            c.vline(tc, fin_y + 1, next_y - 2, link);
                            c.put(tc, next_y - 1, '▼', link);
                        }
                    }
                } else if i + 1 < nodes.len() {
                    let next_y = nodes[i + 1].y;
                    c.put(tc, n.y + n.h - 1, '┬', Style::default().fg(n.hue));
                    if next_y >= 2 {
                        c.vline(tc, n.y + n.h, next_y - 2, link);
                    }
                    c.put(tc, next_y - 1, '▼', link);
                }
            }
        };

        if !forest.main.is_empty() {
            let tc = centers[0];
            draw_nodes(&forest.main, tc, edge);
        }
        if !forest.live.is_empty() {
            let tc = centers[0];
            draw_nodes(&forest.live, tc, edge);
        }
        for (idx, tt) in forest.tool_tracks.iter().enumerate() {
            let center_idx = if forest.main.is_empty() && forest.live.is_empty() {
                idx
            } else {
                idx + 1
            };
            if center_idx < centers.len() {
                let tc = centers[center_idx];
                draw_nodes(&tt.nodes, tc, Style::default().fg(tt.hue));
            }
        }

        // back-edge (steer re-entry) drawn on far right gutter
        if let Some((from_i, to_i)) = forest.back_edge {
            if from_i < forest.main.len() && to_i < forest.main.len() {
                let from_node = &forest.main[from_i];
                let to_node = &forest.main[to_i];
                let st = Style::default().fg(theme::WARN());
                let (fx, fy, fh) = (from_node.x, from_node.y, from_node.h);
                let (tx_, ty, _th) = (to_node.x, to_node.y, to_node.h);
                let fy_mid = fy + fh / 2;
                let ty_mid = ty + to_node.h / 2;
                let gx = canvas_w - gutter - 1;
                if gx > fx + SG_NODE_W && ty_mid < fy_mid {
                    for x in (fx + SG_NODE_W)..gx {
                        c.put(x, fy_mid, '─', st);
                    }
                    c.put(gx, fy_mid, '┘', st);
                    for yy in (ty_mid + 1)..fy_mid {
                        c.put(gx, yy, '│', st);
                    }
                    c.put(gx, ty_mid, '┐', st);
                    for x in (tx_ + SG_NODE_W + 1)..gx {
                        c.put(x, ty_mid, '─', st);
                    }
                    c.put(tx_ + SG_NODE_W, ty_mid, '◄', st);
                    c.text(gx + 2, ty_mid, "↻ re-entry", st);
                }
            }
        }
    }

    c
}

/// Truncate to `width` display columns, marking the cut with an ellipsis.
fn clip_to(text: &str, width: usize) -> String {
    if UnicodeWidthStr::width(text) <= width {
        return text.to_string();
    }
    let mut out = String::new();
    let mut used = 0usize;
    for ch in text.chars() {
        let cw = UnicodeWidthStr::width(ch.to_string().as_str());
        if used + cw + 1 > width {
            break;
        }
        out.push(ch);
        used += cw;
    }
    out.push('…');
    out
}

/// Hard-clip a styled line to `width` columns, keeping styles intact. The last
/// line of defence for the card's "never wider than the viewport" invariant —
/// composed rows can only get shorter, never wrap.
fn clip_line(line: Line<'static>, width: usize) -> Line<'static> {
    let total: usize = line
        .spans
        .iter()
        .map(|s| UnicodeWidthStr::width(s.content.as_ref()))
        .sum();
    if total <= width {
        return line;
    }
    let mut out: Vec<Span<'static>> = Vec::new();
    let mut used = 0usize;
    for span in line.spans {
        let w = UnicodeWidthStr::width(span.content.as_ref());
        if used + w <= width.saturating_sub(1) {
            used += w;
            out.push(span);
            continue;
        }
        let room = width.saturating_sub(1).saturating_sub(used);
        if room > 0 {
            let text = clip_to(span.content.as_ref(), room + 1);
            used += UnicodeWidthStr::width(text.as_str());
            out.push(Span::styled(text, span.style));
        }
        break;
    }
    if used < width {
        out.push(Span::styled("…".to_string(), theme::style_faint()));
    }
    Line::from(out)
}

fn swarm_footer(overflow: usize, live: bool, compact: bool) -> String {
    let mut s = String::from("  ");
    if overflow > 0 {
        s.push_str(&format!("+{overflow} more · "));
    }
    s.push_str(match (live, compact) {
        (true, true) => "live · /swarm off",
        (true, false) => "updates live · /swarm off to freeze · /swarm clear to drop finished",
        (false, true) => "frozen · /swarm",
        (false, false) => "frozen · /swarm to resume",
    });
    s
}

/// One agent as a single dense row, for terminals too narrow to frame a pane.
fn compact_row(run: &crate::agent::swarm::AgentRun, width: usize, tick: Duration) -> Line<'static> {
    use crate::agent::swarm::RunState;
    let running = run.state == RunState::Running;
    let (hue, glyph) = run_look(run.state, tick);
    let elapsed = if running {
        theme::fmt_elapsed_live(run.elapsed())
    } else {
        theme::fmt_duration(run.elapsed())
    };
    let head = format!("{glyph} {}·{} ", run.id, run.kind);
    // Shed the trailing stats before the body: knowing *what* an agent is doing
    // beats knowing how long it has been at it once space runs out.
    let budget = width
        .saturating_sub(2)
        .saturating_sub(UnicodeWidthStr::width(head.as_str()));
    let tail = [
        format!(" {elapsed} {}⚒", run.tools_done),
        format!(" {elapsed}"),
        String::new(),
    ]
    .into_iter()
    .find(|t| budget.saturating_sub(UnicodeWidthStr::width(t.as_str())) >= 6)
    .unwrap_or_default();
    let room = budget.saturating_sub(UnicodeWidthStr::width(tail.as_str()));
    let body = run.tool.as_deref().unwrap_or(&run.activity);
    let body = clip_to(body, room);
    let pad = room.saturating_sub(UnicodeWidthStr::width(body.as_str()));
    clip_line(
        Line::from(vec![
            Span::styled("  ".to_string(), theme::style_faint()),
            Span::styled(head, Style::default().fg(hue)),
            Span::styled(body, theme::style_status()),
            Span::styled(" ".repeat(pad), theme::style_faint()),
            Span::styled(tail, theme::style_faint()),
        ]),
        width,
    )
}

/// Paint one agent pane into the shared canvas.
fn draw_pane(
    canvas: &mut grid::Canvas,
    rect: Rect,
    run: &crate::agent::swarm::AgentRun,
    detail: bool,
    tick: Duration,
) {
    use crate::agent::swarm::RunState;
    if rect.width < 8 || rect.height < 3 {
        return;
    }
    let running = run.state == RunState::Running;
    let (hue, glyph) = run_look(run.state, tick);
    let border = Style::default().fg(if running {
        theme::dim(hue, 0.55)
    } else {
        theme::BORDER()
    });

    canvas.frame(rect, border, None);

    let x = rect.x as usize + 2;
    let inner_w = rect.width.saturating_sub(4) as usize;
    let right = rect.x as usize + rect.width as usize - 2;
    let top = rect.y as usize;
    let last = rect.y as usize + rect.height as usize - 1;

    // Title woven into the top border: "╭ ⠋ 3·explore ──── 12.4s ─╮". The id
    // makes a pane referable ("what is #3 doing") when several are in flight.
    let elapsed = if running {
        theme::fmt_elapsed_live(run.elapsed())
    } else {
        theme::fmt_duration(run.elapsed())
    };
    // Provider rides in the title: a cross-provider fan-out is only believable
    // if you can see, per pane, where that child actually ran.
    let title = match run.provider.trim() {
        "" => format!("{glyph} {}·{}", run.id, run.kind),
        p => format!("{glyph} {}·{} ⇢ {p}", run.id, run.kind),
    };
    let title_room = inner_w.saturating_sub(elapsed.chars().count() + 3);
    canvas.text(x - 1, top, " ", border, 1);
    let used = canvas.text_clipped(
        x,
        top,
        &title,
        Style::default().fg(hue).add_modifier(Modifier::BOLD),
        title_room,
    );
    canvas.text(x + used, top, " ", border, 1);
    canvas.text_right(
        right,
        top,
        &format!(" {elapsed} "),
        theme::style_duration_chip(running),
    );

    // Body rows: task, current tool, (detail: status), then the trace pinned to
    // the last inner row so panes of different heights still line up.
    let mut y = rect.y as usize + 1;
    if y < last {
        canvas.text_clipped(x, y, &run.task, theme::style_assistant(), inner_w);
        y += 1;
    }
    if y < last {
        let (mark, style) = match (&run.tool, running) {
            (Some(_), _) => ("⚒ ", Style::default().fg(hue)),
            (None, true) => ("· ", theme::style_status()),
            (None, false) => ("· ", theme::style_faint()),
        };
        let label = run.tool.as_deref().unwrap_or(&run.activity);
        let used = canvas.text(x, y, mark, style, inner_w);
        canvas.text_clipped(x + used, y, label, style, inner_w.saturating_sub(used));
        y += 1;
    }
    if detail && y < last {
        let route = run.route_label();
        let line = if route.is_empty() {
            run.activity.clone()
        } else {
            format!("{route} — {}", run.activity)
        };
        canvas.text_clipped(x, y, &line, theme::style_faint(), inner_w);
    }

    let trace_y = last.saturating_sub(1);
    if trace_y > rect.y as usize {
        // Stats right-aligned; the activity trace flows into whatever is left.
        let mut stats = format!("{}⚒", run.tools_done);
        if run.tools_failed > 0 {
            stats.push_str(&format!(" {}✗", run.tools_failed));
        }
        if run.tokens > 0 {
            stats.push(' ');
            stats.push_str(&fmt_tokens(run.tokens));
        }
        let stats_w = UnicodeWidthStr::width(stats.as_str());
        canvas.text_right(right, trace_y, &stats, theme::style_faint());
        let trace_w = inner_w.saturating_sub(stats_w + 2);
        let trace = pulse_line(&run.pulse, trace_w, running, tick);
        canvas.text(
            x,
            trace_y,
            &trace,
            Style::default().fg(if running { hue } else { theme::dim(hue, 0.5) }),
            trace_w,
        );
    }
}

/// An attachment: the `◈ label · path` row, the picture inline under it
/// when `[theme] inline_images` is on (half-block rows, real pixels drawn
/// over them by `overlay_inline_images`), and the peek hint.
fn image_cell_lines(path: &str, label: &str, width: usize, out: &mut Vec<Line<'static>>) {
    let w = width.max(12);
    let accent = Style::default().fg(theme::NUR_GOLD());
    let faint = theme::style_faint();

    out.push(Line::default());
    out.push(Line::from(vec![
        Span::styled("◈ ".to_string(), accent),
        Span::styled(
            truncate(
                &format!("{label} · {}", image_cell_caption_path(path)),
                w.saturating_sub(4),
            ),
            faint,
        ),
    ]));
    #[cfg(feature = "image-peek")]
    if crate::terminal_image::enabled() {
        inline_image_rows(std::path::Path::new(path), width, out);
    }
    out.push(Line::from(Span::styled(
        "  click to peek",
        theme::style_faint(),
    )));
}

/// Cells whose layout includes inline images: attachments, and successful
/// image-producing tools in their compact form.
fn draws_inline_images(cell: &Cell) -> bool {
    match cell {
        Cell::Image { queued: false, .. } => true,
        #[cfg(feature = "image-peek")]
        Cell::Tool {
            name,
            ok: Some(true),
            expanded: false,
            ..
        } => crate::terminal_image::shows_images(name),
        _ => false,
    }
}

/// Columns an inline image may use in a transcript `width` wide.
#[cfg(feature = "image-peek")]
fn inline_image_cols(width: usize) -> u16 {
    width
        .saturating_sub(4)
        .min(crate::terminal_image::MAX_COLS as usize) as u16
}

/// The rows one inline image takes: half-blocks once rendered, the reserved
/// height (from the file header) while the background worker decodes it, or
/// one faint line saying why it cannot be shown.
#[cfg(feature = "image-peek")]
fn inline_image_rows(path: &std::path::Path, width: usize, out: &mut Vec<Line<'static>>) {
    use crate::terminal_image::State;
    let cols = inline_image_cols(width);
    if cols < 4 {
        return;
    }
    match crate::terminal_image::request(path, cols) {
        State::Ready(r) => {
            for row in &r.cells {
                out.push(halfblock_line(row));
            }
        }
        State::Pending(grid) => {
            // Never blank rows: the card frame drops trailing spacers, and
            // the reservation must hold the picture's full height.
            for i in 0..grid.rows {
                out.push(if i == 0 {
                    Line::from(Span::styled(RESERVED_ROW, theme::style_faint()))
                } else {
                    Line::from(Span::raw("\u{2800}"))
                });
            }
        }
        State::Failed(why) => out.push(Line::from(Span::styled(
            format!("  (no preview: {why})"),
            theme::style_faint(),
        ))),
    }
}

/// The first row of a picture still decoding.
const RESERVED_ROW: &str = "  ·  ·  ·";

fn is_reserved_row(line: &Line<'_>) -> bool {
    line.spans.first().is_some_and(|s| s.content == RESERVED_ROW)
}

/// One half-block row, indented like the label above it (the indent marks
/// it as a picture row). The colours are the picture's own pixels, not
/// theme roles.
#[cfg(feature = "image-peek")]
fn halfblock_line(row: &[crate::terminal_image::HalfCell]) -> Line<'static> {
    let mut spans = vec![Span::raw(super::app::PICTURE_INDENT)];
    for &cell in row {
        let (ch, fg, bg) = crate::terminal_image::half_glyph(cell);
        let mut style = Style::default();
        if let Some([r, g, b]) = fg {
            style = style.fg(ratatui::style::Color::Rgb(r, g, b));
        }
        if let Some([r, g, b]) = bg {
            style = style.bg(ratatui::style::Color::Rgb(r, g, b));
        }
        spans.push(Span::styled(ch.to_string(), style));
    }
    Line::from(spans)
}

/// Images a successful compact tool card draws under its line.
#[cfg(feature = "image-peek")]
fn tool_image_paths(app: &App, name: &str, args: &str, result: &Option<String>) -> Vec<std::path::PathBuf> {
    if !crate::terminal_image::enabled() || !crate::terminal_image::shows_images(name) {
        return Vec::new();
    }
    let limit = if name == "look" { 3 } else { 1 };
    crate::terminal_image::image_paths(args, result.as_deref().unwrap_or(""), &app.cwd, limit)
}

/// The pictures a cell draws, in layout order.
#[cfg(feature = "image-peek")]
fn inline_image_paths(app: &App, cell: &Cell) -> Vec<std::path::PathBuf> {
    if !crate::terminal_image::enabled() {
        return Vec::new();
    }
    match cell {
        Cell::Image {
            path,
            queued: false,
            ..
        } => vec![std::path::PathBuf::from(path)],
        Cell::Tool {
            name,
            args,
            result,
            ok: Some(true),
            expanded: false,
            ..
        } => tool_image_paths(app, name, args, result),
        _ => Vec::new(),
    }
}

#[cfg(feature = "image-peek")]
/// Each picture's rows inside a cell's final (wrapped, framed) layout:
/// `(first row, row count)`, found by the picture-row marker rather than
/// recomputed, so the card frame's edge rows cannot shift them.
fn picture_runs(rows: &[Line<'_>]) -> Vec<(usize, usize)> {
    let mut runs: Vec<(usize, usize)> = Vec::new();
    let mut prev = false;
    for (i, row) in rows.iter().enumerate() {
        let here = super::app::is_picture_row(row);
        match (here, prev) {
            (true, true) => {
                if let Some(last) = runs.last_mut() {
                    last.1 += 1;
                }
            }
            (true, false) => runs.push((i, 1)),
            _ => {}
        }
        prev = here;
    }
    runs
}

/// Where real pixels may go this frame: pictures wholly inside the body
/// below the sticky banner. Kitty and sixel only: their cells are rewritten
/// as text when the picture scrolls, so nothing lingers.
#[cfg(feature = "image-peek")]
fn plan_inline_overlays(
    app: &App,
    body: Rect,
    top: usize,
    clear_from: usize,
) -> Vec<(Rect, std::path::PathBuf, u16)> {
    let mut plans = Vec::new();
    if !crate::terminal_image::pixels() {
        return plans;
    }
    let bottom = top + body.height as usize;
    let mut seen = std::collections::HashSet::new();
    for abs in top..bottom.min(app.transcript_rows.len()) {
        let Some((Some(cell_idx), _)) = app.transcript_rows.get(abs) else {
            continue;
        };
        if !seen.insert(cell_idx) {
            continue;
        }
        let Some(cell) = app.cells.get(cell_idx) else {
            continue;
        };
        let Some((start, _)) = app.transcript_rows.cell_rows(cell_idx) else {
            continue;
        };
        let Some(rows) = app.wrap_cache_parts.get(cell_idx) else {
            continue;
        };
        let cols = inline_image_cols(app.wrap_cache_width as usize);
        let runs = picture_runs(rows);
        for ((offset, len), path) in runs.into_iter().zip(inline_image_paths(app, cell)) {
            let crate::terminal_image::State::Ready(r) = crate::terminal_image::request(&path, cols)
            else {
                continue;
            };
            if r.pixels.is_none() || len != r.grid.rows as usize {
                continue;
            }
            let first = start + offset;
            let last = first + r.grid.rows as usize;
            if first < clear_from || last > bottom {
                continue;
            }
            let rect = Rect {
                x: body.x + 2,
                y: body.y + (first - top) as u16,
                width: r.grid.cols.min(body.width.saturating_sub(2)),
                height: r.grid.rows,
            };
            plans.push((rect, path, cols));
        }
    }
    plans
}

/// Paint the planned pixels last, after every popup, palette and toast,
/// and only where each cell still holds the half-block this frame drew:
/// anything drawn on top keeps the half-blocks there, so a sixel never
/// leaves holes and a kitty transmit is never hidden under a modal.
#[cfg(feature = "image-peek")]
fn paint_inline_overlays(f: &mut Frame, app: &App) {
    for (rect, path, cols) in &app.inline_overlays {
        let crate::terminal_image::State::Ready(r) = crate::terminal_image::request(path, *cols)
        else {
            continue;
        };
        let Some(proto) = r.pixels.as_ref() else {
            continue;
        };
        let buf = f.buffer_mut();
        let uncovered = r.cells.iter().enumerate().all(|(y, row)| {
            row.iter().enumerate().all(|(x, &cell)| {
                let (ch, fg, _) = crate::terminal_image::half_glyph(cell);
                let (px, py) = (rect.x + x as u16, rect.y + y as u16);
                if ch == ' ' || px >= rect.right() || py >= rect.bottom() {
                    return true;
                }
                let at = &buf[(px, py)];
                at.symbol().starts_with(ch)
                    && fg.is_some_and(|[r, g, b]| at.fg == ratatui::style::Color::Rgb(r, g, b))
            })
        });
        if !uncovered {
            continue;
        }
        if let Ok(p) = proto.lock() {
            f.render_widget(ratatui_image::Image::new(&p), *rect);
        };
    }
}

fn user_prompt_card(text: &str, _width: usize, out: &mut Vec<Line<'static>>) {
    out.push(Line::default());
    out.push(Line::from(Span::styled(
        "❯ you",
        Style::default()
            .fg(theme::FG())
            .add_modifier(Modifier::BOLD),
    )));
    // The shared wrapper owns Unicode display widths and continuation gutters.
    for line in text.lines() {
        out.push(Line::from(vec![
            Span::raw("  "),
            Span::styled(line.to_string(), theme::style_user()),
        ]));
    }
    out.push(Line::default());
}

/// Highlight drag-selected characters with a Nur-gold selection wash.
fn apply_selection_style(line: Line<'static>, line_idx: usize, range: TextRange) -> Line<'static> {
    let (a, b) = range.normalized();
    if line_idx < a.line || line_idx > b.line {
        return line;
    }
    let plain = line_to_plain(&line);
    let chars: Vec<char> = plain.chars().collect();
    if chars.is_empty() {
        return line;
    }
    let (from, to) = if a.line == b.line {
        (a.col.min(chars.len()), b.col.min(chars.len()))
    } else if line_idx == a.line {
        (a.col.min(chars.len()), chars.len())
    } else if line_idx == b.line {
        (0, b.col.min(chars.len()))
    } else {
        (0, chars.len())
    };
    if from >= to {
        return line;
    }
    // Rebuild the line as three runs: before · selected · after.
    // Selected uses inverted Meta blue so it reads like OS selection.
    let before: String = chars[..from].iter().collect();
    let mid: String = chars[from..to].iter().collect();
    let after: String = chars[to..].iter().collect();
    let mut spans = Vec::new();
    if !before.is_empty() {
        // Keep first original style if present for the unselected prefix.
        if let Some(s0) = line.spans.first() {
            spans.push(Span::styled(before, s0.style));
        } else {
            spans.push(Span::raw(before));
        }
    }
    spans.push(Span::styled(
        mid,
        Style::default()
            .fg(theme::ON_ACCENT_FG())
            .bg(theme::NUR_GOLD())
            .add_modifier(Modifier::BOLD),
    ));
    if !after.is_empty() {
        if let Some(s0) = line.spans.last() {
            spans.push(Span::styled(after, s0.style));
        } else {
            spans.push(Span::raw(after));
        }
    }
    Line::from(spans)
}

/// Stable click-to-peek dialogue only (hover peeks removed).
/// Geometry is frozen on first open and never moves until closed.
fn draw_hover_peek(f: &mut Frame, app: &mut App, area: Rect) -> Option<(Rect, Rect)> {
    let idx = app.active_peek_cell()?;

    struct PeekData {
        title: String,
        body: String,
        hue: Color,
        diff: Option<Vec<String>>,
        thinking: bool,
        #[cfg_attr(not(feature = "image-peek"), allow(dead_code))]
        image: Option<String>,
    }
    let p = {
        let cell = app.cells.get(idx)?;
        if !cell.is_peekable() {
            return None;
        }
        let hue = match cell {
            Cell::Thinking { .. } => theme::VIOLET(),
            Cell::Tool { name, .. } => theme::tool_color(name),
            Cell::TurnDone { interrupted, .. } => {
                if *interrupted {
                    theme::WARN()
                } else {
                    theme::SUCCESS()
                }
            }
            _ => theme::NUR_GOLD(),
        };
        let (diff, image) = if let Cell::Image { path, .. } = cell {
            // Pasted/attached image: peek shows the full-size render.
            (None, Some(path.clone()))
        } else if let Cell::Tool { name, args, .. } = cell {
            let diff = if is_edit_tool(name) {
                Some(approval_preview(name, args))
            } else {
                None
            };
            let image = if name == "look" {
                image_arg_path(args)
            } else {
                None
            };
            (diff, image)
        } else if let Cell::Assistant { text, .. } = cell {
            #[cfg(feature = "image-peek")]
            let image = crate::tui::latex::first_cached_png(text);
            #[cfg(not(feature = "image-peek"))]
            let image = {
                let _ = text;
                None::<String>
            };
            (None, image)
        } else {
            (None, None)
        };
        PeekData {
            title: cell.peek_title()?,
            body: cell.peek_body().unwrap_or_default(),
            hue,
            diff,
            thinking: matches!(cell, Cell::Thinking { .. }),
            image,
        }
    };

    // Freeze geometry once — never re-anchor to mouse or re-center.
    // Expanded mode re-fits to ~90% of the frame (toggle clears peek_frozen).
    let rect = if let Some(r) = app.peek_frozen {
        let fitted = constrain_rect(area, r);
        app.peek_frozen = Some(fitted);
        fitted
    } else {
        let (desired_w, desired_h, min_w, min_h) = if app.peek_expanded {
            (
                area.width.saturating_mul(9) / 10,
                area.height.saturating_mul(9) / 10,
                28u16,
                10u16,
            )
        } else {
            (
                (area.width.saturating_mul(7) / 10).clamp(40, 96),
                (area.height.saturating_mul(6) / 10).clamp(8, 28),
                20u16,
                5u16,
            )
        };
        let r = fit_modal_rect(area, desired_w, desired_h, min_w, min_h);
        app.peek_frozen = Some(r);
        r
    };

    f.render_widget(Clear, rect);
    // Static frame — no phase/pulse animation (that felt jumpy).
    f.render_widget(
        Block::default()
            .borders(ratatui::widgets::Borders::ALL)
            .border_style(Style::default().fg(p.hue))
            .style(Style::default().bg(theme::SURFACE_2()))
            .title(format!(" {} ", p.title))
            .title_bottom({
                let mode = if app.peek_expanded {
                    "e collapse · rgt-click"
                } else {
                    "e expand · rgt-click"
                };
                format!(" Esc · outside · ✕ · Ctrl+C · {mode} ")
            }),
        rect,
    );
    let inner = Rect {
        x: rect.x.saturating_add(1),
        y: rect.y.saturating_add(1),
        width: rect.width.saturating_sub(2),
        height: rect.height.saturating_sub(2),
    };

    // Clickable ✕ on the top-right of the box (matches the sessions picker).
    let close = Rect::new(rect.x + rect.width.saturating_sub(4), rect.y, 3, 1);
    {
        let cx = rect.x + rect.width.saturating_sub(3);
        let buf = f.buffer_mut();
        buf[(cx, rect.y)].set_char('✕').set_style(
            Style::default()
                .fg(theme::ERROR())
                .bg(theme::SURFACE_2())
                .add_modifier(Modifier::BOLD),
        );
    }

    // Vision peek: render the actual image via the terminal's graphics
    // protocol (sixel / kitty / iTerm2, halfblocks fallback) — ratatui-image.
    // Gated behind `image-peek`; without it, peeks fall through to text/diff.
    #[cfg(feature = "image-peek")]
    if let Some(path) = &p.image {
        if let Some(proto) = app.image_protocol(path) {
            f.render_stateful_widget(ratatui_image::StatefulImage::default(), inner, proto);
            app.peek_rows = inner.height;
            return Some((rect, close));
        }
    }

    // Content: green/red diff bands for edit tools, soft-wrapped (ANSI-clean)
    // text for everything else. Capped generously; the body scrolls. When the
    // peek is expanded (`e`), the cap is lifted so the full body is scrollable.
    // The cap MUST stay well under u16::MAX (65_535): the scrollview sizes its
    // offscreen buffer to `total_rows` (`Size` is u16) and `app.peek_rows` is
    // u16, so a larger row count would either wrap on the `as u16` cast (losing
    // the tail) or, if saturated, allocate a multi-hundred-MB per-frame buffer.
    const PEEK_MAX_ROWS: usize = 400;
    const PEEK_MAX_ROWS_EXPANDED: usize = 10_000;
    let row_cap = if app.peek_expanded {
        PEEK_MAX_ROWS_EXPANDED
    } else {
        PEEK_MAX_ROWS
    };
    let mut lines: Vec<Line> = Vec::new();
    let max_cols = (inner.width as usize).saturating_sub(2).max(8);

    if let Some(diff) = &p.diff {
        let w = (inner.width as usize).saturating_sub(1);
        for l in diff.iter().take(row_cap) {
            lines.push(diff_line(l, 0, w));
        }
        if diff.len() > row_cap {
            lines.push(Line::from(Span::styled(
                format!("… +{} more · e expands in place", diff.len() - row_cap),
                theme::style_faint(),
            )));
        }
    } else {
        let clean = ansi::strip(&p.body);
        let style = if p.thinking {
            theme::style_thinking_violet()
        } else {
            Style::default().fg(theme::FG())
        };
        'outer: for raw in clean.lines() {
            // Soft wrap long lines into the dialogue.
            let mut rest = raw;
            let mut first = true;
            loop {
                if lines.len() >= row_cap {
                    lines.push(Line::from(Span::styled(
                        "… truncated · e expands".to_string(),
                        Style::default().fg(theme::FAINT()),
                    )));
                    break 'outer;
                }
                let chunk: String = rest.chars().take(max_cols).collect();
                let advanced = chunk.len();
                rest = if advanced >= rest.len() {
                    ""
                } else {
                    &rest[advanced..]
                };
                lines.push(Line::from(Span::styled(
                    if first { chunk } else { format!("  {chunk}") },
                    style,
                )));
                first = false;
                if rest.is_empty() {
                    break;
                }
            }
        }
    }
    if lines.is_empty() {
        lines.push(Line::from(Span::styled(
            "(empty)".to_string(),
            theme::style_faint(),
        )));
    }

    let total_rows = u16::try_from(lines.len()).unwrap_or(u16::MAX);
    app.peek_rows = total_rows;
    let bg = Style::default().bg(theme::SURFACE_2());

    if total_rows <= inner.height {
        // Fits — plain paragraph, no scroll state to keep.
        app.peek_scroll = 0;
        app.peek_scroll_target = 0;
        app.peek_max_scroll = 0;
        f.render_widget(Paragraph::new(lines).style(bg), inner);
    } else {
        // Overflows — tui-scrollview: content renders into an offscreen buffer
        // and the wheel (over the box) drives the offset; it draws its own
        // scrollbar on the right edge.
        use ratatui::widgets::StatefulWidget;
        let max_scroll = total_rows.saturating_sub(inner.height);
        app.peek_max_scroll = max_scroll;
        app.peek_scroll_target = app.peek_scroll_target.min(max_scroll);
        let scroll = app.peek_scroll.min(max_scroll);
        app.peek_scroll = scroll;
        let size = Size::new(inner.width.saturating_sub(1).max(1), total_rows);
        let mut sv = tui_scrollview::ScrollView::new(size);
        sv.render_widget(
            Paragraph::new(lines).style(bg),
            Rect::new(0, 0, size.width, size.height),
        );
        let mut st = tui_scrollview::ScrollViewState::with_offset(Position::new(0, scroll));
        StatefulWidget::render(sv, inner, f.buffer_mut(), &mut st);
    }
    Some((rect, close))
}

/// Click-to-peek modal for a swarm subagent (kid box). Mirrors `draw_hover_peek`
/// geometry/scroll/dismiss, but with a two-zone layout the cell peek doesn't
/// need:
///   • a STICKY task header in a STATIC (structural `BORDER`) frame that never
///     scrolls and whose colour never changes with the tool, and
///   • below a tool-hue seam, the DYNAMIC tool-output content (border + accent
///     colour follow the run's current tool) which scrolls independently.
/// Ctrl+C copies the full trace (task header + dynamic content; handled in app.rs).
fn draw_swarm_peek(f: &mut Frame, app: &mut App, area: Rect) -> Option<(Rect, Rect)> {
    let run_id = app.peek_swarm?;
    let run = crate::agent::swarm::snapshot_for(&app.session_id)
        .into_iter()
        .find(|r| r.id == run_id)?;

    use crate::agent::swarm::RunState;
    // Dynamic accent: current tool's colour, or the run's terminal state colour.
    let accent = match (run.tool.as_deref(), run.state) {
        (Some(t), _) => theme::tool_color(t),
        (None, RunState::Failed | RunState::Cancelled) => theme::ERROR(),
        (None, RunState::Done) => theme::SUCCESS(),
        (None, RunState::Running) => theme::NUR_GOLD(),
    };
    // Static structural ink for the task frame — NEVER a tool accent.
    let task_border = theme::BORDER();

    // Freeze geometry once — never re-anchor to mouse or re-center.
    // Expanded mode re-fits to ~90% of the frame so tool output has room.
    let rect = if let Some(r) = app.peek_frozen {
        let fitted = constrain_rect(area, r);
        app.peek_frozen = Some(fitted);
        fitted
    } else {
        let (desired_w, desired_h, min_w, min_h) = if app.peek_expanded {
            (
                area.width.saturating_mul(9) / 10,
                area.height.saturating_mul(9) / 10,
                32u16,
                12u16,
            )
        } else {
            (
                (area.width.saturating_mul(7) / 10).clamp(40, 96),
                (area.height.saturating_mul(6) / 10).clamp(10, 28),
                24u16,
                7u16,
            )
        };
        let r = fit_modal_rect(area, desired_w, desired_h, min_w, min_h);
        app.peek_frozen = Some(r);
        r
    };

    f.render_widget(Clear, rect);

    // Outer frame: title is the truncated task (sticky), border is the dynamic
    // tool accent so the whole modal reads as "this subagent, on this tool".
    let title_task: String = {
        let raw = if run.task.trim().is_empty() {
            "(no task)".to_string()
        } else {
            run.task.clone()
        };
        // "kid #N·kind — <task…>": prefix never truncated; task fills the rest.
        let prefix = format!("kid #{}·{} — ", run.id, run.kind);
        let budget = (rect.width as usize)
            .saturating_sub(prefix.chars().count() + 4)
            .max(6);
        let t: String = raw.chars().take(budget).collect();
        let ell = if raw.chars().count() > budget {
            "…"
        } else {
            ""
        };
        format!("{prefix}{t}{ell}")
    };
    f.render_widget(
        Block::default()
            .borders(ratatui::widgets::Borders::ALL)
            .border_style(Style::default().fg(accent))
            .style(Style::default().bg(theme::SURFACE_2()))
            .title(format!(" {title_task} "))
            .title_bottom({
                let mode = if app.peek_expanded {
                    "e/rgt collapse"
                } else {
                    "e/rgt expand"
                };
                format!(" Esc · ✕ · click row = unfold · c copy row · Ctrl+C all · {mode} ")
            }),
        rect,
    );
    let inner = Rect {
        x: rect.x.saturating_add(1),
        y: rect.y.saturating_add(1),
        width: rect.width.saturating_sub(2),
        height: rect.height.saturating_sub(2),
    };

    // Clickable ✕ (top-right), matching the cell peek.
    let close = Rect::new(rect.x + rect.width.saturating_sub(4), rect.y, 3, 1);
    {
        let cx = rect.x + rect.width.saturating_sub(3);
        let buf = f.buffer_mut();
        buf[(cx, rect.y)].set_char('✕').set_style(
            Style::default()
                .fg(theme::ERROR())
                .bg(theme::SURFACE_2())
                .add_modifier(Modifier::BOLD),
        );
    }

    let bg = Style::default().bg(theme::SURFACE_2());
    let iw = inner.width as usize;

    // ── STICKY task zone (static frame, never scrolls) ────────────────────
    // Full task print, wrapped, inside a static-ink label. Height is bounded so
    // a long task can't eat the whole modal; it caps at 4 rows with an ellipsis.
    let task_full = if run.task.trim().is_empty() {
        "(no task provided)".to_string()
    } else {
        run.task.clone()
    };
    let mut task_lines: Vec<Line> = Vec::new();
    task_lines.push(Line::from(Span::styled(
        "TASK".to_string(),
        Style::default()
            .fg(task_border)
            .add_modifier(Modifier::BOLD),
    )));
    {
        let wrap_w = iw.saturating_sub(1).max(8);
        let mut wrapped: Vec<String> = Vec::new();
        for raw in task_full.lines() {
            let mut rest = raw;
            loop {
                let chunk: String = rest.chars().take(wrap_w).collect();
                let adv = chunk.len();
                wrapped.push(chunk);
                if adv >= rest.len() {
                    break;
                }
                rest = &rest[adv..];
            }
        }
        let cap = 4usize;
        let over = wrapped.len() > cap;
        for (i, w) in wrapped.into_iter().take(cap).enumerate() {
            let shown = if over && i + 1 == cap {
                format!("{w}…")
            } else {
                w
            };
            task_lines.push(Line::from(Span::styled(
                shown,
                Style::default().fg(theme::FG()),
            )));
        }
    }
    let task_h = (task_lines.len() as u16)
        .min(inner.height.saturating_sub(2))
        .max(1);
    let task_area = Rect {
        x: inner.x,
        y: inner.y,
        width: inner.width,
        height: task_h,
    };
    f.render_widget(Paragraph::new(task_lines).style(bg), task_area);

    // ── seam: a tool-hue rule separating sticky task from scrollable content ─
    let seam_y = inner.y + task_h;
    if seam_y < inner.y + inner.height {
        let rule: String = "─".repeat(iw);
        f.render_widget(
            Paragraph::new(Line::from(Span::styled(
                rule,
                Style::default().fg(accent).bg(theme::SURFACE_2()),
            ))),
            Rect {
                x: inner.x,
                y: seam_y,
                width: inner.width,
                height: 1,
            },
        );
    }

    // ── DYNAMIC tool-content zone (scrolls) ───────────────────────────────
    let content_y = seam_y + 1;
    if content_y >= inner.y + inner.height {
        return Some((rect, close));
    }
    let content_area = Rect {
        x: inner.x,
        y: content_y,
        width: inner.width,
        height: (inner.y + inner.height).saturating_sub(content_y),
    };
    // Keep expanded well under u16::MAX — ScrollView sizes an offscreen buffer
    // by row count; 200k was a multi-hundred-MB freeze risk.
    const PEEK_MAX_ROWS: usize = 400;
    const PEEK_MAX_ROWS_EXPANDED: usize = 10_000;
    let row_cap = if app.peek_expanded {
        PEEK_MAX_ROWS_EXPANDED
    } else {
        PEEK_MAX_ROWS
    };
    let max_cols = iw.saturating_sub(1).max(8);

    // Build content as (Line, Option<entry_idx>) so header rows can be mapped
    // back to trace entries for click-to-expand hit-testing after scrolling.
    let mut rows: Vec<(Line, Option<usize>)> = Vec::new();
    let push_wrapped = |rows: &mut Vec<(Line, Option<usize>)>,
                        text: &str,
                        hue: ratatui::style::Color,
                        meta: Option<usize>| {
        let mut rest = text;
        loop {
            if rows.len() >= row_cap {
                break;
            }
            let chunk: String = rest.chars().take(max_cols).collect();
            let adv = chunk.len();
            rows.push((
                Line::from(Span::styled(chunk, Style::default().fg(hue))),
                meta,
            ));
            if adv >= rest.len() {
                break;
            }
            rest = &rest[adv..];
        }
    };

    // ── run summary (status · current tool · counts) ─────────────────────
    let status = match run.state {
        RunState::Running => "running",
        RunState::Done => "done",
        RunState::Failed => "failed",
        RunState::Cancelled => "cancelled",
    };
    push_wrapped(
        &mut rows,
        &format!("#{}\u{00b7}{} \u{2014} {status}", run.id, run.kind),
        theme::FG(),
        None,
    );
    let route = run.route_label();
    if !route.is_empty() {
        push_wrapped(&mut rows, &format!("ran on: {route}"), theme::FAINT(), None);
    }
    if let Some(tool) = run.tool.as_deref() {
        push_wrapped(
            &mut rows,
            &format!("current tool: {tool}"),
            theme::FAINT(),
            None,
        );
    }
    if !run.activity.trim().is_empty() {
        push_wrapped(
            &mut rows,
            &format!("activity: {}", run.activity.trim()),
            theme::FAINT(),
            None,
        );
    }
    push_wrapped(
        &mut rows,
        &format!(
            "tools: {} done \u{00b7} {} failed \u{00b7} {} tok",
            run.tools_done, run.tools_failed, run.tokens
        ),
        theme::FAINT(),
        None,
    );

    // ── per-entry trace rows (caret header + inline expandable body) ─────
    if run.trace.is_empty() {
        push_wrapped(&mut rows, "(no tool activity yet)", theme::FAINT(), None);
    } else {
        push_wrapped(
            &mut rows,
            "\u{2500}\u{2500} tool trace \u{2500}\u{2500}",
            accent,
            None,
        );
        for (i, entry) in run.trace.iter().enumerate() {
            if rows.len() >= row_cap {
                break;
            }
            let expanded = app.peek_trace_expanded.contains(&i);
            let focused = app.peek_trace_focus == Some(i);
            let hue = match entry.ok {
                Some(true) => theme::SUCCESS(),
                Some(false) => theme::ERROR(),
                None => accent,
            };
            let caret = if entry.has_body() {
                if expanded {
                    "\u{25be} "
                } else {
                    "\u{25b8} "
                }
            } else {
                "  "
            };
            let header = format!("{caret}{}", entry.header_line());
            let chunk: String = header.chars().take(max_cols).collect();
            let mut style = Style::default().fg(hue).add_modifier(Modifier::BOLD);
            if focused {
                style = style.bg(theme::SURFACE_3());
            }
            rows.push((Line::from(Span::styled(chunk, style)), Some(i)));
            if expanded {
                for (label, text) in entry.body_sections() {
                    if rows.len() >= row_cap {
                        break;
                    }
                    push_wrapped(
                        &mut rows,
                        &format!("  \u{2500}\u{2500} {label} \u{2500}\u{2500}"),
                        theme::FAINT(),
                        Some(i),
                    );
                    for bl in text.lines() {
                        if rows.len() >= row_cap {
                            break;
                        }
                        push_wrapped(&mut rows, &format!("  {bl}"), theme::FG(), Some(i));
                    }
                }
            }
        }
    }
    if rows.len() >= row_cap {
        rows.push((
            Line::from(Span::styled(
                "\u{2026} truncated \u{00b7} e expands modal".to_string(),
                Style::default().fg(theme::FAINT()),
            )),
            None,
        ));
    }

    let total_rows = u16::try_from(rows.len()).unwrap_or(u16::MAX);
    app.peek_rows = total_rows;
    // Rebuild trace-header hitboxes each draw. Screen row = content_area.y +
    // (content_row - scroll); only rows currently in view are recorded.
    app.peek_trace_hits.clear();
    let scroll = if total_rows <= content_area.height {
        app.peek_scroll = 0;
        app.peek_scroll_target = 0;
        app.peek_max_scroll = 0;
        0
    } else {
        let max_scroll = total_rows.saturating_sub(content_area.height);
        app.peek_max_scroll = max_scroll;
        app.peek_scroll_target = app.peek_scroll_target.min(max_scroll);
        let s = app.peek_scroll.min(max_scroll);
        app.peek_scroll = s;
        s
    };
    for (content_row, (_line, meta)) in rows.iter().enumerate() {
        if let Some(entry_idx) = meta {
            let cr = content_row as u16;
            if cr >= scroll && cr < scroll + content_area.height {
                let screen_row = content_area.y + (cr - scroll);
                app.peek_trace_hits.push((screen_row, *entry_idx));
            }
        }
    }
    let lines: Vec<Line> = rows.into_iter().map(|(l, _)| l).collect();
    if total_rows <= content_area.height {
        f.render_widget(Paragraph::new(lines).style(bg), content_area);
    } else {
        use ratatui::widgets::StatefulWidget;
        let size = Size::new(content_area.width.saturating_sub(1).max(1), total_rows);
        let mut sv = tui_scrollview::ScrollView::new(size);
        sv.render_widget(
            Paragraph::new(lines).style(bg),
            Rect::new(0, 0, size.width, size.height),
        );
        let mut st = tui_scrollview::ScrollViewState::with_offset(Position::new(0, scroll));
        StatefulWidget::render(sv, content_area, f.buffer_mut(), &mut st);
    }

    Some((rect, close))
}

/// Workspace image path from a `look` tool's args, if it's a decodable format.
fn image_arg_path(args: &str) -> Option<String> {
    let v: serde_json::Value = serde_json::from_str(args).ok()?;
    let p = v.get("path")?.as_str()?;
    let ext = std::path::Path::new(p)
        .extension()?
        .to_str()?
        .to_lowercase();
    if matches!(
        ext.as_str(),
        "png" | "jpg" | "jpeg" | "gif" | "webp" | "bmp"
    ) {
        Some(p.to_string())
    } else {
        None
    }
}

/// Per-character aurora shimmer for a run of text — a colour wave travels
/// through it over time. `row_offset` phases successive rows into a diagonal.
/// Banner only: `elapsed` is already [`theme::banner_time`], which keeps
/// moving while the rest of the ambient motion holds still.
fn shimmer_spans(
    text: &str,
    elapsed: Duration,
    row_offset: usize,
    period_ms: u128,
) -> Vec<Span<'static>> {
    let chars: Vec<char> = text.chars().collect();
    let span = chars.len().max(1);
    chars
        .into_iter()
        .enumerate()
        .map(|(i, c)| {
            let col = i + row_offset;
            Span::styled(
                c.to_string(),
                Style::default().fg(theme::aurora_cell_at(elapsed, col, span, period_ms)),
            )
        })
        .collect()
}

/// A horizontal rule whose colour shimmers along the aurora ring. `glyph` is
/// repeated; the whole strip drifts over time. Banner only, on its own clock.
fn aurora_rule(width: usize, elapsed: Duration, glyph: char, period_ms: u128) -> Line<'static> {
    if width == 0 {
        return Line::default();
    }
    let spans: Vec<Span<'static>> = (0..width)
        .map(|i| {
            Span::styled(
                glyph.to_string(),
                Style::default().fg(theme::aurora_cell_at(elapsed, i, width, period_ms)),
            )
        })
        .collect();
    Line::from(spans)
}

/// A soft, mostly-dim separator between transcript turns with a travelling
/// bright node — quiet but alive.
fn turn_separator(width: usize, elapsed: Duration) -> Line<'static> {
    if width < 6 {
        return Line::default();
    }
    let inner = width.saturating_sub(4);
    // Position of the bright node sweeping left→right, ease-out restart.
    let cycle = 2600u128;
    let t = theme::ease_out((elapsed.as_millis() % cycle) as f64 / cycle as f64);
    let head = (t * inner as f64) as usize;
    let mut spans = vec![Span::raw("  ".to_string())];
    for i in 0..inner {
        let d = i.abs_diff(head);
        let (ch, col) = match d {
            0 => ('◆', theme::aurora_cell(elapsed, i, inner, 1600)),
            1 => (
                '◇',
                theme::dim(theme::aurora_cell(elapsed, i, inner, 1600), 0.35),
            ),
            _ => ('·', theme::BORDER()),
        };
        spans.push(Span::styled(ch.to_string(), Style::default().fg(col)));
    }
    Line::from(spans)
}

fn banner_lines(app: &App, out: &mut Vec<Line<'static>>) {
    // NUR logotype — same motion (diagonal shimmer + aurora underline) as before.
    let logo = [
        r#"███╗   ██╗██╗   ██╗██████╗ "#,
        r#"████╗  ██║██║   ██║██╔══██╗"#,
        r#"██╔██╗ ██║██║   ██║██████╔╝"#,
        r#"██║╚██╗██║██║   ██║██╔══██╗"#,
        r#"██║ ╚████║╚██████╔╝██║  ██║"#,
        r#"╚═╝  ╚═══╝ ╚═════╝ ╚═╝  ╚═╝"#,
    ];
    let elapsed = theme::banner_time(app.spinner_epoch.elapsed());
    out.push(Line::default());
    for (i, row) in logo.iter().enumerate() {
        // Diagonal aurora wave sweeping the logotype.
        let mut spans = vec![Span::raw("  ".to_string())];
        spans.extend(shimmer_spans(row, elapsed, i * 3, 2400));
        out.push(Line::from(spans));
    }
    // Shimmering underline, matched to the logotype's own extent (27 cols at
    // indent 2) so it reads as an underline rather than a stray rule.
    let mut rule = vec![Span::raw("  ".to_string())];
    rule.extend(aurora_rule(27, elapsed, '─', 2200).spans);
    out.push(Line::from(rule));

    // Row 1: "<active provider> loaded  ·  v<cli>".
    let provider = crate::config::active_provider_label(&app.cfg);
    let sparkle = theme::frame_at(theme::SPARKLE, elapsed, 200);
    let mut title_row = vec![
        Span::raw("  ".to_string()),
        Span::styled(
            format!("{sparkle} "),
            Style::default().fg(theme::aurora_cell_at(elapsed, 0, 1, 1500)),
        ),
    ];
    title_row.extend(shimmer_spans(
        &format!("{provider} loaded"),
        elapsed,
        0,
        2000,
    ));
    title_row.push(Span::styled("   ·   ".to_string(), theme::style_faint()));
    title_row.push(Span::styled(
        format!("v{}", env!("CARGO_PKG_VERSION")),
        theme::style_faint(),
    ));
    out.push(Line::from(title_row));

    // Session facts only — model · provider · cwd · session. Feature maps,
    // ecosystem packs, and mode tips live behind /help · /tips · /ecosystem.
    let session8 = &app.session_id[..8.min(app.session_id.len())];
    out.push(Line::from(vec![
        Span::raw("  ".to_string()),
        Span::styled("model  ".to_string(), theme::style_faint()),
        Span::styled(
            app.cfg.model.clone(),
            Style::default().fg(theme::NUR_GOLD_SKY()),
        ),
        Span::styled("    provider  ".to_string(), theme::style_faint()),
        Span::styled(provider.clone(), Style::default().fg(theme::SEAFOAM())),
    ]));
    out.push(Line::from(vec![
        Span::raw("  ".to_string()),
        Span::styled("cwd  ".to_string(), theme::style_faint()),
        Span::styled(app.cwd.display().to_string(), theme::style_status()),
        Span::styled("    session  ".to_string(), theme::style_faint()),
        Span::styled(session8.to_string(), theme::style_faint()),
    ]));
    out.push(Line::default());
}

// ── busy line ──────────────────────────────────────────────────────────────
fn draw_busy_line(f: &mut Frame, app: &App, area: Rect) {
    let tick = app.spinner_epoch.elapsed();
    // Idle startup work (skill indexing, a reconnect after /model or /login)
    // is timed from when it began; the last turn's clock would be stale.
    let elapsed = if app.startup_pending() && !app.busy {
        app.startup_elapsed()
    } else {
        app.turn_started.elapsed()
    };
    let live = theme::fmt_elapsed_live(elapsed);
    let mut spans = vec![Span::raw(" ".to_string())];

    if app.cancelling {
        // Distinct "stopping" chrome — not a happy thinking spinner.
        spans.push(Span::styled(
            "◼ ".to_string(),
            Style::default()
                .fg(theme::WARN())
                .add_modifier(Modifier::BOLD),
        ));
        spans.push(Span::styled(
            format!("cancelling…  {live}  "),
            Style::default().fg(theme::WARN()),
        ));
        spans.push(Span::styled(
            "waiting for in-flight work".to_string(),
            theme::style_faint(),
        ));
    } else {
        // Spinner cycles through the aurora ring as it turns.
        let spin = theme::spinner_frame(tick);
        spans.push(Span::styled(
            spin.to_string(),
            Style::default()
                .fg(theme::aurora_cell(tick, 0, 1, 900))
                .add_modifier(Modifier::BOLD),
        ));
        spans.push(Span::styled(
            format!("  {}  ", capitalize(&app.status)),
            Style::default().fg(theme::NUR_GOLD_SKY()),
        ));
        spans.push(Span::styled(live, theme::style_faint()));
        // Decorative ease-out activity strip, per-cell aurora colour.
        let bar_w = 16usize.min(area.width.saturating_sub(48) as usize);
        if bar_w >= 6 {
            spans.push(Span::raw("  ".to_string()));
            let glyphs: Vec<char> = theme::activity_bar(elapsed, bar_w).chars().collect();
            for (i, ch) in glyphs.iter().enumerate() {
                let c = if *ch == '·' {
                    theme::dim(theme::aurora_cell(elapsed, i, bar_w, 1400), 0.4)
                } else {
                    theme::aurora_cell(elapsed, i, bar_w, 1400)
                };
                spans.push(Span::styled(ch.to_string(), Style::default().fg(c)));
            }
        }
        spans.push(Span::styled(
            if app.startup_pending() && !app.busy {
                "  ·  you can type".to_string()
            } else {
                "  ·  esc cancel".to_string()
            },
            theme::style_faint(),
        ));
        if !app.queue.is_empty() {
            spans.push(Span::styled(
                format!("  ·  {} queued", app.queue.len()),
                Style::default().fg(theme::WARN()),
            ));
        }
    }
    f.render_widget(
        Paragraph::new(Line::from(spans)).style(theme::style_canvas()),
        area,
    );
}

// ── input ──────────────────────────────────────────────────────────────────
/// Max soft-wrapped rows shown in the composer before scrolling.
const INPUT_VIEW_MAX: usize = 8;

fn draft_attachment_line(count: usize, width: u16) -> Line<'static> {
    let controls = if width >= 48 {
        "F4 preview · Shift+F4 remove"
    } else {
        "F4 preview"
    };
    Line::from(Span::styled(
        format!(
            "◈ {count} image{} · {controls}",
            if count == 1 { "" } else { "s" }
        ),
        Style::default().fg(theme::NUR_GOLD()),
    ))
}

fn draw_input(f: &mut Frame, app: &mut App, area: Rect) {
    let tick = theme::ambient_time(app.spinner_epoch.elapsed());
    // Border is calm-but-alive when ready for input (slow whole-border aurora
    // shimmer), and quietly dim while a turn runs or a modal owns focus.
    let active_border = !app.busy && app.approval.is_none() && app.question.is_none();
    let border_color = if active_border {
        theme::aurora_cell(tick, 0, 1, 3200)
    } else {
        theme::BORDER()
    };

    // Active provider chrome (tracks /login) — not a hard-coded product brand.
    let provider = crate::config::active_provider_chrome(&app.cfg);
    let title = if app.busy {
        let t = if app.queue.is_empty() {
            format!(" {provider} · working ")
        } else {
            format!(" {provider} · working · {} queued ", app.queue.len())
        };
        Span::styled(t, theme::style_faint())
    } else {
        Span::styled(
            format!(" {provider} · F6 inspect "),
            Style::default()
                .fg(theme::aurora_cell(tick, 3, 6, 3200))
                .add_modifier(Modifier::BOLD),
        )
    };

    let block = Block::default()
        .borders(Borders::ALL)
        .border_type(BorderType::Rounded)
        .border_style(Style::default().fg(border_color))
        .style(theme::style_surface())
        .title(title);
    let mut inner = block.inner(area);
    f.render_widget(block, area);
    let draft = app.draft_image_indices();
    if !draft.is_empty() && inner.height > 1 {
        f.render_widget(
            Paragraph::new(draft_attachment_line(draft.len(), inner.width)),
            Rect::new(inner.x, inner.y, inner.width, 1),
        );
        inner.y += 1;
        inner.height -= 1;
    }

    // A single bright node scans along the top edge when ready — subtle life.
    if active_border && area.width > 4 {
        let inner_w = area.width.saturating_sub(2) as usize;
        let cycle = 2000u128;
        let t = theme::ease_out((tick.as_millis() % cycle) as f64 / cycle as f64);
        let hx = ((t * inner_w as f64) as usize).min(inner_w.saturating_sub(1)) as u16;
        let buf = f.buffer_mut();
        buf[(area.x + 1 + hx, area.y)].set_char('━').set_style(
            Style::default()
                .fg(theme::BLUE_050())
                .bg(theme::SURFACE())
                .add_modifier(Modifier::BOLD),
        );
    }

    let focused = app.approval.is_none()
        && app.question.is_none()
        && app.picker.is_none()
        && app.login.is_none();
    let sel = app.input.selection_range();
    // Same wash as the transcript's drag-select - one gesture, one colour.
    let sel_style = Style::default()
        .fg(theme::ON_ACCENT_FG())
        .bg(theme::NUR_GOLD())
        .add_modifier(Modifier::BOLD);
    let normal = Style::default().fg(theme::FG());
    let chip_style = Style::default()
        .fg(theme::NUR_GOLD())
        .bg(theme::SURFACE())
        .add_modifier(Modifier::BOLD);
    let chip_sel_style = Style::default()
        .fg(theme::ON_ACCENT_FG())
        .bg(theme::NUR_GOLD())
        .add_modifier(Modifier::BOLD);

    // Reverse history search (Ctrl+R) takes over the composer body so the user
    // sees the query and the matched entry before accepting it.
    if app.input.search_is_active() {
        let query = app.input.search_query().unwrap_or("").to_string();
        let mut spans = vec![
            Span::styled(
                "❯ ".to_string(),
                Style::default()
                    .fg(theme::NUR_GOLD())
                    .add_modifier(Modifier::BOLD),
            ),
            Span::styled(format!("(reverse-search)`{query}`: "), theme::style_faint()),
        ];
        match app.input.search_match_text() {
            Some(m) => {
                // Collapse to a single-line preview; the raw entry is what gets
                // accepted into the composer on Enter.
                let first = m.lines().next().unwrap_or("");
                let preview = if m.contains('\n') {
                    format!("{first} …")
                } else {
                    first.to_string()
                };
                spans.push(Span::styled(preview, normal));
            }
            None => spans.push(Span::styled(
                "(no match — Esc cancels)".to_string(),
                theme::style_faint(),
            )),
        }
        f.render_widget(
            Paragraph::new(vec![Line::from(spans)]).style(theme::style_surface()),
            inner,
        );
        if focused {
            f.set_cursor_position((inner.x + 2, inner.y));
        }
        app.input_area = area;
        app.input_inner = inner;
        return;
    }

    // Content width after "❯ " / "  " prefix.
    let usable = (inner.width as usize).saturating_sub(3).max(1);
    app.input_usable_w = usable;
    let vrows = app.input.visual_rows(usable);
    let vcount = vrows.len().max(1);
    let h = (inner.height as usize).clamp(1, INPUT_VIEW_MAX);
    app.input_view_h = h;
    let max_top = vcount.saturating_sub(h);
    if app.input_scroll_top > max_top {
        app.input_scroll_top = max_top;
    }
    let top = app.input_scroll_top;
    // Soft-wrap replaces horizontal pan for normal text; keep x_off at 0.
    app.input_x_off = 0;

    let mut lines: Vec<Line> = Vec::new();
    if app.input.is_empty() {
        let hint = if app.busy {
            "type a follow-up — Enter queues it"
        } else {
            "plan, build, debug  ·  paste large text → chip  ·  wheel scrolls draft"
        };
        let mut spans = vec![Span::styled(
            "❯ ".to_string(),
            Style::default()
                .fg(theme::NUR_GOLD())
                .add_modifier(Modifier::BOLD),
        )];
        spans.push(Span::styled(
            " ".to_string(),
            if focused {
                theme::style_cursor_on()
            } else {
                Style::default()
            },
        ));
        spans.push(Span::styled(format!(" {hint}"), theme::style_faint()));
        lines.push(Line::from(spans));
    } else {
        let cursor = app.input.cursor_index();
        let buf_len = app.input.text().chars().count();
        for (vi, row) in vrows.iter().enumerate().skip(top).take(h) {
            let prefix = if vi == 0 { "❯ " } else { "  " };
            let mut spans = vec![Span::styled(
                prefix.to_string(),
                Style::default()
                    .fg(theme::NUR_GOLD())
                    .add_modifier(Modifier::BOLD),
            )];
            let mut run = String::new();
            let mut run_sel = false;
            let flush = |run: &mut String, run_sel: bool, spans: &mut Vec<Span>| {
                if run.is_empty() {
                    return;
                }
                let style = if run_sel { sel_style } else { normal };
                spans.push(Span::styled(std::mem::take(run), style));
            };
            let mut i = row.abs_start;
            while i < row.abs_end {
                let is_sel = sel.map(|(lo, hi)| i >= lo && i < hi).unwrap_or(false);
                let caret_on = focused && i == cursor;
                if let Some(label) = app.input.chip_label_at(i) {
                    flush(&mut run, run_sel, &mut spans);
                    let style = if caret_on {
                        if is_sel {
                            chip_sel_style
                        } else {
                            Style::default()
                                .fg(theme::ON_ACCENT_FG())
                                .bg(theme::NUR_GOLD())
                                .add_modifier(Modifier::BOLD)
                        }
                    } else if is_sel {
                        chip_sel_style
                    } else {
                        chip_style
                    };
                    spans.push(Span::styled(label, style));
                    i += 1;
                    continue;
                }
                let Some(ch) = app.input.char_at(i) else {
                    break;
                };
                if caret_on {
                    flush(&mut run, run_sel, &mut spans);
                    spans.push(Span::styled(
                        ch.to_string(),
                        if is_sel {
                            Style::default()
                                .fg(theme::ON_ACCENT_FG())
                                .bg(theme::NUR_GOLD())
                                .add_modifier(Modifier::BOLD)
                        } else {
                            theme::style_cursor_on()
                        },
                    ));
                } else if is_sel != run_sel && !run.is_empty() {
                    flush(&mut run, run_sel, &mut spans);
                    run_sel = is_sel;
                    run.push(ch);
                } else {
                    if run.is_empty() {
                        run_sel = is_sel;
                    }
                    run.push(ch);
                }
                i += 1;
            }
            flush(&mut run, run_sel, &mut spans);
            // Caret at end of buffer on the last visual row, or on an empty row.
            let caret_at_end = focused
                && cursor == buf_len
                && cursor == row.abs_end
                && (vi + 1 == vcount || row.abs_start == row.abs_end);
            if caret_at_end {
                spans.push(Span::styled(" ".to_string(), theme::style_cursor_on()));
            }
            lines.push(Line::from(spans));
        }
    }

    // Scroll indicator in the title area when content overflows.
    if max_top > 0 {
        let shown_from = top + 1;
        let shown_to = (top + h).min(vcount);
        let ind = format!(" {shown_from}–{shown_to}/{vcount} ");
        let ind_w = ind.width() as u16;
        if area.width > ind_w + 8 {
            let x = area.right().saturating_sub(ind_w + 1);
            let buf = f.buffer_mut();
            for (i, ch) in ind.chars().enumerate() {
                let cell = &mut buf[(x + i as u16, area.y)];
                cell.set_char(ch);
                cell.set_style(theme::style_faint());
            }
        }
    }

    f.render_widget(Paragraph::new(lines).style(theme::style_surface()), inner);

    if focused && !app.input.is_empty() {
        let (vr, vc) = app.input.cursor_visual_pos(usable);
        if vr >= top && vr < top + h {
            let cx = inner.x + 2 + vc as u16;
            let cy = inner.y + (vr - top) as u16;
            if cx < inner.right() && cy < inner.bottom() {
                f.set_cursor_position((cx, cy));
            }
        }
    } else if focused && app.input.is_empty() {
        f.set_cursor_position((inner.x + 2, inner.y));
    }

    app.input_area = area;
    app.input_inner = inner;
    app.input_scroll_top = top;
}

// ── statusline ─────────────────────────────────────────────────────────────
fn draw_statusline(f: &mut Frame, app: &App, area: Rect) {
    let u = &app.u_session;
    let ctx_used = app.u_last.input_tokens + app.u_last.output_tokens;
    let ctx_win = app.cfg.context_window;
    let ctx_pct = if ctx_win > 0 {
        (ctx_used as f64 / ctx_win as f64 * 100.0).min(100.0)
    } else {
        0.0
    };
    let ctx_style = if ctx_pct >= 80.0 {
        theme::style_error()
    } else if ctx_pct >= 60.0 {
        theme::style_warn()
    } else {
        theme::style_status()
    };

    let tick = app.spinner_epoch.elapsed();
    let state_dot = if app.cancelling {
        Span::styled("◼ ".to_string(), Style::default().fg(theme::WARN()))
    } else if app.busy {
        Span::styled(
            format!("{} ", theme::spinner_frame(tick)),
            Style::default().fg(theme::NUR_GOLD()),
        )
    } else {
        Span::styled("● ".to_string(), theme::style_success())
    };

    // Each metric gets its own hue from the standard ramp so the statusline is
    // scannable at a glance instead of one grey run-on.
    // Separators slowly cycle the aurora ring so the whole strip feels alive.
    let statick = app.spinner_epoch.elapsed();
    let sep = || {
        Span::styled(
            "  ·  ".to_string(),
            Style::default().fg(theme::dim(theme::aurora_cell(statick, 0, 1, 4000), 0.25)),
        )
    };

    // Dollar values are list-price estimates (~). Wide terminals also show
    // context as used/window so the % isn't a black box.
    let cost = u.estimated_cost_usd();
    let cost_label = if cost > 0.0 || u.total_tokens > 0 {
        format!("~${:.4}", cost)
    } else {
        "~$0".into()
    };
    let wide = area.width >= 96;
    let tok_label = if wide && (u.input_tokens > 0 || u.output_tokens > 0) {
        format!(
            "{} tok ({}↑ {}↓)",
            fmt_num(u.total_tokens),
            fmt_num(u.input_tokens),
            fmt_num(u.output_tokens)
        )
    } else {
        format!("{} tok", fmt_num(u.total_tokens))
    };
    let ctx_label = if wide && ctx_win > 0 {
        format!(
            "ctx {ctx_pct:.0}% {}/{}",
            fmt_num(ctx_used),
            fmt_num(ctx_win)
        )
    } else {
        format!("ctx {ctx_pct:.0}%")
    };

    let mut left = vec![
        Span::raw(" ".to_string()),
        state_dot,
        Span::styled(tok_label, Style::default().fg(theme::BLUE_200())),
        sep(),
        Span::styled(cost_label, Style::default().fg(theme::TEAL())),
        sep(),
        Span::styled(ctx_label, ctx_style),
    ];
    // Background jobs chip — seamless so users never lose track of long work.
    if let Some(chip) = crate::bg_jobs::status_chip() {
        left.push(sep());
        left.push(Span::styled(
            chip,
            Style::default()
                .fg(theme::NUR_GOLD())
                .add_modifier(Modifier::BOLD),
        ));
    }
    let quitting = app
        .quit_armed
        .map(|t| t.elapsed().as_secs() < 2)
        .unwrap_or(false);

    let right: Vec<Span> = if quitting {
        vec![Span::styled(
            "ctrl+c again to quit ".to_string(),
            Style::default()
                .fg(theme::WARN())
                .add_modifier(Modifier::BOLD),
        )]
    } else {
        let mode = app.permission_mode.get();
        let state = if app.cancelling {
            ("cancelling", theme::WARN())
        } else if app.busy || app.startup_pending() {
            (app.status.as_str(), theme::BLUE_300())
        } else {
            ("ready", theme::SUCCESS())
        };
        vec![
            Span::styled(
                app.cfg.model.clone(),
                Style::default().fg(theme::BLUE_300()),
            ),
            // Reasoning effort rides with the model, violet like the thought cards.
            Span::styled(" · ".to_string(), Style::default().fg(theme::FAINT())),
            Span::styled(
                effort_label(&app.effort_tag()),
                Style::default().fg(theme::VIOLET()),
            ),
            sep(),
            // Mode is the thing you most need to be sure of before a tool runs.
            Span::styled(
                mode.label().to_string(),
                Style::default()
                    .fg(theme::INDIGO())
                    .add_modifier(Modifier::BOLD),
            ),
            sep(),
            Span::styled(
                app.session_id[..8.min(app.session_id.len())].to_string(),
                Style::default().fg(theme::FAINT()),
            ),
            sep(),
            Span::styled(state.0.to_string(), Style::default().fg(state.1)),
            Span::raw(" ".to_string()),
        ]
    };

    // TypeSafe/Jev chip — what the boost layer actually did this session
    // (requests, tokens, tokens kept out of context, escalations). Empty when
    // there is no key or nothing has been judged. Added last and only when it
    // fits: a status chip must never push the permission mode and state off the
    // right edge, which are the two things the user most needs to see.
    if let Some(chip) = crate::typesafe::status_chip() {
        let used: usize = left.iter().map(|s| s.content.width()).sum();
        let reserved: usize = right.iter().map(|s| s.content.width()).sum();
        let need = UnicodeWidthStr::width(chip.as_str()) + 3;
        if used + reserved + need < area.width as usize {
            left.push(sep());
            left.push(Span::styled(
                chip,
                Style::default()
                    .fg(theme::TEAL())
                    .add_modifier(Modifier::BOLD),
            ));
        }
    }

    let left_w: usize = left.iter().map(|s| s.content.width()).sum();
    let right_w: usize = right.iter().map(|s| s.content.width()).sum();
    let pad = (area.width as usize).saturating_sub(left_w + right_w);

    let mut spans = left;
    spans.push(Span::raw(" ".repeat(pad)));
    spans.extend(right);
    f.render_widget(
        Paragraph::new(Line::from(spans))
            .style(Style::default().bg(theme::SURFACE()).fg(theme::MUTED())),
        area,
    );
}

/// Compact reasoning-effort tag for the statusline (e.g. `high` → `※high`):
/// the rung this route receives, never a saved level it would not get.
fn effort_label(effort: &str) -> String {
    let e = effort.trim();
    if e.is_empty() {
        "※?".to_string()
    } else {
        format!("※{e}")
    }
}

// ── palette ────────────────────────────────────────────────────────────────
fn draw_palette(f: &mut Frame, app: &mut App, input_area: Rect) {
    let matches = app.palette_matches();
    if matches.is_empty() {
        return;
    }
    let area = f.area();
    // Responsive sizing: use available room when fullscreen, shrink when small.
    // Width: span from the palette's left anchor all the way to the terminal's
    // right edge. A 96-column cap meant widening the window past that added
    // empty margin instead of revealing more of each command's tip — the whole
    // reason to resize wider. `fit_modal_rect` still clamps to the frame.
    // Height: up to half the terminal (clamped 6..26) — old fixed 10 hid tips.
    let left = input_area.x.saturating_add(1);
    let desired_w = area.right().saturating_sub(left).max(42);
    let max_rows = (area.height / 2).clamp(6, 26);
    let visible_rows = (matches.len() as u16).min(max_rows);
    let desired_h = visible_rows + 4; // 2 border + 2 inner padding
    let mut rect = fit_modal_rect(area, desired_w, desired_h, 36, 6);
    rect.x = left.min(area.right().saturating_sub(rect.width));
    rect.y = input_area.y.saturating_sub(rect.height).max(area.y);
    f.render_widget(Clear, rect);
    f.render_widget(
        Block::default().style(Style::default().bg(theme::SURFACE_2())),
        rect,
    );
    let phase = modal_phase(app);
    draw_modal_frame(
        f,
        rect,
        phase,
        theme::NUR_GOLD(),
        " ⌘  commands ",
        None,
        " ↑↓/wheel · PgUp/Dn · ↵ fill/run · esc/✕ ",
    );
    let inner = modal_inner(rect);

    let sel = app.palette_idx.min(matches.len() - 1);
    let vis = inner.height as usize;
    // Clamp palette_scroll so the keyboard selection is always visible.
    let mut start = app.palette_scroll.min(sel);
    start = start.max(sel.saturating_sub(vis.saturating_sub(1)));
    let max_scroll = matches.len().saturating_sub(vis);
    start = start.min(max_scroll);
    app.palette_page = vis.max(1);
    app.palette_scroll = start;
    app.palette_hit = super::app::PickerHit {
        frame: rect,
        body: inner,
        close: Rect::new(rect.right().saturating_sub(5), rect.y, 3, 1),
        rows: (start..matches.len().min(start + vis))
            .map(|i| {
                (
                    i,
                    Rect::new(inner.x, inner.y + (i - start) as u16, inner.width, 1),
                )
            })
            .collect(),
        ..Default::default()
    };
    let lines: Vec<Line> = matches
        .iter()
        .enumerate()
        .skip(start)
        .take(vis)
        .map(|(i, (name, desc))| {
            if i == sel {
                // Pad the highlight to the full row: now that the palette spans
                // to the window edge, a highlight sized to the text alone would
                // stop mid-row and read as ragged.
                let head = format!(" {name:<12}");
                let body = format!(" {desc} ");
                let used =
                    UnicodeWidthStr::width(head.as_str()) + UnicodeWidthStr::width(body.as_str());
                let pad = (inner.width as usize).saturating_sub(used);
                Line::from(vec![
                    Span::styled(
                        head,
                        Style::default()
                            .fg(theme::ON_ACCENT_FG())
                            .bg(theme::NUR_GOLD())
                            .add_modifier(Modifier::BOLD),
                    ),
                    Span::styled(
                        body,
                        Style::default()
                            .fg(theme::ON_ACCENT_FG())
                            .bg(theme::NUR_GOLD()),
                    ),
                    Span::styled(" ".repeat(pad), Style::default().bg(theme::NUR_GOLD())),
                ])
            } else {
                Line::from(vec![
                    Span::styled(
                        format!(" {name:<12}"),
                        Style::default().fg(theme::NUR_GOLD_SKY()),
                    ),
                    Span::styled(format!(" {desc}"), theme::style_faint()),
                ])
            }
        })
        .collect();
    f.render_widget(
        Paragraph::new(lines).style(Style::default().bg(theme::SURFACE_2())),
        inner,
    );
    draw_picker_scrollbar(f, &mut app.palette_hit, matches.len(), start, vis);
}

// ── question modal ─────────────────────────────────────────────────────────
// OpenCode-style clarification: the model asks a close-ended question and the
// user picks. Same frame language as the approval modal; the body is the
// question plus numbered options instead of a diff preview.
fn draw_question(f: &mut Frame, app: &mut App, area: Rect) {
    let phase = modal_phase(app);
    let Some(q) = app.question.as_mut() else {
        return;
    };
    draw_question_state(f, q, area, phase);
}

fn draw_question_state(f: &mut Frame, q: &mut super::app::QuestionState, area: Rect, phase: usize) {
    // Scroll against the actual inner rectangle. A minimum of eight body rows
    // used to put the selected option below the visible area on short terminals.
    let available = modal_inner(fit_modal_rect(area, 78, area.height, 48, 9));
    let max_body = (available.height as usize).clamp(1, 24);
    let col_w = (available.width as usize).saturating_sub(2).max(1);
    let mut body: Vec<String> = wrap_text(&q.question, col_w);
    if body.len() > 4 {
        let hidden = body.len() - 4;
        body.truncate(4);
        body.push(format!("… +{hidden} question line(s)"));
    }
    body.push(String::new());
    for (i, (label, desc)) in q.options.iter().enumerate().take(8) {
        let cursor = if q.picker.cursor == i { "▸" } else { " " };
        let tick = if q.multi_select {
            if q.picker.checked.get(i).copied().unwrap_or(false) {
                "[x]"
            } else {
                "[ ]"
            }
        } else {
            ""
        };
        let head = format!("{cursor} {} {tick}", i + 1);
        let head = head.trim_end().to_string();
        let first_w = col_w.saturating_sub(UnicodeWidthStr::width(head.as_str()) + 1);
        let mut first = truncate(label, first_w);
        let first_cells = UnicodeWidthStr::width(first.as_str());
        if first_cells < first_w {
            first.push_str(&" ".repeat(first_w - first_cells));
        }
        body.push(format!("{head} {first}"));
        if !desc.trim().is_empty() {
            for dl in wrap_text(desc, col_w.saturating_sub(6)) {
                body.push(format!("      {dl}"));
            }
        }
    }
    body.push(String::new());
    if q.typing {
        let prefix = "▸ Other: ";
        let room = col_w.saturating_sub(UnicodeWidthStr::width(prefix));
        body.push(format!("{prefix}{}", q.typed.visible(room)));
    } else {
        body.push("  o/tab Other - type a different answer".to_string());
    }
    q.vis_rows = max_body.max(1);
    let cursor_line = if q.typing {
        body.len().saturating_sub(1)
    } else {
        body.iter().position(|l| l.starts_with('▸')).unwrap_or(0)
    };
    if cursor_line < q.scroll {
        q.scroll = cursor_line;
    } else if cursor_line >= q.scroll + q.vis_rows {
        q.scroll = cursor_line + 1 - q.vis_rows;
    }
    q.scroll = q.scroll.min(body.len().saturating_sub(q.vis_rows));
    let shown: Vec<&str> = body
        .iter()
        .skip(q.scroll)
        .take(q.vis_rows)
        .map(String::as_str)
        .collect();
    let overflow = q.scroll > 0 || q.scroll + shown.len() < body.len();
    let content = shown.len() as u16;
    let rect = fit_modal_rect(area, 78, content + 4, 48, 9);
    f.render_widget(Clear, rect);
    f.render_widget(
        Block::default().style(Style::default().bg(theme::SURFACE_2())),
        rect,
    );
    let hue = theme::NUR_GOLD();
    let footer = if q.typing {
        "  ←→ edit · home/end · ctrl+u clear · ↵ send · esc options  "
    } else if q.multi_select {
        "  ↑↓/pg/home/end · 1-8/space toggle · o other · ↵ confirm  "
    } else {
        "  ↑↓/pg/home/end · 1-8 pick · o other · ↵ confirm  "
    };
    draw_modal_frame(
        f,
        rect,
        phase,
        hue,
        &format!(" ? {} ", q.header),
        None,
        footer,
    );
    let inner = modal_inner(rect);
    let inner_w = (inner.width as usize).saturating_sub(2);
    let mut lines: Vec<Line> = Vec::new();
    for l in &shown {
        lines.push(Line::from(Span::styled(
            format!("  {}", truncate(l, inner_w)),
            Style::default().fg(theme::FG()),
        )));
    }
    let _ = overflow; // viewport position is communicated by clipped content and cursor.
                      // Highlight the cursor row.
    let cursor_row = shown
        .iter()
        .position(|l| l.starts_with("▸"))
        .unwrap_or(usize::MAX);
    if cursor_row < lines.len() {
        lines[cursor_row] = Line::from(Span::styled(
            lines[cursor_row]
                .spans
                .iter()
                .map(|s| s.content.as_ref())
                .collect::<String>(),
            Style::default()
                .fg(theme::ON_ACCENT_FG())
                .bg(theme::NUR_GOLD())
                .add_modifier(Modifier::BOLD),
        ));
    }
    f.render_widget(
        Paragraph::new(lines).style(Style::default().bg(theme::SURFACE_2())),
        inner,
    );
}

/// Greedy word wrap for modal bodies (no hyphenation; overlong words cut).
fn wrap_text(text: &str, width: usize) -> Vec<String> {
    let width = width.max(10);
    let mut out = Vec::new();
    for para in text.split('\n') {
        let mut line = String::new();
        for word in para.split_whitespace() {
            if line.is_empty() {
                line.push_str(word);
            } else if line.chars().count() + 1 + word.chars().count() <= width {
                line.push(' ');
                line.push_str(word);
            } else {
                out.push(std::mem::take(&mut line));
                line.push_str(word);
            }
        }
        out.push(std::mem::take(&mut line));
    }
    out
}

// ── approval modal ─────────────────────────────────────────────────────────
fn draw_approval(f: &mut Frame, app: &App, area: Rect) {
    let Some(a) = &app.approval else { return };
    let preview = approval_preview(&a.name, &a.args);
    // body rows + 2 border + 2 inner padding.
    let max_body = area.height.saturating_sub(6).clamp(6, 18) as usize;
    let body_lines: Vec<&str> = preview.iter().map(|s| s.as_str()).take(max_body).collect();
    let overflow = preview.len() > max_body;
    let content = body_lines.len() as u16 + if overflow { 1 } else { 0 };
    let rect = fit_modal_rect(area, 78, content + 4, 48, 7);
    f.render_widget(Clear, rect);
    f.render_widget(
        Block::default().style(Style::default().bg(theme::SURFACE_2())),
        rect,
    );
    let family = theme::tool_family(&a.name);
    let hue = theme::tool_color(&a.name);
    let phase = modal_phase(app);
    draw_modal_frame(
        f,
        rect,
        phase,
        hue,
        &format!(" ⚠ {}approve · {} · {family} ", if a.from_subagent { "subagent " } else { "" }, a.name),
        None,
        &format!(
            "  y once   ·   a always: {}   ·   n/esc deny  ",
            approval_grant_label(&a.name, &a.args)
        ),
    );
    let inner = modal_inner(rect);

    let col_w = (inner.width as usize).saturating_sub(4).max(20);
    let mut lines: Vec<Line> = Vec::new();
    for l in &body_lines {
        let style = if l.starts_with('+') && !l.starts_with("+++") {
            Style::default().fg(theme::SUCCESS())
        } else if l.starts_with('-') && !l.starts_with("---") {
            Style::default().fg(theme::ERROR())
        } else if l.starts_with("@@") || l.starts_with("path ") || l.starts_with("cmd ") {
            Style::default().fg(theme::NUR_GOLD_SKY())
        } else {
            Style::default().fg(theme::MUTED())
        };
        lines.push(Line::from(Span::styled(
            format!("  {}", truncate(l, col_w)),
            style,
        )));
    }
    if preview.len() > max_body {
        lines.push(Line::from(Span::styled(
            format!("  … +{} more lines", preview.len() - max_body),
            theme::style_faint(),
        )));
    }
    f.render_widget(
        Paragraph::new(lines).style(Style::default().bg(theme::SURFACE_2())),
        inner,
    );
}

/// What `a` grants for the rest of the session, short enough for the footer.
fn approval_grant_label(tool: &str, args: &str) -> String {
    let label = crate::agent::permissions::session_grant_label(tool, args);
    if label.chars().count() > 28 {
        format!("{}…", label.chars().take(27).collect::<String>())
    } else {
        label
    }
}

/// Human-readable approval body: unified mini-diff for edits, command for bash.
fn approval_preview(tool: &str, args: &str) -> Vec<String> {
    let Ok(v) = serde_json::from_str::<serde_json::Value>(args) else {
        return pretty_args(args)
            .lines()
            .map(|s| s.to_string())
            .take(16)
            .collect();
    };
    match tool {
        "edit_file" => {
            let path = v.get("path").and_then(|x| x.as_str()).unwrap_or("?");
            let old = v.get("old_string").and_then(|x| x.as_str()).unwrap_or("");
            let new = v.get("new_string").and_then(|x| x.as_str()).unwrap_or("");
            let mut out = vec![format!("path {path}")];
            out.extend(mini_unified_diff(old, new, 12));
            out
        }
        "write_file" => {
            let path = v.get("path").and_then(|x| x.as_str()).unwrap_or("?");
            let content = v.get("content").and_then(|x| x.as_str()).unwrap_or("");
            let mut out = vec![format!("path {path}  (write)")];
            for l in content.lines().take(12) {
                out.push(format!("+{l}"));
            }
            if content.lines().count() > 12 {
                out.push(format!("… +{} lines", content.lines().count() - 12));
            }
            out
        }
        "multi_edit" => {
            let path = v.get("path").and_then(|x| x.as_str()).unwrap_or("?");
            let mut out = vec![format!("path {path}  (multi_edit)")];
            if let Some(edits) = v.get("edits").and_then(|e| e.as_array()) {
                out.push(format!("@@ {} edit(s)", edits.len()));
                for (i, e) in edits.iter().take(4).enumerate() {
                    let old = e.get("old_string").and_then(|x| x.as_str()).unwrap_or("");
                    let new = e.get("new_string").and_then(|x| x.as_str()).unwrap_or("");
                    out.push(format!("── edit {} ──", i + 1));
                    out.extend(mini_unified_diff(old, new, 4));
                }
                if edits.len() > 4 {
                    out.push(format!("… +{} more edits", edits.len() - 4));
                }
            }
            out
        }
        "apply_patch" => {
            let patch = v
                .get("patch")
                .or_else(|| v.get("input"))
                .and_then(|x| x.as_str())
                .unwrap_or(args);
            patch.lines().take(16).map(|s| s.to_string()).collect()
        }
        "bash" => {
            let cmd = v.get("command").and_then(|x| x.as_str()).unwrap_or(args);
            vec![format!("cmd {cmd}")]
        }
        _ => pretty_args(args)
            .lines()
            .map(|s| s.to_string())
            .take(14)
            .collect(),
    }
}

/// Tiny unified-diff for approval trust (not a full Myers diff).
fn mini_unified_diff(old: &str, new: &str, max_lines: usize) -> Vec<String> {
    let old_lines: Vec<&str> = old.lines().collect();
    let new_lines: Vec<&str> = new.lines().collect();
    let mut out = Vec::new();
    out.push(format!("@@ -{} +{} @@", old_lines.len(), new_lines.len()));
    // Prefer showing the change region: first differing line onward.
    let mut i = 0usize;
    while i < old_lines.len() && i < new_lines.len() && old_lines[i] == new_lines[i] {
        i += 1;
    }
    let context = i.saturating_sub(1);
    for l in old_lines.iter().skip(context).take(max_lines) {
        out.push(format!("-{l}"));
    }
    for l in new_lines.iter().skip(context).take(max_lines) {
        out.push(format!("+{l}"));
    }
    if old_lines.len().saturating_sub(context) > max_lines
        || new_lines.len().saturating_sub(context) > max_lines
    {
        out.push("…".into());
    }
    out
}

/// Tools whose transcript card renders a green/red diff.
fn is_edit_tool(name: &str) -> bool {
    matches!(
        name,
        "write_file" | "edit_file" | "multi_edit" | "apply_patch" | "hashline_edit"
    )
}

/// Full edit/write content for an **expanded** transcript card (vs short
/// `approval_preview` used when collapsed / in the approval modal).
fn transcript_edit_diff(tool: &str, args: &str) -> Vec<String> {
    let Ok(v) = serde_json::from_str::<serde_json::Value>(args) else {
        return pretty_args(args)
            .lines()
            .map(|s| s.to_string())
            .take(80)
            .collect();
    };
    match tool {
        "edit_file" => {
            let path = v.get("path").and_then(|x| x.as_str()).unwrap_or("?");
            let old = v.get("old_string").and_then(|x| x.as_str()).unwrap_or("");
            let new = v.get("new_string").and_then(|x| x.as_str()).unwrap_or("");
            let mut out = vec![format!("path {path}")];
            out.extend(mini_unified_diff(old, new, 80));
            out
        }
        "write_file" => {
            let path = v.get("path").and_then(|x| x.as_str()).unwrap_or("?");
            let content = v.get("content").and_then(|x| x.as_str()).unwrap_or("");
            let n = content.lines().count();
            let mut out = vec![format!("path {path}  (write · {n} lines)")];
            for l in content.lines().take(100) {
                out.push(format!("+{l}"));
            }
            if n > 100 {
                out.push(format!("… +{} more lines", n - 100));
            }
            out
        }
        "multi_edit" => {
            let path = v.get("path").and_then(|x| x.as_str()).unwrap_or("?");
            let mut out = vec![format!("path {path}  (multi_edit)")];
            if let Some(edits) = v.get("edits").and_then(|e| e.as_array()) {
                out.push(format!("@@ {} edit(s)", edits.len()));
                for (i, e) in edits.iter().enumerate() {
                    let old = e.get("old_string").and_then(|x| x.as_str()).unwrap_or("");
                    let new = e.get("new_string").and_then(|x| x.as_str()).unwrap_or("");
                    out.push(format!("── edit {} ──", i + 1));
                    out.extend(mini_unified_diff(old, new, 24));
                }
            }
            out
        }
        "apply_patch" => {
            let patch = v
                .get("patch")
                .or_else(|| v.get("input"))
                .and_then(|x| x.as_str())
                .unwrap_or(args);
            patch.lines().take(120).map(|s| s.to_string()).collect()
        }
        _ => approval_preview(tool, args),
    }
}

/// `error: tool error: foo` → `foo` for a clean transcript failure line.
fn strip_tool_error_prefix(s: &str) -> String {
    let mut t = s.trim();
    for p in ["error: tool error: ", "error: ", "tool error: "] {
        if let Some(rest) = t.strip_prefix(p) {
            t = rest.trim();
        }
    }
    t.to_string()
}

/// Classify a unified-diff line.
enum DiffKind {
    Add,
    Del,
    Meta,
    Context,
}

fn diff_kind(l: &str) -> DiffKind {
    if l.starts_with('+') && !l.starts_with("+++") {
        DiffKind::Add
    } else if l.starts_with('-') && !l.starts_with("---") {
        DiffKind::Del
    } else if l.starts_with("@@")
        || l.starts_with("path ")
        || l.starts_with("cmd ")
        || l.starts_with("── ")
    {
        DiffKind::Meta
    } else {
        DiffKind::Context
    }
}

/// Count added / removed lines in a diff preview.
fn diff_counts(lines: &[String]) -> (usize, usize) {
    let mut add = 0;
    let mut del = 0;
    for l in lines {
        match diff_kind(l) {
            DiffKind::Add => add += 1,
            DiffKind::Del => del += 1,
            _ => {}
        }
    }
    (add, del)
}

/// Render one diff line as a full-width Claude-Code style band: a coloured
/// gutter bar, `+`/`-`/space sign, tinted text, and a subtle background so
/// added/removed rows read as blocks. `indent` is the left margin (spaces).
fn diff_line(l: &str, indent: usize, width: usize) -> Line<'static> {
    let pad = " ".repeat(indent);
    match diff_kind(l) {
        DiffKind::Add => {
            let body = l.strip_prefix('+').unwrap_or(l);
            let text = pad_to(body, width.saturating_sub(indent + 2));
            Line::from(vec![
                Span::raw(pad),
                Span::styled("▎".to_string(), Style::default().fg(theme::SUCCESS())),
                Span::styled(
                    format!("+{text}"),
                    Style::default()
                        .fg(theme::DIFF_ADD_FG())
                        .bg(theme::DIFF_ADD_BG()),
                ),
            ])
        }
        DiffKind::Del => {
            let body = l.strip_prefix('-').unwrap_or(l);
            let text = pad_to(body, width.saturating_sub(indent + 2));
            Line::from(vec![
                Span::raw(pad),
                Span::styled("▎".to_string(), Style::default().fg(theme::ERROR())),
                Span::styled(
                    format!("-{text}"),
                    Style::default()
                        .fg(theme::DIFF_DEL_FG())
                        .bg(theme::DIFF_DEL_BG()),
                ),
            ])
        }
        DiffKind::Meta => Line::from(vec![
            Span::raw(pad),
            Span::styled(
                truncate(l, width.saturating_sub(indent)),
                Style::default()
                    .fg(theme::DIFF_META())
                    .add_modifier(Modifier::BOLD),
            ),
        ]),
        DiffKind::Context => Line::from(vec![
            Span::raw(pad),
            Span::styled("  ".to_string(), Style::default()),
            Span::styled(
                truncate(l, width.saturating_sub(indent + 2)),
                theme::style_faint(),
            ),
        ]),
    }
}

/// Right-pad a string to `w` display columns so diff band backgrounds fill the row.
fn pad_to(s: &str, w: usize) -> String {
    let cur = s.width();
    if cur >= w {
        // Truncate to width for a clean band edge.
        truncate(s, w)
    } else {
        format!("{s}{}", " ".repeat(w - cur))
    }
}

/// Stable-ish fingerprint so wrap cache can skip finished cells.
fn cell_wrap_key(cell: &Cell, spin_i: u64, session: &str) -> u64 {
    use std::collections::hash_map::DefaultHasher;
    use std::hash::{Hash, Hasher};
    let mut h = DefaultHasher::new();
    match cell {
        Cell::Banner => {
            1u8.hash(&mut h);
            // Banner gradient shimmers — re-wrap each spinner frame. Locked
            // design: never cache the banner still (that froze it in v0.38.3).
            spin_i.hash(&mut h);
        }
        Cell::User(t) => {
            2u8.hash(&mut h);
            t.hash(&mut h);
        }
        Cell::Image { path, label, .. } => {
            // Distinct tag + stable content hash: image cells never shimmer.
            14u8.hash(&mut h);
            path.hash(&mut h);
            label.hash(&mut h);
        }
        Cell::Assistant { text, streaming } => {
            3u8.hash(&mut h);
            text.hash(&mut h);
            streaming.hash(&mut h);
            #[cfg(feature = "image-peek")]
            crate::tui::latex::first_cached_png(text)
                .is_some()
                .hash(&mut h);
            if *streaming {
                spin_i.hash(&mut h);
            }
        }
        Cell::Thinking {
            text,
            active,
            duration,
            expanded,
            ..
        } => {
            4u8.hash(&mut h);
            text.hash(&mut h);
            active.hash(&mut h);
            expanded.hash(&mut h);
            duration.map(|d| d.as_millis()).hash(&mut h);
            if *active {
                spin_i.hash(&mut h);
            }
        }
        Cell::Tool {
            name,
            args,
            result,
            ok,
            duration,
            expanded,
            ..
        } => {
            5u8.hash(&mut h);
            name.hash(&mut h);
            args.hash(&mut h);
            result.hash(&mut h);
            ok.hash(&mut h);
            expanded.hash(&mut h);
            duration.map(|d| d.as_millis()).hash(&mut h);
            if ok.is_none() {
                spin_i.hash(&mut h);
            }
        }
        Cell::TurnDone {
            duration,
            thought,
            interrupted,
        } => {
            6u8.hash(&mut h);
            duration.as_millis().hash(&mut h);
            thought.as_millis().hash(&mut h);
            interrupted.hash(&mut h);
        }
        Cell::Info { text, tone } => {
            7u8.hash(&mut h);
            text.hash(&mut h);
            // tone as discriminant
            format!("{tone:?}").hash(&mut h);
        }
        Cell::Queued { text, .. } => {
            9u8.hash(&mut h);
            text.hash(&mut h);
        }
        Cell::Graph { lines, live } => {
            10u8.hash(&mut h);
            lines.hash(&mut h);
            live.hash(&mut h);
            if *live {
                spin_i.hash(&mut h);
            }
        }
        Cell::Swarm { live, detail } => {
            11u8.hash(&mut h);
            session.hash(&mut h);
            live.hash(&mut h);
            detail.hash(&mut h);
            if *live {
                // Reads the registry every frame; the spinner tick is the clock.
                spin_i.hash(&mut h);
            } else {
                // Frozen: fingerprint the table so a later run still repaints.
                for run in crate::agent::swarm::snapshot_for(session) {
                    run.id.hash(&mut h);
                    run.state.hash(&mut h);
                    run.tools_done.hash(&mut h);
                    run.tokens.hash(&mut h);
                }
            }
        }
        Cell::Error(t) => {
            8u8.hash(&mut h);
            t.hash(&mut h);
        }
        Cell::Resume {
            plan,
            armed,
            settled,
        } => {
            9u8.hash(&mut h);
            // The headline carries the countdown, so it is the key.
            super::app::resume::resume_headline(plan, *armed, settled.as_deref()).hash(&mut h);
            plan.reason.hash(&mut h);
        }
    }
    h.finish()
}

/// Full write/edit content for the peek dialogue (not the short card preview).
pub fn tool_file_peek_body(name: &str, args: &str, result: Option<&str>) -> String {
    let Ok(v) = serde_json::from_str::<serde_json::Value>(args) else {
        return format!("tool: {name}\nargs: {args}\n---\n{}", result.unwrap_or(""));
    };
    let mut s = String::new();
    s.push_str(&format!("tool: {name}\n"));
    match name {
        "write_file" => {
            let path = v.get("path").and_then(|x| x.as_str()).unwrap_or("?");
            let content = v.get("content").and_then(|x| x.as_str()).unwrap_or("");
            let n = content.lines().count();
            s.push_str(&format!("path: {path}\nlines: {n}\n---\n"));
            s.push_str(content);
            if !content.ends_with('\n') {
                s.push('\n');
            }
        }
        "edit_file" => {
            let path = v.get("path").and_then(|x| x.as_str()).unwrap_or("?");
            let old = v.get("old_string").and_then(|x| x.as_str()).unwrap_or("");
            let new = v.get("new_string").and_then(|x| x.as_str()).unwrap_or("");
            s.push_str(&format!(
                "path: {path}\n--- old ---\n{old}\n--- new ---\n{new}\n"
            ));
        }
        "multi_edit" => {
            let path = v.get("path").and_then(|x| x.as_str()).unwrap_or("?");
            s.push_str(&format!("path: {path}\n"));
            if let Some(edits) = v.get("edits").and_then(|e| e.as_array()) {
                s.push_str(&format!("edits: {}\n", edits.len()));
                for (i, e) in edits.iter().enumerate() {
                    let old = e.get("old_string").and_then(|x| x.as_str()).unwrap_or("");
                    let new = e.get("new_string").and_then(|x| x.as_str()).unwrap_or("");
                    s.push_str(&format!(
                        "\n── edit {} ──\n- old:\n{old}\n+ new:\n{new}\n",
                        i + 1
                    ));
                }
            }
        }
        "apply_patch" => {
            let patch = v
                .get("patch")
                .or_else(|| v.get("input"))
                .and_then(|x| x.as_str())
                .unwrap_or(args);
            s.push_str("---\n");
            s.push_str(patch);
        }
        _ => {
            s.push_str(&format!("args: {args}\n"));
        }
    }
    if let Some(r) = result {
        if !r.trim().is_empty() {
            s.push_str("\n--- result ---\n");
            s.push_str(r);
        }
    }
    s
}

// ── helpers ────────────────────────────────────────────────────────────────
/// `ast_grep` card line: the shape, and `→ replacement` when it rewrites.
fn ast_grep_summary(v: &serde_json::Value) -> String {
    let field = |k: &str| v.get(k).and_then(|x| x.as_str()).filter(|s| !s.is_empty());
    let action = field("action").unwrap_or("search");
    let shape = field("pattern")
        .map(str::to_string)
        .or_else(|| field("kind").map(|k| format!("kind {k}")))
        .or_else(|| field("rule").map(|r| format!("rule {r}")))
        .or_else(|| field("inline_rule").map(|_| "inline rule".to_string()))
        .unwrap_or_else(|| "project rules".to_string());
    let scope = match (field("path"), field("glob")) {
        (Some(p), Some(g)) => format!(" in {p} ({g})"),
        (Some(p), None) => format!(" in {p}"),
        (None, Some(g)) => format!(" ({g})"),
        (None, None) => String::new(),
    };
    let line = match (action, field("rewrite")) {
        ("rewrite" | "apply", Some(r)) => format!("{action} {shape} → {r}{scope}"),
        _ if action == "search" => format!("{shape}{scope}"),
        _ => format!("{action} {shape}{scope}"),
    };
    truncate(&line, 80)
}

fn summarize_args(tool: &str, args: &str) -> String {
    if let Ok(v) = serde_json::from_str::<serde_json::Value>(args) {
        if tool == "ast_grep" {
            return ast_grep_summary(&v);
        }
        let key = match tool {
            "bash" => "command",
            "read_file" | "write_file" | "edit_file" | "multi_edit" | "apply_patch"
            | "hashline_edit" | "list_dir" => "path",
            "grep" | "glob" => "pattern",
            "web_fetch" => "url",
            "sgrep" | "web_search" => "query",
            "git_diff" => "mode",
            "agent" => "description",
            "memory" => "action",
            "skill" => "name",
            _ => "",
        };
        if let Some(s) = v.get(key).and_then(|x| x.as_str()) {
            return truncate(s, 80);
        }
        if let Some(obj) = v.as_object() {
            for (_, val) in obj {
                if let Some(s) = val.as_str() {
                    return truncate(s, 80);
                }
            }
        }
    }
    truncate(args, 80)
}

/// Last two path components — enough to recognize a repo without eating the row.
fn image_cell_caption_path(p: &str) -> String {
    let parts: Vec<&str> = p.split(['\\', '/']).filter(|s| !s.is_empty()).collect();
    match parts.len() {
        0 => p.to_string(),
        1 => parts[0].to_string(),
        n => format!("{}\\{}", parts[n - 2], parts[n - 1]),
    }
}

fn pretty_args(args: &str) -> String {
    serde_json::from_str::<serde_json::Value>(args)
        .and_then(|v| serde_json::to_string_pretty(&v))
        .unwrap_or_else(|_| args.to_string())
}

fn field_tail(s: &str, max: usize) -> String {
    let mut width = 0;
    let mut tail = Vec::new();
    for ch in s.chars().rev() {
        let next = UnicodeWidthChar::width(ch).unwrap_or(0);
        if width + next > max {
            break;
        }
        tail.push(ch);
        width += next;
    }
    tail.into_iter().rev().collect()
}

fn truncate(s: &str, max: usize) -> String {
    let s = s.replace('\n', " ⏎ ");
    if UnicodeWidthStr::width(s.as_str()) <= max {
        return s;
    }
    if max == 0 {
        return String::new();
    }
    let mut result = String::new();
    let mut width = 0;
    for ch in s.chars() {
        let next = UnicodeWidthChar::width(ch).unwrap_or(0);
        if width + next > max - 1 {
            break;
        }
        result.push(ch);
        width += next;
    }
    result.push('…');
    result
}

fn capitalize(s: &str) -> String {
    let mut c = s.chars();
    match c.next() {
        Some(f) => f.to_uppercase().collect::<String>() + c.as_str(),
        None => String::new(),
    }
}

fn draw_ctx_menu(f: &mut Frame, app: &mut App) {
    use super::app::CTX_ACTIONS;
    let area = f.area();
    // content rows + 2 border + 2 inner padding, so the shared ornate frame fits.
    let desired_h: u16 = CTX_ACTIONS.len() as u16 + 4;
    let fitted = fit_modal_rect(area, 34, desired_h, 20, 4);
    let menu_w = fitted.width;
    let menu_h = fitted.height;
    // Anchor to where the menu OPENED (fixed), not the live cursor — so
    // wheeling through the options never drifts the box.
    let (ax, ay) = app.ctx_menu.as_ref().map(|m| m.anchor).unwrap_or((0, 0));
    let x = ax.min(area.right().saturating_sub(menu_w).saturating_sub(1));
    let y = ay.min(area.bottom().saturating_sub(menu_h).saturating_sub(1));
    let frame = Rect::new(x, y, menu_w, menu_h);

    f.render_widget(Clear, frame);
    f.render_widget(
        Block::default().style(Style::default().bg(theme::SURFACE_2())),
        frame,
    );
    let phase = modal_phase(app);
    draw_modal_frame(
        f,
        frame,
        phase,
        theme::NUR_GOLD(),
        " prompt ",
        None,
        "  ↑↓/wheel move  ·  ↵ choose  ·  esc  ",
    );
    let inner = modal_inner(frame);

    let sel = app.ctx_menu.as_ref().map(|m| m.selected).unwrap_or(0);
    let start = selection_window_start(CTX_ACTIONS.len(), sel, inner.height as usize);
    let mut actions = Vec::new();
    for ((i, (glyph, label)), ar) in CTX_ACTIONS
        .iter()
        .enumerate()
        .skip(start)
        .zip(ctx_menu_row_rects(frame))
    {
        let selected = i == sel;
        let (fg, bg) = if selected {
            (theme::BG(), theme::NUR_GOLD())
        } else {
            (theme::FG(), theme::SURFACE_2())
        };
        let marker = if selected { "❯ " } else { "  " };
        let line = Line::from(vec![
            Span::styled(
                format!("{marker}{glyph}  "),
                Style::default().fg(fg).bg(bg).add_modifier(Modifier::BOLD),
            ),
            Span::styled(
                format!(
                    "{label:<width$}",
                    width = inner.width.saturating_sub(6) as usize
                ),
                Style::default().fg(fg).bg(bg),
            ),
        ]);
        f.render_widget(Paragraph::new(line).style(Style::default().bg(bg)), ar);
        actions.push((i, ar));
    }

    if let Some(menu) = &mut app.ctx_menu {
        menu.hit.frame = frame;
        menu.hit.actions = actions;
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn viewport_limits_work_and_handles_empty_or_past_end_scroll() {
        assert_eq!(visible_rows(9_960, 40, 10_000).count(), 40);
        assert_eq!(visible_rows(9_990, 40, 10_000).count(), 10);
        assert!(visible_rows(10, 40, 0).is_empty());
        assert!(visible_rows(usize::MAX, 40, 10).is_empty());
    }

    #[test]
    fn compact_success_rows_fit_without_hiding_peek() {
        let mut lines = Vec::new();
        compact_tool_line(
            "read_file",
            r#"{"path":"src/agent/loop.rs"}"#,
            Some(Duration::from_millis(42)),
            80,
            &mut lines,
        );
        assert_eq!(wrap::wrap_lines(&lines, 80).len(), 1);
        assert!(line_to_plain(&lines[0]).contains("click to peek"));
        let mut prompt = Vec::new();
        user_prompt_card("修复这个问题 🦀", 20, &mut prompt);
        assert!(wrap::wrap_lines(&prompt, 20)
            .iter()
            .all(|line| UnicodeWidthStr::width(line_to_plain(line).as_str()) <= 20));
    }

    /// Isolated row-materialization benchmark, not an end-to-end TUI latency claim.
    /// Actual production draw, with long history and every animation enabled.
    /// Run alone in an explicit temporary NUR_HOME; records timing + allocations.
    #[test]
    #[ignore]
    fn transcript_draw_benchmark() {
        use ratatui::{backend::TestBackend, Terminal};
        let home = std::env::var_os("NUR_HOME").expect("benchmark requires an isolated NUR_HOME");
        let cwd = std::path::PathBuf::from(home).join("draw-workspace");
        std::fs::create_dir_all(&cwd).unwrap();
        let cfg = crate::config::Config {
            native_memory: false,
            theme: Some("gold".into()),
            ..Default::default()
        };
        let session = crate::agent::Session::new_for_provider(
            "e2e-model",
            "vllm",
            &cwd.display().to_string(),
        );
        let usage =
            crate::usage::UsageTracker::new(session.id.clone(), "e2e-model".into(), cwd.clone());
        let client =
            crate::api::ApiClient::for_provider("http://127.0.0.1:1/v1", "", "vllm").unwrap();
        let mode = crate::agent::SharedMode::new(crate::agent::PermissionMode::Manual);
        let mut app = super::super::app::new_app(client, cfg, cwd, mode, session, usage);
        for i in 0..300 {
            app.cells.push(Cell::User(format!("Prompt {i}")));
            app.cells.push(Cell::Assistant { text: "Finished explanation with a list and a code example.\n\n- First step\n- Second step\n\n```rust\nlet value = 42;\n```\n".repeat(24), streaming: false });
        }
        app.transcript_revision += 1;
        let mut terminal = Terminal::new(TestBackend::new(120, 32)).unwrap();
        terminal.draw(|frame| draw(frame, &mut app)).unwrap();
        let stable_string = app
            .plain_lines
            .iter()
            .find(|line| line.contains("Finished explanation"))
            .unwrap()
            .as_ptr();
        let mut report = Vec::new();
        for scenario in [
            "idle",
            "typing",
            "scrolling",
            "streaming",
            "theme",
            "resize",
        ] {
            let mut times = Vec::new();
            let mut allocations = 0;
            let mut bytes = 0;
            if scenario == "streaming" {
                app.cells.push(Cell::Assistant {
                    text: "Streaming".into(),
                    streaming: true,
                });
                app.transcript_revision += 1;
            }
            for i in 0..40 {
                app.spinner_epoch = std::time::Instant::now() - Duration::from_millis(i * 90);
                match scenario {
                    "typing" => app.input.set_text(&format!("Draft {i}")),
                    "scrolling" => app.scroll_from_bottom = i as usize * 4,
                    "streaming" => {
                        if let Some(Cell::Assistant { text, .. }) = app.cells.last_mut() {
                            text.push_str(" next");
                        }
                        app.transcript_revision += 1;
                    }
                    "theme" if i == 0 => {
                        assert!(theme::set_theme("moss"));
                    }
                    "resize" if i == 0 => {
                        terminal.backend_mut().resize(90, 32);
                    }
                    _ => {}
                }
                let started = std::time::Instant::now();
                let counts = crate::test_alloc::measure(|| {
                    terminal.draw(|frame| draw(frame, &mut app)).unwrap();
                });
                times.push(started.elapsed().as_secs_f64() * 1000.0);
                allocations += counts.allocations;
                bytes += counts.bytes;
            }
            let cold_transition_ms = times[0];
            times.sort_by(f64::total_cmp);
            if scenario == "idle" {
                assert_eq!(
                    app.plain_lines
                        .iter()
                        .find(|line| line.contains("Finished explanation"))
                        .unwrap()
                        .as_ptr(),
                    stable_string,
                    "animated banner rebuilt finished plain text"
                );
            }
            report.push(serde_json::json!({"scenario":scenario,"median_ms":times[20],"p95_ms":times[38],"mean_allocations":allocations/40,"mean_allocated_bytes":bytes/40,"cold_transition_ms":cold_transition_ms}));
        }
        let path = std::env::var_os("NUR_DRAW_REPORT")
            .map(std::path::PathBuf::from)
            .unwrap_or_else(|| app.cwd.join("draw-report.json"));
        std::fs::write(&path, serde_json::to_string_pretty(&report).unwrap()).unwrap();
        eprintln!("{}", serde_json::to_string_pretty(&report).unwrap());
    }

    /// Dev harness: the real `draw()` over a transcript holding every card kind,
    /// dumped per theme as TSV (same format as `typography_preview`) so the
    /// frames can be reviewed as images and contrast-audited.
    ///
    /// ```text
    /// NUR_HOME=<temp> NUR_FRAME_DUMP=.nur/frames cargo test --bin nur transcript_frames_preview -- --ignored
    /// py scripts/render_typo_preview.py .nur/frames .nur/frames-png
    /// ```
    #[test]
    #[ignore]
    fn transcript_frames_preview() {
        use ratatui::{backend::TestBackend, Terminal};
        let Ok(dir) = std::env::var("NUR_FRAME_DUMP") else {
            return;
        };
        let home = std::env::var_os("NUR_HOME").expect("preview requires an isolated NUR_HOME");
        std::fs::create_dir_all(&dir).expect("dump dir");
        let cwd = std::path::PathBuf::from(home).join("frames-workspace");
        std::fs::create_dir_all(&cwd).unwrap();
        let cfg = crate::config::Config {
            native_memory: false,
            theme: Some("gold".into()),
            ..Default::default()
        };
        let session = crate::agent::Session::new_for_provider(
            "e2e-model",
            "vllm",
            &cwd.display().to_string(),
        );
        let usage =
            crate::usage::UsageTracker::new(session.id.clone(), "e2e-model".into(), cwd.clone());
        let client =
            crate::api::ApiClient::for_provider("http://127.0.0.1:1/v1", "", "vllm").unwrap();
        let mode = crate::agent::SharedMode::new(crate::agent::PermissionMode::Manual);
        let mut app = super::super::app::new_app(client, cfg, cwd, mode, session, usage);
        let now = std::time::Instant::now();
        let tool =
            |name: &str, args: &str, result: &str, ok: Option<bool>, expanded: bool| Cell::Tool {
                name: name.into(),
                args: args.into(),
                result: Some(result.into()),
                ok,
                started: now,
                duration: ok.map(|_| Duration::from_millis(42)),
                expanded,
            };
        app.cells.extend([
            Cell::User("Give every transcript piece a theme-aligned frame.".into()),
            Cell::Thinking {
                text: "Frames go around the content rect.\nHitboxes stay put.".into(),
                active: false,
                started: now,
                duration: Some(Duration::from_millis(2300)),
                expanded: false,
            },
            tool("read_file", r#"{"path":"src/tui/ui.rs"}"#, "fn draw()", Some(true), false),
            tool("grep", r#"{"pattern":"draw_transcript"}"#, "ui.rs:2191", Some(true), false),
            tool("git_status", "{}", "clean", Some(true), false),
            tool(
                "bash",
                r#"{"command":"cargo test cards"}"#,
                "running 7 tests\ntest result: ok. 7 passed",
                Some(true),
                true,
            ),
            tool("web_fetch", r#"{"url":"https://example.test"}"#, "", None, false),
            tool("edit_file", r#"{"path":"src/x.rs","old_string":"a","new_string":"b"}"#, "error: old_string not found", Some(false), false),
            Cell::Assistant {
                text: "Every piece now sits in its own **frame**.\n\n- prompts are gold\n- answers take the `seafoam` role\n\n```rust\nlet frame = cards::frame_hue(cell);\n```\n".into(),
                streaming: false,
            },
            Cell::TurnDone {
                duration: Duration::from_secs(14),
                thought: Duration::from_millis(2300),
                interrupted: false,
            },
            Cell::Info {
                text: "plan mode · writes blocked".into(),
                tone: theme::Tone::Plan,
            },
            Cell::User("And the errors?".into()),
            Cell::Thinking {
                text: "Checking".into(),
                active: true,
                started: now,
                duration: None,
                expanded: true,
            },
            Cell::Error("provider error: 429 too many requests".into()),
            Cell::Queued {
                id: uuid::Uuid::new_v4(),
                text: "then ship it".into(),
            },
            Cell::Assistant {
                text: "Streaming the answer".into(),
                streaming: true,
            },
        ]);
        let hex = |c: Color| match c {
            Color::Rgb(r, g, b) => format!("#{r:02X}{g:02X}{b:02X}"),
            _ => "reset".into(),
        };
        for theme_id in theme::theme_ids() {
            assert!(theme::set_theme(theme_id));
            app.transcript_revision += 1;
            let (width, height) = (100u16, 96u16);
            let mut terminal = Terminal::new(TestBackend::new(width, height)).unwrap();
            terminal.draw(|frame| draw(frame, &mut app)).unwrap();
            let mut out = format!(
                "# theme={theme_id} width={width} rows={height} bg={} fg={}\n",
                hex(theme::BG()),
                hex(theme::FG())
            );
            let buf = terminal.backend().buffer();
            for y in 0..height {
                for x in 0..width {
                    let c = &buf[(x, y)];
                    out.push_str(&format!(
                        "{y}\t{x}\t{}\t{}\t{}\t{}\n",
                        hex(c.fg),
                        hex(c.bg),
                        c.modifier.bits(),
                        c.symbol()
                    ));
                }
            }
            std::fs::write(format!("{dir}/{theme_id}.tsv"), out).unwrap();
        }
        theme::set_theme("gold");
    }

    #[test]
    #[ignore]
    fn viewport_row_benchmark() {
        let cwd = std::env::current_dir().unwrap();
        let lines: Vec<_> = (0..10_000)
            .map(|i| {
                Line::from(format!(
                    "result {i}: src/tui/ui.rs https://example.com/item/{i}"
                ))
            })
            .collect();
        let start = std::time::Instant::now();
        for line in &lines {
            let line = std::hint::black_box(line.clone());
            let text = line_to_plain(&line);
            std::hint::black_box(crate::open_uri::find_url_spans(&text));
            std::hint::black_box(crate::open_uri::find_path_spans(&text, &cwd));
        }
        let full = start.elapsed();
        let mut cache = super::super::links::LinkCache::default();
        let start = std::time::Instant::now();
        for index in visible_rows(9_960, 40, lines.len()) {
            let line = std::hint::black_box(lines[index].clone());
            std::hint::black_box(cache.get(&cwd, &line_to_plain(&line)));
        }
        eprintln!(
            "10,000 rows / 40 visible: full materialization {:?}; visible cold {:?}",
            full,
            start.elapsed()
        );
        let start = std::time::Instant::now();
        for index in visible_rows(9_960, 40, lines.len()) {
            std::hint::black_box(cache.get(&cwd, &line_to_plain(&lines[index])));
        }
        eprintln!("visible warm {:?}", start.elapsed());
    }

    #[test]
    #[ignore]
    fn ui_pass_preview() {
        use super::super::inspector::{draw_rows, Inspector, Target};
        use ratatui::{backend::TestBackend, Terminal};
        let dir = std::path::Path::new(".nur/ui-pass-preview");
        std::fs::create_dir_all(dir).unwrap();
        for theme_id in theme::theme_ids() {
            assert!(theme::set_theme(theme_id));
            for width in [60u16, 120] {
                let height = 22;
                let mut terminal = Terminal::new(TestBackend::new(width, height)).unwrap();
                let mut inspector = Inspector::default();
                let rows = vec![
                    (
                        "✓ edit_file · 42ms".into(),
                        Some(Target::Cell(0)),
                        theme::SUCCESS(),
                    ),
                    (
                        "  src/agent/session.rs".into(),
                        Some(Target::Cell(0)),
                        theme::FG(),
                    ),
                    (String::new(), None, theme::FG()),
                    (
                        "✓ apply_patch · 18ms".into(),
                        Some(Target::Cell(1)),
                        theme::SUCCESS(),
                    ),
                    ("  src/tui/ui.rs".into(), Some(Target::Cell(1)), theme::FG()),
                ];
                terminal.draw(|f| {
                f.render_widget(Block::default().style(theme::style_canvas()), f.area());
                let main_width = if width >= 90 { width-42 } else { width };
                let mut lines = Vec::new();
                user_prompt_card("Make the harness calmer and faster.", main_width as usize, &mut lines);
                compact_tool_line("read_file", r#"{"path":"src/tui/ui.rs"}"#, Some(Duration::from_millis(28)), main_width as usize, &mut lines);
                compact_tool_line("edit_file", r#"{"path":"src/agent/session.rs"}"#, Some(Duration::from_millis(42)), main_width as usize, &mut lines);
                lines.push(Line::default());
                lines.extend(assistant_prose_lines("Updated the transcript and inspector.\n\n- Completed tools stay compact.\n- Details open when you need them.", 80));
                f.render_widget(Paragraph::new(wrap::wrap_lines(&lines, main_width)), Rect::new(0,0,main_width,18));
                let panel = if width >= 90 { Rect::new(width-42,0,42,18) } else { Rect::new(0,0,width,18) };
                draw_rows(f, &mut inspector, &rows, panel);
                f.render_widget(Paragraph::new("What should we work on next?").block(Block::default().borders(Borders::ALL).title(" NUR · F6 inspect ").style(theme::style_surface())), Rect::new(0,19,width,3));
            }).unwrap();
                let hex = |c: Color| match c {
                    Color::Rgb(r, g, b) => format!("#{r:02X}{g:02X}{b:02X}"),
                    _ => "reset".into(),
                };
                let mut output = format!(
                    "# theme={theme_id} width={width} rows={height} bg={} fg={}\n",
                    hex(theme::BG()),
                    hex(theme::FG())
                );
                for y in 0..height {
                    for x in 0..width {
                        let cell = &terminal.backend().buffer()[(x, y)];
                        output.push_str(&format!(
                            "{y}\t{x}\t{}\t{}\t{}\t{}\n",
                            hex(cell.fg),
                            hex(cell.bg),
                            cell.modifier.bits(),
                            cell.symbol()
                        ));
                    }
                }
                std::fs::write(dir.join(format!("{theme_id}-{width}.tsv")), output).unwrap();
            }
        }
    }

    #[test]
    fn image_attachment_never_reserves_a_pixel_canvas() {
        for width in [20, 40, 80, 160] {
            let mut lines = Vec::new();
            image_cell_lines("paste/screenshot.png", "image · 123 KB", width, &mut lines);
            assert_eq!(lines.len(), 3);
            let rows = wrap::wrap_lines(&lines, width as u16);
            assert!(rows.len() <= 3);
            assert!(rows
                .iter()
                .any(|line| line_to_plain(line).contains("click to peek")));
        }
    }

    use super::*;

    #[test]
    #[ignore]
    fn attachment_preview() {
        use ratatui::{backend::TestBackend, Terminal};
        let dir = std::path::Path::new(".nur/attachment-preview");
        std::fs::create_dir_all(dir).unwrap();
        for width in [40u16, 80] {
            let mut lines = Vec::new();
            user_prompt_card("Can you improve this screen?", width as usize, &mut lines);
            image_cell_lines(
                ".nur/media/paste/screenshot.png",
                "image · 42 KB",
                width as usize,
                &mut lines,
            );
            lines.push(Line::from(""));
            lines.push(Line::from("  Working on your request..."));
            lines.push(Line::from(""));
            lines.push(draft_attachment_line(2, width));
            lines.push(Line::from("  Add a follow-up message..."));
            let rows = wrap::wrap_lines(&lines, width);
            let height = rows.len() as u16;
            let mut terminal = Terminal::new(TestBackend::new(width, height)).unwrap();
            terminal
                .draw(|f| {
                    f.render_widget(Block::default().style(theme::style_canvas()), f.area());
                    f.render_widget(Paragraph::new(rows.clone()), f.area());
                })
                .unwrap();
            let hex = |c: Color| match c {
                Color::Rgb(r, g, b) => format!("#{r:02X}{g:02X}{b:02X}"),
                _ => "reset".into(),
            };
            let mut output = format!(
                "# theme=attachments width={width} rows={height} bg={} fg={}\n",
                hex(theme::BG()),
                hex(theme::FG())
            );
            let buffer = terminal.backend().buffer();
            for y in 0..height {
                for x in 0..width {
                    let cell = &buffer[(x, y)];
                    output.push_str(&format!(
                        "{y}\t{x}\t{}\t{}\t{}\t{}\n",
                        hex(cell.fg),
                        hex(cell.bg),
                        cell.modifier.bits(),
                        cell.symbol()
                    ));
                }
            }
            std::fs::write(dir.join(format!("attachments-{width}.tsv")), output).unwrap();
        }
    }

    /// Dev harness: render a representative assistant answer through the *real*
    /// prose pipeline (`assistant_prose_lines` → `wrap::wrap_lines` → the same
    /// Paragraph draw the transcript uses) under each theme, dumping the styled
    /// cells as TSV so the result can be inspected as an image instead of being
    /// reasoned about.
    ///
    /// ```text
    /// NUR_TYPO_DUMP=.nur/typo cargo test --bin nur typography_preview -- --ignored --nocapture
    /// ```
    ///
    /// Output: `<dir>/<theme>.tsv` with a `# theme=… width=… rows=… bg=…` header
    /// then `row \t col \t fg \t bg \t mods \t symbol` per cell. Render the dumps
    /// with `py scripts/render_typo_preview.py <dir> <out>` and check them against
    /// the contrast floor with `py scripts/contrast_audit.py <dir> 3.0`.
    /// A directory path in transcript output is painted in the `dir` role on
    /// exactly the columns `find_dir_spans` reports, and the rest of the line
    /// keeps its own styling - the hitbox and the paint must agree, or clicking
    /// the coloured text would open nothing.
    #[test]
    fn directory_spans_paint_the_columns_that_get_hitboxes() {
        let base = std::env::temp_dir().join(format!("nur-dirpaint-{}", std::process::id()));
        let target = base.join("crates").join("engine");
        std::fs::create_dir_all(&target).expect("temp tree");
        let rel = "crates/engine";
        let plain = format!("  wrote {rel} ok");
        let mut line = Line::from(Span::styled(
            plain.clone(),
            Style::default().fg(Color::Rgb(9, 9, 9)),
        ));

        let spans = crate::open_uri::find_path_spans(&plain, &base);
        assert_eq!(spans.len(), 1, "one directory: {spans:?}");
        let (lo, hi, path, kind) = spans[0].clone();
        assert_eq!(kind, crate::open_uri::PathKind::Dir);
        assert!(path.is_dir(), "{path:?}");
        paint_columns_fg(&mut line, lo, hi, theme::DIR());

        // Walk the line column by column: only the path columns may change.
        let mut painted = String::new();
        let mut col = 0usize;
        for span in &line.spans {
            for ch in span.content.chars() {
                let w = UnicodeWidthChar::width(ch).unwrap_or(0);
                if col < hi && col + w > lo {
                    assert_eq!(
                        span.style.fg,
                        Some(theme::DIR()),
                        "path columns must take the dir role: {plain:?}"
                    );
                    painted.push(ch);
                } else {
                    assert_eq!(
                        span.style.fg,
                        Some(Color::Rgb(9, 9, 9)),
                        "the rest of the line keeps its style"
                    );
                }
                col += w;
            }
        }
        assert_eq!(painted, rel, "the painted run is the path itself");
        std::fs::remove_dir_all(&base).ok();
    }

    /// Code rows carry a band; a directory inside one must not lose it.
    #[test]
    fn paint_columns_preserves_backgrounds() {
        let band = Style::default().bg(theme::CODE_BG());
        let mut line = Line::from(vec![Span::styled("ab ", band), Span::styled("cd", band)]);
        paint_columns_fg(&mut line, 3, 5, theme::DIR());
        let text: String = line.spans.iter().map(|s| s.content.as_ref()).collect();
        assert_eq!(text, "ab cd");
        let painted: Vec<&Span> = line
            .spans
            .iter()
            .filter(|s| s.style.fg == Some(theme::DIR()))
            .collect();
        assert_eq!(painted.len(), 1, "only 'cd' is repainted");
        assert_eq!(
            painted[0].style.bg,
            Some(theme::CODE_BG()),
            "the code band survives the repaint"
        );
    }

    #[test]
    #[ignore]
    fn typography_preview() {
        use ratatui::{backend::TestBackend, Terminal};
        let Ok(dir) = std::env::var("NUR_TYPO_DUMP") else {
            return;
        };
        std::fs::create_dir_all(&dir).expect("dump dir");
        let sample = SAMPLE_ANSWER;
        for theme_id in theme::theme_ids() {
            assert!(theme::set_theme(theme_id), "unknown theme {theme_id}");
            for width in [100u16, 72, 44] {
                let mut lines = Vec::new();
                lines.extend(assistant_prose_lines(sample, width as usize));
                let rows = wrap::wrap_lines(&lines, width);
                // Mirror what draw_transcript does to each wrapped line, so the
                // dump shows the transcript the user actually sees: every
                // existing path is clickable, and directories take the `dir`
                // role.
                let rows: Vec<Line<'static>> = rows
                    .into_iter()
                    .map(|mut line| {
                        let plain = line_to_plain(&line);
                        for (lo, hi, _p, kind) in crate::open_uri::find_path_spans(
                            &plain,
                            &std::env::current_dir().unwrap_or_else(|_| std::env::temp_dir()),
                        ) {
                            if kind == crate::open_uri::PathKind::Dir {
                                paint_columns_fg(&mut line, lo, hi, theme::DIR());
                            }
                        }
                        line
                    })
                    .collect();
                let height = (rows.len() as u16 + 2).max(4);
                let mut terminal = Terminal::new(TestBackend::new(width, height)).unwrap();
                terminal
                    .draw(|f| {
                        let area = f.area();
                        f.render_widget(Block::default().style(theme::style_canvas()), area);
                        f.render_widget(Paragraph::new(rows.clone()), area);
                    })
                    .unwrap();
                let buf = terminal.backend().buffer().clone();
                let hex = |c: Color| match c {
                    Color::Rgb(r, g, b) => format!("#{r:02X}{g:02X}{b:02X}"),
                    Color::Reset => "reset".to_string(),
                    other => format!("{other:?}"),
                };
                let mut out = String::new();
                out.push_str(&format!(
                    "# theme={theme_id} width={width} rows={height} bg={} fg={}\n",
                    hex(theme::BG()),
                    hex(theme::FG())
                ));
                for y in 0..height {
                    for x in 0..width {
                        let c = &buf[(x, y)];
                        out.push_str(&format!(
                            "{y}\t{x}\t{}\t{}\t{}\t{}\n",
                            hex(c.fg),
                            hex(c.bg),
                            c.modifier.bits(),
                            c.symbol()
                        ));
                    }
                }
                let path = format!("{dir}/{theme_id}-{width}.tsv");
                std::fs::write(&path, out).expect("write dump");
            }
        }
        theme::set_theme("gold");
    }

    /// The shape of answer the transcript actually renders: headings, emphasis,
    /// inline code, lists (flat + nested + ordered + task), a quote, a fenced
    /// block, and a deliberately long paragraph (the wrap stress case).
    const SAMPLE_ANSWER: &str = r#"## Findings

I checked the **auth path** and found two problems. One is a real bug; the other is cosmetic but worth fixing while we are here.

- **Token refresh races.** `refresh()` runs from the stream loop *and* the UI thread with no shared lock, so two refreshes can interleave and the loser overwrites the writer's token - which is exactly the 401 you saw after an idle minute.
- **Duplicated logging.** Every retry logs `auth retry` twice.
  - the inner attempt logs it, and
  - the outer wrapper logs it again.

### What I changed

1. Serialized refresh behind the existing session mutex.
2. Collapsed the duplicate log line into the retry report.
3. Added a regression test: `auth::tests::concurrent_refresh_keeps_one_token`.

| Path | Before | After | Notes |
|:--|:-:|--:|:--|
| `refresh()` | racy | locked | serialized behind the session mutex so a late refresh can no longer clobber a fresh token |
| retry log | 2 lines | 1 line | **one** report per retry |

> The retry budget is unchanged. This only removes the race; if a refresh genuinely fails you still get the same error surface as before.

Before, the call site looked like this:

```rust
let token = refresh().await?;
session.store(token);
```

The reason this matters is harder to see than the fix. When two callers race, the storage layer is last-writer-wins, so whichever future completes second decides the credential the next request uses, and nothing in the transcript distinguishes "refreshed successfully" from "refreshed and immediately clobbered" - which is why the failure only showed up as a mysterious 401 after an idle period rather than as an error at refresh time, and why the fix has to be a lock rather than better error handling.

- [x] reproduce under a debug build
- [ ] soak test on the `nightly` channel

The change lives in `src/tui/` and `src/open_uri.rs`, with notes in docs and tests beside them.

See the [token store notes](https://example.test/docs/token-store) for the storage layout.
"#;

    // ── swarm card ───────────────────────────────────────────────────────

    /// Render the card and return its plain-text rows.
    fn swarm_rows(width: usize, live: bool, detail: bool) -> Vec<String> {
        let mut out = Vec::new();
        swarm_card("", width, live, detail, Duration::from_millis(0), &mut out);
        out.iter().map(line_to_plain).collect()
    }

    /// Seed the registry with a representative fan-out.
    fn seed_swarm(n: usize) {
        use crate::agent::swarm::{self, RunState};
        swarm::reset();
        let tasks = [
            ("explore", "map every call site of run_subagent"),
            ("general", "port the grid engine tests to the new API"),
            ("plan", "design the /swarm card layout"),
            ("explore", "find where images enter the chat body"),
            ("general", "run the failing local-model repro"),
            ("explore", "audit provider catalog for local entries"),
        ];
        for i in 0..n {
            let (kind, task) = tasks[i % tasks.len()];
            let id = swarm::begin(kind, task);
            for t in 0..(i + 2) {
                swarm::tool_start(id, ["grep", "read_file", "bash", "glob"][t % 4]);
                swarm::tool_end(id, t % 5 != 4);
            }
            match i % 3 {
                0 => {} // still running
                1 => swarm::finish(id, RunState::Done, 4200 * (i as u64 + 1)),
                _ => swarm::finish(id, RunState::Failed, 900),
            }
        }
    }

    /// Representative viewport matrix with semantic and width assertions.
    #[test]
    fn selected_action_stays_in_short_viewport() {
        for count in 1..20 {
            for page in 1..10 {
                for selected in 0..count {
                    let start = selection_window_start(count, selected, page);
                    assert!(selected >= start && selected < start + page);
                }
            }
        }
    }

    #[test]
    fn truncation_respects_terminal_cell_budget() {
        for text in ["hello", "🔑 中文 theme", "e\u{301}clair", "line\nbreak"] {
            for width in 0..24 {
                assert!(UnicodeWidthStr::width(truncate(text, width).as_str()) <= width);
            }
        }
    }

    #[test]
    fn question_picker_keeps_last_option_and_typed_caret_visible() {
        use ratatui::{backend::TestBackend, Terminal};
        for (width, height) in [(40, 12), (72, 24), (100, 40)] {
            let mut q = super::super::app::QuestionState {
                question: "Choose an approach or write your own answer".into(),
                header: "Approach".into(),
                options: (1..=8)
                    .map(|i| {
                        (
                            format!("Option {i}"),
                            "A longer description that wraps on compact terminals".into(),
                        )
                    })
                    .collect(),
                multi_select: true,
                picker: crate::tools::question_tool::QuestionPicker::new(8, true),
                scroll: 0,
                vis_rows: 1,
                typing: false,
                typed: Default::default(),
                last_step_at: std::time::Instant::now(),
                respond: None,
            };
            q.picker.cursor = 7;
            let mut terminal = Terminal::new(TestBackend::new(width, height)).unwrap();
            terminal
                .draw(|f| draw_question_state(f, &mut q, f.area(), 0))
                .unwrap();
            let text = |terminal: &Terminal<TestBackend>| {
                terminal
                    .backend()
                    .buffer()
                    .content
                    .iter()
                    .map(|c| c.symbol())
                    .collect::<String>()
            };
            assert!(text(&terminal).contains("Option 8"));
            q.typing = true;
            q.typed
                .insert("A long alternative with unicode 界 and editable text");
            q.typed.left();
            terminal
                .draw(|f| draw_question_state(f, &mut q, f.area(), 0))
                .unwrap();
            assert!(
                text(&terminal).contains('▏'),
                "typed caret clipped at {width}x{height}"
            );
        }
    }

    #[test]
    fn theme_rendered_rows_match_mouse_targets_with_and_without_preview() {
        use ratatui::{backend::TestBackend, Terminal};
        for (width, height) in [(80, 24), (100, 50), (40, 12)] {
            for preview in [0, 3] {
                let mut terminal = Terminal::new(TestBackend::new(width, height)).unwrap();
                let frame = picker_rect(
                    Rect::new(0, 0, width, height),
                    72,
                    theme::THEMES.len(),
                    1,
                    4,
                );
                if preview > 0 && modal_inner(frame).height < 10 {
                    continue;
                }
                let inner = theme_list_rect(modal_inner(frame), preview);
                let mut picker = super::super::app::ThemePicker {
                    filter: String::new(),
                    sel: theme::THEMES.len() - 1,
                    scroll: 0,
                    vis_page: 1,
                    original: "gold".into(),
                    onboarding: false,
                    hit: Default::default(),
                    last_step_at: std::time::Instant::now(),
                };
                terminal
                    .draw(|f| {
                        draw_theme_choices(
                            f,
                            &mut picker,
                            inner,
                            super::super::app::PickerHit {
                                frame,
                                ..Default::default()
                            },
                            "gold",
                            false,
                        )
                    })
                    .unwrap();
                assert!(picker.hit.rows.iter().any(|(i, _)| *i == picker.sel));
                for (idx, row) in &picker.hit.rows {
                    let text: String = (row.x..row.right())
                        .map(|x| terminal.backend().buffer()[(x, row.y)].symbol())
                        .collect();
                    assert!(
                        text.contains(&theme::THEMES[*idx].1.chars().take(8).collect::<String>()),
                        "wrong row for {idx}: {text}"
                    );
                    assert!(row.bottom() <= inner.bottom());
                }
                // The last choice reaches the bottom when the list is scrollable.
                if theme::THEMES.len() > picker.vis_page {
                    assert_eq!(picker.hit.rows.last().unwrap().1.bottom(), inner.bottom());
                }
            }
        }
    }

    #[test]
    fn picker_height_fits_content_and_uses_tall_terminals() {
        let area = Rect::new(0, 0, 100, 60);
        assert_eq!(picker_rect(area, 72, 3, 1, 2).height, 9);
        assert_eq!(picker_rect(area, 72, 100, 1, 2).height, 58);
        assert_eq!(picker_rect(area, 82, 3, 3, 0).height, 13);
    }

    #[test]
    fn modal_chrome_keeps_wide_title_clear_of_close_target() {
        use ratatui::{backend::TestBackend, Terminal};
        let mut terminal = Terminal::new(TestBackend::new(40, 10)).unwrap();
        terminal
            .draw(|f| {
                draw_modal_frame(
                    f,
                    Rect::new(1, 1, 38, 8),
                    0,
                    Color::Blue,
                    " 🔑 很长的标题 a long title that must clip ",
                    None,
                    " esc/✕ ",
                )
            })
            .unwrap();
        assert_eq!(terminal.backend().buffer()[(35, 1)].symbol(), "✕");
        assert_eq!(terminal.backend().buffer()[(38, 1)].symbol(), "╗");
    }

    #[test]
    fn swarm_preview() {
        let _g = crate::agent::swarm::test_lock();
        for (n, width) in [
            (1usize, 96usize),
            (3, 96),
            (5, 120),
            (8, 150),
            (4, 60),
            (5, 40),
            (5, 26),
            (5, 20),
        ] {
            seed_swarm(n);
            let rows = swarm_rows(width, true, false);
            assert!(!rows.is_empty(), "n={n} width={width} rendered nothing");
            assert!(
                rows.iter().any(|row| row.contains("swarm")),
                "n={n} width={width} lost the card identity: {rows:?}"
            );
            for row in rows {
                assert!(
                    UnicodeWidthStr::width(row.as_str()) <= width,
                    "n={n} width={width} overflowed: {row:?}"
                );
            }
        }
    }

    /// Dumps the Jev engine panel at several sizes to `$NUR_JEV_DUMP` for a
    /// visual pass. Needs an isolated NUR_HOME like the other previews.
    #[test]
    #[ignore]
    fn jev_slots_preview() {
        use crate::typesafe::residence::{Residence, Slot};
        use ratatui::{backend::TestBackend, Terminal};
        let home = std::env::var_os("NUR_HOME").expect("preview requires an isolated NUR_HOME");
        let dump = std::env::var_os("NUR_JEV_DUMP").expect("set NUR_JEV_DUMP to the dump dir");
        let cwd = std::path::PathBuf::from(home).join("jev-workspace");
        std::fs::create_dir_all(&cwd).unwrap();
        std::fs::create_dir_all(&dump).unwrap();
        let cfg = crate::config::Config {
            native_memory: false,
            theme: Some("gold".into()),
            ..Default::default()
        };
        let session = crate::agent::Session::new_for_provider(
            "e2e-model",
            "vllm",
            &cwd.display().to_string(),
        );
        let usage =
            crate::usage::UsageTracker::new(session.id.clone(), "e2e-model".into(), cwd.clone());
        let client =
            crate::api::ApiClient::for_provider("http://127.0.0.1:1/v1", "", "vllm").unwrap();
        let mode = crate::agent::SharedMode::new(crate::agent::PermissionMode::Manual);
        let mut app = super::super::app::new_app(client, cfg, cwd, mode, session, usage);
        let mut modal = super::super::app::LoginModal::new("vllm".into());
        modal.manage_auth = true;
        modal.stage = super::super::app::LoginStage::JevSlots;
        modal.jev_sel = 2;
        modal.jev_slots = vec![
            Slot {
                id: "typesafe".into(),
                name: "TypeSafe hosted".into(),
                detail: "jev-latest · api.typesafe.ai".into(),
                residence: Residence::Store("typesafe".into()),
                in_use: false,
                shared_with: None,
            },
            Slot {
                id: "bridge".into(),
                name: "Local bridge".into(),
                detail: "verdict · answering · no key".into(),
                residence: Residence::Loopback("http://127.0.0.1:8788/v1/systemone".into()),
                in_use: true,
                shared_with: None,
            },
            Slot {
                id: "jev:subq-snap".into(),
                name: "SubQ Snap".into(),
                detail: "subq-snap-preview · api.subq.ai".into(),
                residence: Residence::Env("SUBQ_API_KEY".into()),
                in_use: false,
                shared_with: None,
            },
            Slot {
                id: "openrouter".into(),
                name: "OpenRouter Decisions".into(),
                detail: "mercury-decide · openrouter.ai".into(),
                residence: Residence::Absent,
                in_use: false,
                shared_with: Some("OpenRouter chat"),
            },
        ];
        app.login = Some(modal);
        for (width, height, error) in [
            (110u16, 36u16, None),
            (80, 24, None),
            (56, 14, None),
            (
                56,
                14,
                Some("this engine is keyed by env SUBQ_API_KEY only"),
            ),
        ] {
            app.login.as_mut().unwrap().error = error.map(str::to_string);
            let mut terminal = Terminal::new(TestBackend::new(width, height)).unwrap();
            terminal.draw(|frame| draw(frame, &mut app)).unwrap();
            let buffer = terminal.backend().buffer();
            let mut text = String::new();
            for y in 0..height {
                for x in 0..width {
                    text.push_str(buffer[(x, y)].symbol());
                }
                text.push('\n');
            }
            let suffix = if error.is_some() { "-error" } else { "" };
            let path = std::path::PathBuf::from(&dump)
                .join(format!("jev-slots-{width}x{height}{suffix}.txt"));
            std::fs::write(&path, &text).unwrap();
            let login = app.login.as_ref().unwrap();
            // Every removable slot got a clickable ✕; env/loopback/absent did not.
            assert_eq!(login.jev_buttons.len(), 1, "{width}x{height}");
            let (index, rect) = login.jev_buttons[0];
            assert_eq!(index, 0);
            // The hit rect must sit on the drawn glyph, or clicking `[` selects
            // the row and clicking past `]` deletes.
            assert_eq!(buffer[(rect.x, rect.y)].symbol(), "[", "{width}x{height}");
            assert_eq!(
                buffer[(rect.x + 2, rect.y)].symbol(),
                "]",
                "{width}x{height}"
            );
            let row = login.hit.rows.iter().find(|(i, _)| *i == 0).unwrap().1;
            assert!(row.right() <= rect.x, "row hit must stop before the button");
            if let Some(error) = error {
                assert!(
                    text.contains(error),
                    "the error row must stay inside the compact modal:\n{text}"
                );
            }
        }
    }

    /// Dumps the secret modal and the resume card to `$NUR_SECRET_DUMP` for a
    /// visual pass, and checks their click targets sit on what they name.
    /// Needs an isolated NUR_HOME like the other previews.
    #[test]
    #[ignore]
    fn secret_and_resume_preview() {
        use super::super::app::{SecretField, SecretHit, SecretModal, SecretOrigin};
        use crate::agent::resume::{Plan, Stop};
        use ratatui::{backend::TestBackend, Terminal};
        let home = std::env::var_os("NUR_HOME").expect("preview requires an isolated NUR_HOME");
        let dump =
            std::env::var_os("NUR_SECRET_DUMP").expect("set NUR_SECRET_DUMP to the dump dir");
        let cwd = std::path::PathBuf::from(home).join("secret-workspace");
        std::fs::create_dir_all(&cwd).unwrap();
        std::fs::create_dir_all(&dump).unwrap();
        let cfg = crate::config::Config {
            native_memory: false,
            theme: Some("gold".into()),
            ..Default::default()
        };
        let session = crate::agent::Session::new_for_provider(
            "e2e-model",
            "vllm",
            &cwd.display().to_string(),
        );
        let usage =
            crate::usage::UsageTracker::new(session.id.clone(), "e2e-model".into(), cwd.clone());
        let client =
            crate::api::ApiClient::for_provider("http://127.0.0.1:1/v1", "", "vllm").unwrap();
        let mode = crate::agent::SharedMode::new(crate::agent::PermissionMode::Manual);
        let mut app = super::super::app::new_app(client, cfg, cwd, mode, session, usage);
        let screen = |app: &mut App, width: u16, height: u16| {
            let mut terminal = Terminal::new(TestBackend::new(width, height)).unwrap();
            terminal.draw(|frame| draw(frame, app)).unwrap();
            let buffer = terminal.backend().buffer().clone();
            let mut text = String::new();
            for y in 0..height {
                for x in 0..width {
                    text.push_str(buffer[(x, y)].symbol());
                }
                text.push('\n');
            }
            (buffer, text)
        };
        let now = crate::agent::resume::now_secs();
        let plan = |stop, wait: u64, known_reset| Plan {
            stop,
            at: now + wait,
            known_reset,
            attempt: 1,
            reason:
                "API error (429): You've hit your usage limit. Try again in 2 hours 13 minutes."
                    .into(),
        };
        app.cells
            .push(Cell::User("keep going on the migration".into()));
        app.cells.push(Cell::Resume {
            plan: plan(Stop::Limit, 7980, true),
            armed: false,
            settled: Some("continued at 15:42".into()),
        });
        app.cells.push(Cell::Resume {
            plan: plan(Stop::Transient, 120, false),
            armed: false,
            settled: None,
        });
        app.cells.push(Cell::Resume {
            plan: plan(Stop::Limit, 7980, true),
            armed: true,
            settled: None,
        });
        app.transcript_revision += 1;
        for (width, height) in [(100u16, 30u16), (60, 24)] {
            let (buffer, text) = screen(&mut app, width, height);
            std::fs::write(
                std::path::PathBuf::from(&dump).join(format!("resume-{width}x{height}.txt")),
                &text,
            )
            .unwrap();
            assert!(text.contains("auto-continue on"), "{text}");
            assert!(text.contains("continue now"), "{text}");
            // Each chip's hitbox covers its own label on screen.
            let left = app.transcript_body.x;
            let top = app.transcript_body.y;
            let mut chips = 0;
            for (row, actions) in app.hit_queue_actions.iter().enumerate() {
                for (_, lo, hi, action) in actions {
                    let Some(y) = (row as u16)
                        .checked_sub(app.transcript_top as u16)
                        .map(|r| r + top)
                    else {
                        continue;
                    };
                    if y >= height {
                        continue;
                    }
                    let label: String = (*lo..*hi)
                        .map(|x| buffer[(left + x as u16, y)].symbol().to_string())
                        .collect();
                    let want = if *action == super::super::app::resume::ACTION_NOW {
                        "continue now"
                    } else {
                        "auto-continue"
                    };
                    assert!(label.starts_with(want), "{width}x{height}: {label:?}");
                    chips += 1;
                }
            }
            assert!(chips >= 4, "{width}x{height}: {chips} chips\n{text}");
        }

        for (width, height, origin, error) in [
            (100u16, 30u16, "pasted", None),
            (64, 20, "command", None),
            (
                46,
                16,
                "request",
                Some("a secret needs at least 6 characters"),
            ),
        ] {
            let origin = match origin {
                "pasted" => SecretOrigin::Pasted {
                    prompt: "use ghp_x to push".into(),
                    range: 4..9,
                    kind: "GitHub token",
                },
                "command" => SecretOrigin::Command,
                _ => SecretOrigin::Request {
                    purpose: "push the release branch to GitHub".into(),
                    respond: None,
                },
            };
            app.secret = Some(SecretModal {
                name: "GITHUB_TOKEN".into(),
                value: "ghp_aB3dE5fG7hJ9kL1mN3pQ5rS7tU9vW1xY3zA5".into(),
                field: SecretField::Name,
                origin,
                error: error.map(str::to_string),
                hit: SecretHit::default(),
            });
            let (buffer, text) = screen(&mut app, width, height);
            std::fs::write(
                std::path::PathBuf::from(&dump).join(format!("secret-{width}x{height}.txt")),
                &text,
            )
            .unwrap();
            assert!(
                !text.contains("aB3dE5"),
                "the value is never drawn:\n{text}"
            );
            let hit = app.secret.as_ref().unwrap().hit.clone();
            let at = |r: Rect| buffer[(r.x + 2, r.y)].symbol().to_string();
            assert_eq!(at(hit.name_row), "n", "{width}x{height}:\n{text}");
            assert_eq!(at(hit.value_row), "v", "{width}x{height}:\n{text}");
            assert_eq!(
                buffer[(hit.close.x + 1, hit.close.y)].symbol(),
                "✕",
                "{text}"
            );
            if let Some(error) = error {
                assert!(text.contains(error), "{text}");
            }
        }
    }

    #[test]
    fn swarm_card_is_empty_but_helpful_with_no_subagents() {
        let _g = crate::agent::swarm::test_lock();
        crate::agent::swarm::reset();
        let rows = swarm_rows(100, true, false);
        assert!(rows[1].contains("swarm"));
        assert!(
            rows.iter().any(|r| r.contains("no subagents yet")),
            "empty state must explain itself: {rows:?}"
        );
    }

    #[test]
    fn swarm_panes_tile_to_the_full_card_width() {
        let _g = crate::agent::swarm::test_lock();
        for n in 1..=6 {
            seed_swarm(n);
            for width in [60usize, 97, 140] {
                let rows = swarm_rows(width, true, false);
                // Grid rows are the ones drawn by the canvas: every one of them
                // is exactly `width` columns, which is what keeps borders aligned.
                let grid_rows: Vec<&String> = rows
                    .iter()
                    .filter(|r| r.starts_with('╭') || r.starts_with('│') || r.starts_with('╰'))
                    .collect();
                assert!(!grid_rows.is_empty(), "n={n} w={width} drew no panes");
                for row in grid_rows {
                    assert_eq!(
                        UnicodeWidthStr::width(row.as_str()),
                        width,
                        "n={n} w={width} row {row:?} must fill the card"
                    );
                }
            }
        }
    }

    #[test]
    fn swarm_rollup_counts_every_state() {
        let _g = crate::agent::swarm::test_lock();
        seed_swarm(6);
        let rows = swarm_rows(120, true, false);
        let header = &rows[1];
        assert!(header.contains("2 running"), "header: {header}");
        assert!(header.contains("2 done"), "header: {header}");
        assert!(header.contains("2 ended early"), "header: {header}");
        assert!(header.contains("tok"), "header: {header}");
    }

    #[test]
    fn swarm_shows_running_agents_first_and_flags_overflow() {
        let _g = crate::agent::swarm::test_lock();
        seed_swarm(12);
        let rows = swarm_rows(160, true, false);
        let body = rows.join("\n");
        assert!(
            body.contains("+4 more"),
            "overflow must be disclosed:\n{body}"
        );
        // Every still-running agent survives the truncation to MAX_PANES.
        let running = crate::agent::swarm::running_count();
        // Panes sit side by side on shared rows, so count glyphs, not rows.
        let live_panes: usize = rows
            .iter()
            .map(|r| {
                theme::SPINNER
                    .iter()
                    .map(|frame| r.matches(frame).count())
                    .sum::<usize>()
            })
            .sum();
        assert!(
            live_panes >= running,
            "expected ≥{running} live panes, found {live_panes}"
        );
    }

    #[test]
    fn swarm_detail_mode_adds_the_activity_row() {
        let _g = crate::agent::swarm::test_lock();
        seed_swarm(1);
        let plain = swarm_rows(90, true, false);
        let detailed = swarm_rows(90, true, true);
        assert_eq!(
            detailed.len(),
            plain.len() + 1,
            "detail adds exactly one row per grid row"
        );
        assert!(
            detailed.iter().any(|r| r.contains("read_file"))
                && detailed.iter().filter(|r| r.contains("read_file")).count()
                    > plain.iter().filter(|r| r.contains("read_file")).count(),
            "detail surfaces the status line as well as the tool"
        );
    }

    /// Resizing must never produce a row wider than the viewport — that is what
    /// wraps a card into visual garbage — and must never panic, at any width
    /// the TUI will hand us (`draw` already refuses terminals under 20 cols).
    #[test]
    fn swarm_card_fits_every_width_from_tiny_to_wide() {
        let _g = crate::agent::swarm::test_lock();
        for agents in [1usize, 3, 7, 12] {
            seed_swarm(agents);
            for width in 4..=200usize {
                for detail in [false, true] {
                    let rows = swarm_rows(width, true, detail);
                    assert!(!rows.is_empty(), "agents={agents} w={width} drew nothing");
                    for row in &rows {
                        assert!(
                            UnicodeWidthStr::width(row.as_str()) <= width,
                            "agents={agents} w={width} detail={detail} overflowed: {row:?}"
                        );
                    }
                }
            }
        }
    }

    #[test]
    fn narrow_terminals_drop_the_frames_for_a_compact_list() {
        let _g = crate::agent::swarm::test_lock();
        seed_swarm(4);
        let rows = swarm_rows(COMPACT_BELOW - 1, true, false);
        assert!(
            !rows.iter().any(|r| r.contains('╭')),
            "no frames below the compact threshold: {rows:?}"
        );
        // One row per agent, still showing state + id.
        assert!(rows.iter().filter(|r| r.contains('⚒')).count() >= 1);

        // One column wider and the framed grid comes back.
        seed_swarm(4);
        let framed = swarm_rows(COMPACT_BELOW, true, false);
        assert!(framed.iter().any(|r| r.starts_with('╭')));
    }

    #[test]
    fn a_narrow_window_shows_fewer_panes_rather_than_a_tall_stack() {
        let _g = crate::agent::swarm::test_lock();
        seed_swarm(12);
        let narrow = swarm_rows(30, true, false);
        let wide = swarm_rows(180, true, false);
        assert!(
            narrow.len() <= wide.len(),
            "narrow card ({} rows) must not be taller than the wide one ({} rows)",
            narrow.len(),
            wide.len()
        );
        let framed_rows = narrow.iter().filter(|r| r.starts_with('╭')).count();
        assert!(
            framed_rows * PANE_H as usize <= MAX_CARD_ROWS,
            "the grid must respect its height budget"
        );
        assert!(
            narrow.iter().any(|r| r.contains("more")),
            "the panes it dropped must be disclosed: {narrow:?}"
        );
    }

    #[test]
    fn frozen_swarm_card_says_how_to_resume() {
        let _g = crate::agent::swarm::test_lock();
        seed_swarm(2);
        let rows = swarm_rows(100, false, false);
        assert!(rows[1].contains("swarm") && !rows[1].contains("live"));
        assert!(rows.last().unwrap().contains("/swarm to resume"));
    }

    #[test]
    fn strip_tool_error_prefix_cleans_double_prefix() {
        assert_eq!(
            strip_tool_error_prefix("error: tool error: old_string not found in file"),
            "old_string not found in file"
        );
        assert_eq!(
            strip_tool_error_prefix("tool error: path missing"),
            "path missing"
        );
        assert_eq!(strip_tool_error_prefix("plain"), "plain");
    }

    #[test]
    fn transcript_edit_diff_edit_file_includes_path_and_hunk() {
        let args = r#"{"path":"a.rs","old_string":"foo","new_string":"bar"}"#;
        let lines = transcript_edit_diff("edit_file", args);
        assert!(lines.iter().any(|l| l.contains("path a.rs")));
        assert!(lines.iter().any(|l| l.starts_with("-foo") || l == "-foo"));
        assert!(lines.iter().any(|l| l.starts_with("+bar") || l == "+bar"));
    }

    #[test]
    fn diff_kinds_and_counts() {
        let diff = vec![
            "path src/x.rs".to_string(),
            "@@ -3 +4 @@".to_string(),
            "-old line".to_string(),
            "+new line".to_string(),
            "+another".to_string(),
            " context".to_string(),
        ];
        assert_eq!(diff_counts(&diff), (2, 1));
        assert!(matches!(diff_kind("+add"), DiffKind::Add));
        assert!(matches!(diff_kind("-del"), DiffKind::Del));
        // Unified-diff file markers are NOT add/del rows.
        assert!(matches!(
            diff_kind("+++ b/x"),
            DiffKind::Meta | DiffKind::Context
        ));
        assert!(matches!(
            diff_kind("--- a/x"),
            DiffKind::Meta | DiffKind::Context
        ));
        assert!(matches!(diff_kind("@@ -1 +1 @@"), DiffKind::Meta));
    }

    #[test]
    fn edit_tools_are_diffed() {
        for t in ["write_file", "edit_file", "multi_edit", "apply_patch"] {
            assert!(is_edit_tool(t), "{t} should render a diff");
        }
        for t in ["bash", "read_file", "grep", "web_fetch"] {
            assert!(!is_edit_tool(t));
        }
    }

    #[test]
    fn diff_band_fills_to_width() {
        // Added/removed bands must be exactly `width` cols so the bg fills the row.
        let add = diff_line("+hello", 2, 40);
        let del = diff_line("-bye", 2, 40);
        let wsum = |l: &Line| -> usize { l.spans.iter().map(|s| s.content.width()).sum() };
        assert_eq!(wsum(&add), 40);
        assert_eq!(wsum(&del), 40);
    }

    #[test]
    fn modal_rects_stay_inside_small_terminal_after_resize() {
        let area = Rect::new(0, 0, 38, 10);
        let rect = fit_modal_rect(area, 82, 40, 54, 8);
        assert!(rect.right() <= area.right());
        assert!(rect.bottom() <= area.bottom());
        assert_eq!(rect.width, 36);
        assert_eq!(rect.height, 8);

        let tiny = Rect::new(0, 0, 18, 5);
        let rect = fit_modal_rect(tiny, 82, 40, 54, 8);
        assert!(rect.right() <= tiny.right());
        assert!(rect.bottom() <= tiny.bottom());
        assert_eq!(rect.width, 16);
        assert_eq!(rect.height, 3);
    }

    /// Appending a cell used to clear the whole wrap cache, so every tool card,
    /// thought, and note re-wrapped the entire transcript - a hitch that grew
    /// with session length. Only a width change may invalidate everything.
    #[test]
    fn appending_a_cell_keeps_the_rest_of_the_wrap_cache() {
        let mut width = 0u16;
        let mut keys: Vec<u64> = Vec::new();
        let mut parts: Vec<Vec<Line<'static>>> = Vec::new();

        fit_wrap_cache(&mut width, &mut keys, &mut parts, 100, 3);
        // Pretend all three wrapped.
        for (i, k) in keys.iter_mut().enumerate() {
            *k = 1000 + i as u64;
        }
        for p in parts.iter_mut() {
            *p = vec![Line::from("cached")];
        }

        // A new cell arrives: the existing three must survive untouched.
        fit_wrap_cache(&mut width, &mut keys, &mut parts, 100, 4);
        assert_eq!(keys.len(), 4);
        assert_eq!(&keys[..3], &[1000, 1001, 1002]);
        assert!(parts[..3].iter().all(|p| p.len() == 1), "cached rows kept");
        assert_eq!(keys[3], 0, "the new cell starts uncached");
        assert!(parts[3].is_empty());

        // Truncation (revert/fork) keeps the surviving prefix.
        fit_wrap_cache(&mut width, &mut keys, &mut parts, 100, 2);
        assert_eq!(&keys[..], &[1000, 1001]);

        // A width change is the one thing that does invalidate everything.
        fit_wrap_cache(&mut width, &mut keys, &mut parts, 80, 2);
        assert_eq!(&keys[..], &[0, 0]);
        assert!(parts.iter().all(|p| p.is_empty()));
        assert_eq!(width, 80);
    }

    /// The prompt context menu used to emit one row rect per action regardless
    /// of the space available. `render_widget` does not clip, so opening the
    /// menu and shrinking the terminal to <= 6 rows panicked inside `Paragraph`.
    #[test]
    fn ctx_menu_rows_never_escape_the_frame() {
        // `draw` refuses to render below 20x5, so that is the floor that has to
        // hold; the height sweep starts at 0 because that is where it crashed.
        for h in 0..=40u16 {
            for w in [20u16, 24, 40, 120] {
                let area = Rect::new(0, 0, w, h);
                let frame = fit_modal_rect(
                    area,
                    46,
                    12,
                    34,
                    crate::tui::app::CTX_ACTIONS.len() as u16 + 4,
                );
                for r in ctx_menu_row_rects(frame) {
                    assert!(
                        r.bottom() <= area.bottom() && r.right() <= area.right(),
                        "{w}x{h}: row {r:?} escapes {area:?}"
                    );
                }
            }
        }
        // Roomy terminal still draws every action.
        let area = Rect::new(0, 0, 100, 30);
        let frame = fit_modal_rect(
            area,
            46,
            12,
            34,
            crate::tui::app::CTX_ACTIONS.len() as u16 + 4,
        );
        assert_eq!(
            ctx_menu_row_rects(frame).len(),
            crate::tui::app::CTX_ACTIONS.len()
        );
    }

    #[test]
    fn frozen_peek_rect_is_constrained_after_resize() {
        let area = Rect::new(0, 0, 32, 8);
        let rect = constrain_rect(area, Rect::new(20, 10, 80, 28));
        assert!(rect.right() <= area.right());
        assert!(rect.bottom() <= area.bottom());
        assert_eq!(rect.width, 30);
        assert_eq!(rect.height, 6);
    }

    // Transcript shape: [banner, PROMPT_A, work…, PROMPT_B, work…]
    //   idx: 0 banner | 1,2 prompt A head | 3,4,5 A's work | 6,7 prompt B head | 8,9 B's work
    fn fixture() -> (Vec<Option<usize>>, Vec<bool>) {
        let owner = vec![
            None,
            Some(0),
            Some(0),
            Some(0),
            Some(0),
            Some(0),
            Some(1),
            Some(1),
            Some(1),
            Some(1),
        ];
        let head = vec![
            false, true, true, false, false, false, true, true, false, false,
        ];
        (owner, head)
    }

    #[test]
    fn pins_the_prompt_once_it_scrolls_off() {
        let (owner, head) = fixture();
        // Viewport shows only A's work (3..6) — A's prompt is above, so pin it.
        assert_eq!(sticky_owner(&owner, &head, 3, 6), Some(0));
        // Viewport shows only B's work — pin B.
        assert_eq!(sticky_owner(&owner, &head, 8, 10), Some(1));
    }

    #[test]
    fn no_header_when_the_prompt_is_already_on_screen() {
        let (owner, head) = fixture();
        // Viewport starts at A's prompt: you can see it, so don't duplicate it.
        assert_eq!(sticky_owner(&owner, &head, 1, 6), None);
        assert_eq!(sticky_owner(&owner, &head, 6, 10), None);
    }

    #[test]
    fn no_header_above_the_first_prompt() {
        let (owner, head) = fixture();
        // Banner region belongs to no prompt.
        assert_eq!(sticky_owner(&owner, &head, 0, 4), None);
    }

    #[test]
    fn header_follows_the_top_line_not_the_newest_prompt() {
        let (owner, head) = fixture();
        // Scrolled back into A's work while B exists below: header must say A.
        assert_eq!(sticky_owner(&owner, &head, 4, 9), Some(0));
    }
}

#[cfg(test)]
mod sidegraph_canvas_tests {
    use super::*;
    use crate::tui::app::{SgNode, SgState, SideGraphModel};
    use std::time::{Duration, Instant};

    fn demo_model() -> SideGraphModel {
        let now = Instant::now();
        SideGraphModel {
            query: "make the sidegraph descriptive and pannable".into(),
            running: true,
            turn_started: now,
            nodes: vec![
                SgNode::Thinking {
                    excerpt: "planning the canvas rewrite across ui.rs".into(),
                    live: false,
                    started: now,
                    duration: Some(Duration::from_secs(12)),
                    cell_idx: 0,
                },
                SgNode::Tool {
                    name: "read".into(),
                    args_formatted: vec!["path: \"src/tui/ui.rs\"".into()],
                    result_formatted: Some(vec![
                        "✓ return {".into(),
                        "  lines: 4210".into(),
                        "}".into(),
                    ]),
                    state: SgState::Ok,
                    started: now,
                    duration: Some(Duration::from_millis(300)),
                    agent: false,
                    cell_idx: 1,
                },
                SgNode::Answering {
                    text_excerpt: "the canvas now paints into a character grid".into(),
                    cell_idx: 2,
                },
                SgNode::Steer {
                    text: "also centre the boxes".into(),
                    cell_idx: 3,
                },
                SgNode::Done {
                    duration: Duration::from_secs(41),
                    interrupted: false,
                    cell_idx: 4,
                },
            ],
            nodes_fp: 0,
        }
    }

    /// Every row of a node box must be exactly SG_NODE_W wide. This is the
    /// invariant the previous string-concatenated renderer violated on every
    /// node that had a duration.
    #[test]
    fn box_rows_are_all_equal_width() {
        let mut n = SgLay::new(
            "✓",
            theme::SUCCESS(),
            "read",
            "0.3s",
            theme::SUCCESS(),
            vec![("path: src/tui/ui.rs".into(), theme::NUR_GOLD_SKY())],
        );
        n.x = 0;
        n.y = 0;
        let mut c = SgCanvas::new(SG_NODE_W + 4, n.h + 2);
        sg_draw_box(&mut c, &n);
        let rows: Vec<String> = c
            .to_lines()
            .iter()
            .map(|l| {
                l.spans
                    .iter()
                    .map(|s| s.content.as_ref())
                    .collect::<String>()
            })
            .filter(|r: &String| !r.trim().is_empty())
            .collect();
        assert_eq!(rows.len(), n.h, "box drew the wrong number of rows");
        for (i, r) in rows.iter().enumerate() {
            assert_eq!(
                UnicodeWidthStr::width(r.as_str()),
                SG_NODE_W,
                "row {i} is {:?} — width drift",
                r
            );
        }
        assert!(rows[0].starts_with('┌') && rows[0].ends_with('┐'));
        assert!(rows[n.h - 1].starts_with('└') && rows[n.h - 1].ends_with('┘'));
        assert!(
            rows[n.h - 1].contains("0.3s"),
            "duration lost from bottom border"
        );
    }

    /// Wide glyphs must not inflate emitted line width via leftover spaces in
    /// continuation columns (that used to tear box borders when panning).
    #[test]
    fn sg_canvas_wide_glyphs_do_not_inflate_width() {
        let mut c = SgCanvas::new(8, 1);
        c.text(0, 0, "中文", theme::style_canvas());
        let line = &c.to_lines()[0];
        let plain: String = line.spans.iter().map(|s| s.content.as_ref()).collect();
        assert_eq!(plain, "中文");
        assert_eq!(UnicodeWidthStr::width(plain.as_str()), 4);
        // Continuation cells stay blank markers, not spaces that would render.
        assert_eq!(c.px[1].ch, '\0');
        assert_eq!(c.px[3].ch, '\0');
    }

    /// Text must wrap inside the box, never spill past it.
    #[test]
    fn long_text_wraps_instead_of_overflowing() {
        let n = SgLay::new(
            "◇",
            theme::VIOLET(),
            "reasoning",
            "",
            theme::VIOLET(),
            vec![(
                "a very long reasoning excerpt that must wrap across several lines inside the node"
                    .into(),
                theme::MUTED(),
            )],
        );
        assert!(n.details.len() > 1, "text did not wrap");
        for (d, _) in &n.details {
            assert!(
                UnicodeWidthStr::width(d.as_str()) <= SG_TEXT_W,
                "line {d:?} exceeds text width"
            );
        }
    }

    #[test]
    fn forest_many_trees_per_category() {
        let mut m = demo_model();
        let now = std::time::Instant::now();
        m.nodes.push(SgNode::Tool {
            name: "bash".into(),
            args_formatted: vec!["cmd: cargo test".into()],
            result_formatted: Some(vec!["✓ return".into()]),
            state: SgState::Ok,
            started: now,
            duration: Some(Duration::from_millis(120)),
            agent: false,
            cell_idx: 10,
        });
        m.nodes.push(SgNode::Tool {
            name: "edit_file".into(),
            args_formatted: vec!["path: src/main.rs".into()],
            result_formatted: Some(vec!["✓".into()]),
            state: SgState::Ok,
            started: now,
            duration: Some(Duration::from_millis(80)),
            agent: false,
            cell_idx: 11,
        });
        m.nodes.push(SgNode::Tool {
            name: "grep".into(),
            args_formatted: vec!["pattern: TODO".into()],
            result_formatted: Some(vec!["✓".into()]),
            state: SgState::Ok,
            started: now,
            duration: Some(Duration::from_millis(50)),
            agent: false,
            cell_idx: 12,
        });
        m.nodes.push(SgNode::Tool {
            name: "agent".into(),
            args_formatted: vec!["task: explore".into()],
            result_formatted: None,
            state: SgState::Running,
            started: now,
            duration: None,
            agent: true,
            cell_idx: 13,
        });
        let mut forest = sg_build_forest(&m, &[], Duration::from_millis(0), true);
        assert!(
            forest.tool_tracks.len() >= 3,
            "should have many tool tracks, got {}",
            forest.tool_tracks.len()
        );
        assert!(!forest.main.is_empty());
        assert!(
            !forest.live.is_empty(),
            "live track should have running tool"
        );
        let canvas = sg_paint_forest(&mut forest, 40);
        let widest = canvas
            .to_lines()
            .iter()
            .map(|l| l.width())
            .max()
            .unwrap_or(0);
        assert!(
            widest > 40,
            "forest canvas {} should exceed panel 40 to make panning useful",
            widest
        );
    }

    /// Each tool track reads as its category: the arrowhead under the rail and
    /// the links between the track's own nodes carry the category colour,
    /// while the central spine's links stay faint.
    #[test]
    fn tool_tracks_carry_their_category_colour() {
        let mut m = demo_model();
        let now = std::time::Instant::now();
        let tool = |name: &str, cell_idx: usize| SgNode::Tool {
            name: name.into(),
            args_formatted: vec!["arg".into()],
            result_formatted: Some(vec!["✓".into()]),
            state: SgState::Ok,
            started: now,
            duration: Some(Duration::from_millis(10)),
            agent: false,
            cell_idx,
        };
        m.nodes.push(tool("grep", 20));
        m.nodes.push(tool("grep", 21));
        m.nodes.push(tool("edit_file", 22));
        let mut forest = sg_build_forest(&m, &[], Duration::from_millis(0), false);
        let canvas = sg_paint_forest(&mut forest, 40);
        let at = |x: usize, y: usize| canvas.px[y * canvas.w + x];
        let rail_y = forest.root.y + forest.root.h;
        for track in &forest.tool_tracks {
            let hue = sg_cat_hue(track.cat);
            let tc = track.nodes[0].center();
            let head = at(tc, rail_y + 1);
            assert_eq!((head.ch, head.style.fg), ('▼', Some(hue)), "{}", track.name);
            for pair in track.nodes.windows(2) {
                let link = at(tc, pair[1].y - 1);
                assert_eq!((link.ch, link.style.fg), ('▼', Some(hue)), "{}", track.name);
            }
        }
        let grep = forest
            .tool_tracks
            .iter()
            .find(|t| t.name == "grep")
            .unwrap();
        assert_eq!(grep.nodes.len(), 2, "both greps share one track");
        let spine = &forest.main;
        if spine.len() >= 2 {
            let link = at(spine[0].center(), spine[1].y - 1);
            assert_eq!(link.style, theme::style_faint(), "the spine stays faint");
        }
    }

    /// M2 regression: the fan-out rail must connect the root ┬ to the central
    /// track center even when a fan-out node makes the central column wider than
    /// one box. Before the fix, `cx_root` fell left of the rail span and the
    /// root connector drew into blank space.
    #[test]
    fn root_connector_aligns_with_central_track_center() {
        let mut m = demo_model();
        m.nodes.truncate(1); // just reasoning under root
                             // Give the root's child track a fan-out so central_w > SG_NODE_W.
        let now = std::time::Instant::now();
        m.nodes.push(SgNode::Tool {
            name: "agent".into(),
            args_formatted: vec!["task: explore".into()],
            result_formatted: None,
            state: SgState::Running,
            started: now,
            duration: None,
            agent: true,
            cell_idx: 5,
        });
        let runs = vec![
            mk_run(1, "explore", "map the module"),
            mk_run(2, "explore", "trace the path"),
        ];
        let mut forest = sg_build_forest(&m, &runs, Duration::from_millis(0), true);
        // root center must equal the central track center after paint.
        let _canvas = sg_paint_forest(&mut forest, 40);
        let root_c = forest.root.center();
        // The first main-track node should share the root's center X.
        let first_main_c = forest.main.first().map(|n| n.center());
        if let Some(fc) = first_main_c {
            assert_eq!(root_c, fc, "root and central column must share center X");
        }
    }

    /// Zoom-out compacts every node to a single content row so the whole graph
    /// shrinks vertically without touching the model.
    #[test]
    fn zoom_out_compacts_node_height() {
        let m = demo_model();
        let mut full = sg_build_forest(&m, &[], Duration::from_millis(0), true);
        let full_canvas = sg_paint_forest_zoom(&mut full, 40, 0);
        let full_h = full_canvas.to_lines().len();

        let mut compact = sg_build_forest(&m, &[], Duration::from_millis(0), true);
        let compact_canvas = sg_paint_forest_zoom(&mut compact, 40, 1);
        let compact_h = compact_canvas.to_lines().len();

        assert!(
            compact_h < full_h,
            "zoom 1 ({compact_h}) should be shorter than zoom 0 ({full_h})"
        );
    }

    /// The render cache fingerprint must be stable across identical inputs and
    /// change when a node's state changes — otherwise the cache never refreshes.
    #[test]
    fn fingerprint_stable_and_sensitive() {
        use std::hash::{Hash, Hasher};
        // Mirror build_sidegraph_model's nodes_fp computation so the test
        // exercises the real per-frame path (which folds in the precomputed fp).
        fn recompute_fp(m: &mut SideGraphModel) {
            let mut h = std::collections::hash_map::DefaultHasher::new();
            m.query.len().hash(&mut h);
            m.nodes.len().hash(&mut h);
            for n in &m.nodes {
                crate::tui::app::sg_node_fingerprint(n, &mut h);
            }
            m.nodes_fp = h.finish();
        }

        let mut m = demo_model();
        recompute_fp(&mut m);
        let a = sidegraph_fingerprint(&m, &[], 0);
        let b = sidegraph_fingerprint(&m, &[], 0);
        assert_eq!(a, b, "same inputs must fingerprint identically");
        // A different spinner phase must still change the fp when passed.
        let c = sidegraph_fingerprint(&m, &[], 3);
        assert_ne!(a, c, "spinner phase must affect the fingerprint");
        // A new node changes the precomputed nodes_fp → changes the frame fp.
        let mut m2 = m.clone();
        m2.nodes.push(SgNode::Answering {
            text_excerpt: "writing".into(),
            cell_idx: 99,
        });
        recompute_fp(&mut m2);
        let d = sidegraph_fingerprint(&m2, &[], 0);
        assert_ne!(a, d, "adding a node must change the fingerprint");
    }

    /// Kid boxes in a fan-out expose their swarm run id for click-to-peek, and
    /// node boxes expose their cell index — collected without overlap.
    #[test]
    fn hit_collection_maps_kids_to_run_ids() {
        let mut m = demo_model();
        m.nodes.truncate(1);
        let now = std::time::Instant::now();
        m.nodes.push(SgNode::Tool {
            name: "agent".into(),
            args_formatted: vec!["task: explore".into()],
            result_formatted: None,
            state: SgState::Running,
            started: now,
            duration: None,
            agent: true,
            cell_idx: 9,
        });
        let runs = vec![mk_run(7, "explore", "scan"), mk_run(8, "general", "build")];
        let mut forest = sg_build_forest(&m, &runs, Duration::from_millis(0), true);
        let _ = sg_paint_forest(&mut forest, 40);
        let mut hits = Vec::new();
        let mut swarm_hits = Vec::new();
        collect_sidegraph_hits(&forest, 0, &mut hits, &mut swarm_hits);
        let run_ids: Vec<u64> = swarm_hits.iter().map(|h| h.run_id).collect();
        assert!(run_ids.contains(&7), "kid #7 should be a swarm hit");
        assert!(run_ids.contains(&8), "kid #8 should be a swarm hit");
        assert!(
            hits.iter().any(|h| h.cell_idx == 9),
            "agent tool box should be a cell hit"
        );
    }

    fn mk_run(id: u64, kind: &str, task: &str) -> crate::agent::swarm::AgentRun {
        crate::agent::swarm::AgentRun {
            id,
            parent_session: String::new(),
            kind: kind.into(),
            task: task.into(),
            provider: "xai".into(),
            model: "grok-4.5".into(),
            state: crate::agent::swarm::RunState::Running,
            started: std::time::Instant::now(),
            ended: None,
            activity: "starting".into(),
            tool: Some("grep".into()),
            tools_done: 1,
            tools_failed: 0,
            tokens: 42,
            pulse: vec![1],
            trace: vec![
                crate::agent::swarm::TraceEntry::test_entry("grep", None),
                crate::agent::swarm::TraceEntry::test_entry("grep", Some(true)),
            ],
        }
    }
}
